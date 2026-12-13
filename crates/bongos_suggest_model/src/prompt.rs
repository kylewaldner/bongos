//! The suggestion prompt and the parsing of its reply.
//!
//! A turn is a fixed prefix, then the project context (tier 1, when one is given), then the code
//! candidates (tier 2, review diagrams only), then the outline of the diagram (tier 0, always),
//! then the anchor line. The prefix comes first and never changes, so its bytes are the same on
//! every turn of every diagram.
//!
//! Privacy is by construction: the outline is rendered with only the notes the caller passes in
//! (the caller has already dropped human-only ones), a human-only diagram gives no request at all,
//! and no code text is written (a candidate is its title, path, lines and symbol only).

use anyhow::{Result, anyhow};
use bongos_diagram_model::outline::{self, OutlineNote};
use bongos_diagram_model::{CodeBinding, Diagram};
use bongos_work_model::Visibility;

use crate::types::{CandidateOrigin, Candidates, ProjectContext, SuggestReply, SuggestRequest};

/// The system prompt, passed once when the model process starts.
pub const SYSTEM_PROMPT: &str = "You suggest the next small change to a box-and-arrow diagram of \
a program. Reply with one JSON object and nothing else: {\"proposals\": [...]}, with at most three \
proposals, best first, or an empty list when nothing is worth adding.";

/// The fixed start of every turn: the reply schema and the vocabulary. It holds nothing from the
/// diagram, so its bytes are the same on every turn.
pub const PROMPT_PREFIX: &str = "\
Reply with JSON only: {\"proposals\": [...]}, at most three proposals.
Each proposal is {\"op\": {...}, \"why\": \"one short sentence\"} with one of these ops:
- {\"op\": \"add_box\", \"anchor\": \"<id of an existing box>\", \"title\": \"<title>\", \"kind\": \"<kind>\", \"edge_label\": \"<label of the arrow from the anchor>\"}
- {\"op\": \"add_edge\", \"from\": \"<box id>\", \"to\": \"<box id>\", \"label\": \"<label>\", \"style\": \"call|async|data\"}
- {\"op\": \"set_kind\", \"id\": \"<box id>\", \"kind\": \"<kind>\"}
Kinds: class, function, step, queue, external, service, db. Use only box ids that appear in the outline.
";

/// What the prompt says on a review turn that has no code candidates.
pub const MODEL_ONLY_LIMIT: &str = "No code candidates are available for this turn: propose only \
add_edge between existing boxes and set_kind. Do not propose add_box.\n";

/// What a turn is built from. `notes` are the notes the caller chose to send (human-only ones
/// already dropped); nothing else of the notes is read.
#[derive(Clone, Copy, Debug)]
pub struct PromptInput<'a> {
    /// The diagram.
    pub diagram: &'a Diagram,
    /// The path of the diagram file, as the outline names it.
    pub canvas_path: &'a str,
    /// The diagram's visibility; a human-only diagram is never sent.
    pub visibility: Visibility,
    /// The notes to include in the outline.
    pub notes: &'a [OutlineNote],
    /// The project context (tier 1), when one is cached.
    pub context: Option<&'a ProjectContext>,
    /// The code candidates (tier 2); read only on a review diagram.
    pub candidates: Option<&'a Candidates>,
    /// The id of the selected box; `None` (or an id the diagram does not have) gives an
    /// anchor-free turn.
    pub anchor: Option<&'a str>,
}

/// Whether a diagram is shown on the review canvas: anything that is not freeform.
pub fn is_review(diagram: &Diagram) -> bool {
    !diagram.is_freeform()
}

/// The request for one turn, or `None` for a human-only diagram, which is never sent. A review
/// turn with no candidates at all states the same limit as a [`CandidateOrigin::ModelOnly`] one.
/// The request names no view; the caller sets [`SuggestRequest::view`].
pub fn build_request(input: &PromptInput, model: Option<String>) -> Option<SuggestRequest> {
    if input.visibility == Visibility::HumanOnly {
        return None;
    }
    let mut prompt = String::from(PROMPT_PREFIX);
    if let Some(context) = input.context {
        prompt.push_str(&context_section(context));
    }
    if is_review(input.diagram) {
        match input.candidates {
            Some(candidates) => prompt.push_str(&candidates_section(candidates)),
            // No candidates at all: validation drops every new box, so the turn says so too.
            None => {
                prompt.push('\n');
                prompt.push_str(MODEL_ONLY_LIMIT);
            }
        }
    }
    prompt.push('\n');
    prompt.push_str(&outline::render(
        input.diagram,
        input.canvas_path,
        input.notes,
    ));
    prompt.push('\n');
    let anchor = input
        .anchor
        .filter(|id| input.diagram.nodes.iter().any(|node| node.id == *id));
    match anchor {
        Some(id) => prompt.push_str(&format!("Selected box: {id}\n")),
        None => prompt.push_str("No box is selected.\n"),
    }
    Some(SuggestRequest {
        prompt,
        model,
        view: None,
    })
}

/// Tier 1: the task goal, plan headings, module names and other diagrams' titles. Empty when the
/// context has none of them.
fn context_section(context: &ProjectContext) -> String {
    let mut out = String::new();
    if let Some(goal) = context.task_goal.as_deref().map(one_line)
        && !goal.is_empty()
    {
        out.push_str(&format!("- Task goal: {goal}\n"));
    }
    for (label, items) in [
        ("Plan headings", &context.plan_headings),
        ("Modules", &context.module_names),
        ("Other diagrams", &context.diagram_titles),
    ] {
        let items: Vec<String> = items
            .iter()
            .map(|item| one_line(item))
            .filter(|item| !item.is_empty())
            .collect();
        if !items.is_empty() {
            out.push_str(&format!("- {label}: {}\n", items.join("; ")));
        }
    }
    if out.is_empty() {
        return out;
    }
    format!("\n# Project\n\n{out}")
}

/// Tier 2: the code candidates for a new box, or the limit when only the model can answer.
fn candidates_section(candidates: &Candidates) -> String {
    let mut out = String::from("\n# Candidates\n\n");
    if candidates.origin == CandidateOrigin::ModelOnly || candidates.items.is_empty() {
        out.push_str(MODEL_ONLY_LIMIT);
        return out;
    }
    out.push_str("A new box must have one of these titles:\n");
    for item in &candidates.items {
        let mut line = format!("- \"{}\"", one_line(&item.title));
        if let Some(code) = &item.binding {
            line.push_str(&format!(" ({})", code_line(code)));
        }
        if let Some(label) = item.label.as_deref().map(one_line)
            && !label.is_empty()
        {
            line.push_str(&format!(", arrow \"{label}\""));
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// Where a candidate's code is, without its text.
fn code_line(code: &CodeBinding) -> String {
    let symbol = code
        .symbol
        .as_deref()
        .map(|symbol| format!(" {}", one_line(symbol)))
        .unwrap_or_default();
    format!(
        "{}:{}-{}{symbol}",
        one_line(&code.path),
        code.start_line,
        code.end_line
    )
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Parses a reply: one JSON object `{ "proposals": [...] }`, keeping at most three proposals.
/// A reply wrapped in one Markdown code fence is unwrapped first. Anything else is an error.
pub fn parse_reply(text: &str) -> Result<SuggestReply> {
    let text = text.trim();
    if text.is_empty() {
        return Err(anyhow!("empty suggestion reply"));
    }
    SuggestReply::from_json(unfence(text))
}

/// The inside of a reply that is exactly one fenced block (```` ``` ```` or ```` ```json ````);
/// any other text comes back as it is.
fn unfence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else {
        return text;
    };
    let Some(inner) = rest.strip_suffix("```") else {
        return text;
    };
    let Some((tag, body)) = inner.split_once('\n') else {
        return text;
    };
    let tag = tag.trim();
    if !tag.is_empty() && !tag.eq_ignore_ascii_case("json") {
        return text;
    }
    body.trim()
}

#[cfg(test)]
#[path = "prompt_tests.rs"]
mod tests;
