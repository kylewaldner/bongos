//! Offline hit-rate evaluation for diagram suggestions.
//!
//! For each fixture diagram the harness takes away the last thing that was added (the last box
//! with its arrows, the last arrow, or the kind of the last box that has one), builds the suggest
//! request at tier 0 (the diagram alone), tier 1 (plus the project context) and tier 2 (plus the
//! recorded code candidates) with the same prompt code the app uses, asks a suggester, and counts
//! a hit when a proposal gives back what was taken away (titles, anchors and kinds compared with
//! the case folded). The table shows the hits per use case and tier.
//!
//! The real run sends real requests through the `claude` program and needs your own Claude Code
//! login; run it by hand with `script/bongos/suggest-eval`. The tests use a fake suggester.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_diagram_model::{Diagram, NodeType};
use bongos_suggest_model::prompt::{PromptInput, SYSTEM_PROMPT, build_request, parse_reply};
use bongos_suggest_model::types::{
    Candidates, ProjectContext, SuggestOp, SuggestReply, SuggestRequest,
};
use bongos_work_model::Visibility;
use serde::Deserialize;
use smol::io::AsyncWriteExt as _;
use smol::process::{Command, Stdio};

/// How much the request says about the project.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    /// The diagram alone.
    Zero,
    /// The diagram and the project context.
    One,
    /// The diagram, the project context and the code candidates.
    Two,
}

const TIERS: [Tier; 3] = [Tier::Zero, Tier::One, Tier::Two];

impl Tier {
    fn label(self) -> &'static str {
        match self {
            Tier::Zero => "tier 0",
            Tier::One => "tier 1",
            Tier::Two => "tier 2",
        }
    }
}

/// What kind of change a case asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum UseCase {
    AddBox,
    AddEdge,
    SetKind,
}

const USE_CASES: [UseCase; 3] = [UseCase::AddBox, UseCase::AddEdge, UseCase::SetKind];

impl UseCase {
    fn name(self) -> &'static str {
        match self {
            UseCase::AddBox => "add_box",
            UseCase::AddEdge => "add_edge",
            UseCase::SetKind => "set_kind",
        }
    }
}

/// What was taken away, which a proposal has to give back.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Expected {
    Box { anchor: String, title: String },
    Edge { from: String, to: String },
    Kind { id: String, kind: String },
}

/// A diagram with one thing taken away, the answer and the box to select.
#[derive(Clone, Debug)]
struct Case {
    use_case: UseCase,
    diagram: Diagram,
    expected: Expected,
    selected: String,
}

/// Takes away the last box (not a group) and every arrow that touches it. The answer is its title
/// and the box it hung off, the other end of the first arrow that touched it. `None` when there is
/// no such box or it hung off nothing.
fn remove_last_box(diagram: &Diagram) -> Option<Case> {
    let removed = diagram
        .nodes
        .iter()
        .rev()
        .find(|node| node.node_type != NodeType::Group)?;
    let anchor = diagram.edges.iter().find_map(|edge| {
        if edge.from_node == removed.id {
            Some(edge.to_node.clone())
        } else if edge.to_node == removed.id {
            Some(edge.from_node.clone())
        } else {
            None
        }
    })?;
    if anchor == removed.id {
        return None;
    }
    let title = removed.title();
    let mut rest = diagram.clone();
    rest.nodes.retain(|node| node.id != removed.id);
    rest.edges
        .retain(|edge| edge.from_node != removed.id && edge.to_node != removed.id);
    Some(Case {
        use_case: UseCase::AddBox,
        diagram: rest,
        expected: Expected::Box {
            anchor: anchor.clone(),
            title,
        },
        selected: anchor,
    })
}

/// Takes away the last arrow. The answer is its two ends; its start is selected.
fn remove_last_edge(diagram: &Diagram) -> Option<Case> {
    let removed = diagram.edges.last()?;
    let mut rest = diagram.clone();
    rest.edges.pop();
    Some(Case {
        use_case: UseCase::AddEdge,
        diagram: rest,
        expected: Expected::Edge {
            from: removed.from_node.clone(),
            to: removed.to_node.clone(),
        },
        selected: removed.from_node.clone(),
    })
}

/// Takes the kind away from the last box that has one. The answer is that box and its kind.
fn remove_last_kind(diagram: &Diagram) -> Option<Case> {
    let index = diagram
        .nodes
        .iter()
        .rposition(|node| node.bongos.as_ref().is_some_and(|meta| meta.kind.is_some()))?;
    let mut rest = diagram.clone();
    let kind = rest.nodes[index].bongos.as_mut()?.kind.take()?;
    let id = rest.nodes[index].id.clone();
    Some(Case {
        use_case: UseCase::SetKind,
        diagram: rest,
        expected: Expected::Kind {
            id: id.clone(),
            kind: kind.as_str().to_string(),
        },
        selected: id,
    })
}

/// The cases of one diagram, one per use case that applies.
fn build_cases(diagram: &Diagram) -> Vec<Case> {
    [
        remove_last_box(diagram),
        remove_last_edge(diagram),
        remove_last_kind(diagram),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The recorded context and candidates beside a fixture diagram.
#[derive(Clone, Debug, Deserialize)]
struct Recorded {
    context: ProjectContext,
    candidates: Candidates,
}

/// A fixture: a finished diagram and what was recorded for it.
#[derive(Clone, Debug)]
struct Fixture {
    name: String,
    diagram: Diagram,
    recorded: Recorded,
}

/// Loads every `NN-name.diagram` of `dir`, with its `NN-name.candidates.json`, in name order.
fn load_fixtures(dir: &Path) -> Result<Vec<Fixture>> {
    let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "diagram"))
        .collect();
    paths.sort();
    paths
        .iter()
        .map(|path| {
            let name = path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_default();
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let diagram = bongos_diagram_model::parse(&path.to_string_lossy(), &text)
                .map_err(|error| anyhow!("{}: {}", error.path(), error.message()))?;
            let recorded_path = path.with_extension("candidates.json");
            let recorded = std::fs::read_to_string(&recorded_path)
                .with_context(|| format!("reading {}", recorded_path.display()))?;
            let recorded = serde_json::from_str(&recorded)
                .with_context(|| format!("parsing {}", recorded_path.display()))?;
            Ok(Fixture {
                name,
                diagram,
                recorded,
            })
        })
        .collect()
}

/// The request for a case at a tier, built by the production prompt code.
fn build_tier_request(fixture: &Fixture, case: &Case, tier: Tier) -> Option<SuggestRequest> {
    let canvas_path = format!("{}.diagram", fixture.name);
    let input = PromptInput {
        diagram: &case.diagram,
        canvas_path: &canvas_path,
        visibility: Visibility::Shared,
        notes: &[],
        context: (tier >= Tier::One).then_some(&fixture.recorded.context),
        candidates: (tier >= Tier::Two).then_some(&fixture.recorded.candidates),
        anchor: Some(&case.selected),
    };
    build_request(&input, None)
}

fn same(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

/// Whether any proposal of the reply gives back what was taken away.
fn is_hit(expected: &Expected, reply: &SuggestReply) -> bool {
    reply
        .proposals
        .iter()
        .any(|proposal| match (&proposal.op, expected) {
            (
                SuggestOp::AddBox { anchor, title, .. },
                Expected::Box {
                    anchor: want_anchor,
                    title: want_title,
                },
            ) => same(anchor, want_anchor) && same(title, want_title),
            (SuggestOp::AddEdge { from, to, .. }, Expected::Edge { from: f, to: t }) => {
                same(from, f) && same(to, t)
            }
            (SuggestOp::SetKind { id, kind }, Expected::Kind { id: i, kind: k }) => {
                same(id, i) && same(kind, k)
            }
            _ => false,
        })
}

/// Something that answers a request; the real one runs `claude`, the tests fake it.
trait EvalSuggester {
    fn suggest(&mut self, request: &SuggestRequest) -> Result<SuggestReply>;
}

impl<F: FnMut(&SuggestRequest) -> Result<SuggestReply>> EvalSuggester for F {
    fn suggest(&mut self, request: &SuggestRequest) -> Result<SuggestReply> {
        self(request)
    }
}

/// Hits out of asks, with how many asks failed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tally {
    hits: u32,
    total: u32,
    errors: u32,
}

/// The tallies per use case and tier.
type Report = BTreeMap<(UseCase, Tier), Tally>;

/// Runs every case of every fixture at every tier through the suggester. A request that fails
/// counts as a miss and in `errors`.
fn evaluate(fixtures: &[Fixture], suggester: &mut dyn EvalSuggester) -> Report {
    let mut report = Report::new();
    for fixture in fixtures {
        for case in build_cases(&fixture.diagram) {
            for tier in TIERS {
                let Some(request) = build_tier_request(fixture, &case, tier) else {
                    continue;
                };
                let tally = report.entry((case.use_case, tier)).or_default();
                tally.total += 1;
                match suggester.suggest(&request) {
                    Ok(reply) => tally.hits += u32::from(is_hit(&case.expected, &reply)),
                    Err(_) => tally.errors += 1,
                }
            }
        }
    }
    report
}

fn cell(tally: Tally) -> String {
    let percent = (tally.hits * 100 + tally.total / 2)
        .checked_div(tally.total)
        .unwrap_or(0);
    format!("{}/{} {percent:>3}%", tally.hits, tally.total)
}

/// One line of the table: a name, then a cell per tier.
fn row(name: &str, cells: impl Iterator<Item = String>) -> String {
    let mut line = format!("{name:<9}");
    for cell in cells {
        line.push_str(&format!("  {cell:<10}"));
    }
    line.truncate(line.trim_end().len());
    line.push('\n');
    line
}

/// The table: a row per use case and an `all` row, a column per tier.
fn format_table(report: &Report) -> String {
    let mut out = row(
        "use case",
        TIERS.iter().map(|tier| tier.label().to_string()),
    );
    for use_case in USE_CASES {
        let cells = TIERS
            .iter()
            .map(|tier| cell(report.get(&(use_case, *tier)).copied().unwrap_or_default()));
        out.push_str(&row(use_case.name(), cells));
    }
    let all = TIERS.iter().map(|tier| {
        let mut sum = Tally::default();
        for ((_, t), tally) in report {
            if t == tier {
                sum.hits += tally.hits;
                sum.total += tally.total;
            }
        }
        cell(sum)
    });
    out.push_str(&row("all", all));
    let errors: u32 = report.values().map(|tally| tally.errors).sum();
    if errors > 0 {
        out.push_str(&format!("{errors} requests failed and count as misses\n"));
    }
    out
}

/// Asks the `claude` program, one process per request, with the production system prompt and
/// reply parser. Needs the user's own Claude Code login.
struct ClaudeCli {
    program: String,
    model: Option<String>,
}

impl EvalSuggester for ClaudeCli {
    fn suggest(&mut self, request: &SuggestRequest) -> Result<SuggestReply> {
        let mut command = Command::new(&self.program);
        command
            .args([
                "-p",
                "--output-format",
                "text",
                "--system-prompt",
                SYSTEM_PROMPT,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit());
        if let Some(model) = request.model.as_ref().or(self.model.as_ref()) {
            command.args(["--model", model]);
        }
        smol::block_on(async {
            let mut child = command
                .spawn()
                .with_context(|| format!("starting `{}`", self.program))?;
            let mut stdin = child.stdin.take().context("no stdin")?;
            stdin.write_all(request.prompt.as_bytes()).await?;
            drop(stdin);
            let output = child.output().await?;
            if !output.status.success() {
                bail!("`{}` exited with {}", self.program, output.status);
            }
            parse_reply(&String::from_utf8_lossy(&output.stdout))
        })
    }
}

fn default_fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../script/bongos/fixtures/suggest-eval")
}

fn main() -> Result<()> {
    let mut dir = default_fixture_dir();
    let mut model = None;
    let mut dry_run = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--dir" => dir = args.next().context("--dir needs a path")?.into(),
            "--model" => model = Some(args.next().context("--model needs a name")?),
            "--dry-run" => dry_run = true,
            other => bail!("unknown argument `{other}` (use --dir, --model, --dry-run)"),
        }
    }
    let fixtures = load_fixtures(&dir)?;
    let report = if dry_run {
        println!("dry run: no requests are sent; every reply is empty");
        evaluate(&fixtures, &mut |_: &SuggestRequest| {
            Ok(SuggestReply { proposals: vec![] })
        })
    } else {
        println!("sending real requests through `claude` (your own login); this takes a while");
        evaluate(
            &fixtures,
            &mut ClaudeCli {
                program: "claude".into(),
                model,
            },
        )
    };
    print!("{}", format_table(&report));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_suggest_model::types::Proposal;

    fn fixtures() -> Vec<Fixture> {
        load_fixtures(&default_fixture_dir()).unwrap()
    }

    fn fixture(name: &str) -> Fixture {
        fixtures()
            .into_iter()
            .find(|fixture| fixture.name == name)
            .unwrap()
    }

    fn reply(op: SuggestOp) -> SuggestReply {
        SuggestReply {
            proposals: vec![Proposal { op, why: None }],
        }
    }

    fn add_box(anchor: &str, title: &str) -> SuggestReply {
        reply(SuggestOp::AddBox {
            anchor: anchor.into(),
            title: title.into(),
            kind: None,
            edge_label: None,
            binding: None,
        })
    }

    #[test]
    fn eval_fixtures_load_with_a_removable_last_box() {
        let fixtures = fixtures();
        assert_eq!(fixtures.len(), 8);
        for fixture in &fixtures {
            assert!(
                (5..=8).contains(&fixture.diagram.nodes.len()),
                "{}",
                fixture.name
            );
            assert!(
                remove_last_box(&fixture.diagram).is_some(),
                "{}",
                fixture.name
            );
            assert_eq!(build_cases(&fixture.diagram).len(), 3, "{}", fixture.name);
            assert!(!fixture.recorded.candidates.items.is_empty());
        }
        assert!(fixtures.iter().any(|f| f.diagram.is_freeform()));
        assert!(fixtures.iter().any(|f| !f.diagram.is_freeform()));
    }

    #[test]
    fn eval_removing_the_last_box_records_it_as_the_answer() {
        let fixture = fixture("01-order-checkout");
        let case = remove_last_box(&fixture.diagram).unwrap();
        assert_eq!(case.diagram.nodes.len(), fixture.diagram.nodes.len() - 1);
        assert!(case.diagram.nodes.iter().all(|node| node.id != "n6"));
        assert!(
            case.diagram
                .edges
                .iter()
                .all(|edge| edge.from_node != "n6" && edge.to_node != "n6")
        );
        assert_eq!(
            case.expected,
            Expected::Box {
                anchor: "n1".into(),
                title: "ReceiptMailer".into()
            }
        );
        assert_eq!(case.selected, "n1");
    }

    #[test]
    fn eval_removing_the_last_edge_and_kind() {
        let fixture = fixture("02-event-pipeline");
        let case = remove_last_edge(&fixture.diagram).unwrap();
        assert_eq!(case.diagram.edges.len(), fixture.diagram.edges.len() - 1);
        assert_eq!(
            case.expected,
            Expected::Edge {
                from: "n3".into(),
                to: "n5".into()
            }
        );
        let case = remove_last_kind(&fixture.diagram).unwrap();
        assert_eq!(
            case.expected,
            Expected::Kind {
                id: "n5".into(),
                kind: "class".into()
            }
        );
        let last = case.diagram.nodes.last().unwrap();
        assert!(last.bongos.as_ref().unwrap().kind.is_none());
    }

    #[test]
    fn eval_scoring_folds_case_and_checks_the_anchor() {
        let expected = Expected::Box {
            anchor: "n1".into(),
            title: "ReceiptMailer".into(),
        };
        assert!(is_hit(&expected, &add_box("N1", "receiptmailer")));
        assert!(!is_hit(&expected, &add_box("n2", "ReceiptMailer")));
        assert!(!is_hit(&expected, &add_box("n1", "Other")));
        let edge = Expected::Edge {
            from: "a".into(),
            to: "b".into(),
        };
        let edge_reply = reply(SuggestOp::AddEdge {
            from: "A".into(),
            to: "b".into(),
            label: None,
            style: None,
        });
        assert!(is_hit(&edge, &edge_reply));
        assert!(!is_hit(&expected, &edge_reply));
        let kind = Expected::Kind {
            id: "a".into(),
            kind: "db".into(),
        };
        let kind_reply = reply(SuggestOp::SetKind {
            id: "a".into(),
            kind: "DB".into(),
        });
        assert!(is_hit(&kind, &kind_reply));
        assert!(!is_hit(&edge, &kind_reply));
    }

    #[test]
    fn eval_scores_per_tier_and_use_case() {
        let fixtures = vec![fixture("01-order-checkout")];
        // Answers the add_box question only when the request lists the right candidate.
        let mut suggester = |request: &SuggestRequest| {
            if request.prompt.contains("- \"ReceiptMailer\"") {
                Ok(add_box("n1", "receiptmailer"))
            } else {
                Ok(SuggestReply { proposals: vec![] })
            }
        };
        let report = evaluate(&fixtures, &mut suggester);
        assert_eq!(report[&(UseCase::AddBox, Tier::Zero)].hits, 0);
        assert_eq!(report[&(UseCase::AddBox, Tier::One)].hits, 0);
        assert_eq!(
            report[&(UseCase::AddBox, Tier::Two)],
            Tally {
                hits: 1,
                total: 1,
                errors: 0
            }
        );
        // The same fake answers add_box to every question, so the other use cases miss.
        assert_eq!(report[&(UseCase::AddEdge, Tier::Two)].hits, 0);
        assert_eq!(report[&(UseCase::SetKind, Tier::Two)].total, 1);
    }

    #[test]
    fn eval_table_format() {
        let mut report = Report::new();
        let tally = |hits, total, errors| Tally {
            hits,
            total,
            errors,
        };
        report.insert((UseCase::AddBox, Tier::Zero), tally(0, 8, 0));
        report.insert((UseCase::AddBox, Tier::One), tally(2, 8, 0));
        report.insert((UseCase::AddBox, Tier::Two), tally(8, 8, 0));
        report.insert((UseCase::AddEdge, Tier::Zero), tally(1, 3, 1));
        report.insert((UseCase::SetKind, Tier::Two), tally(1, 2, 0));
        let expected = "\
use case   tier 0      tier 1      tier 2
add_box    0/8   0%    2/8  25%    8/8 100%
add_edge   1/3  33%    0/0   0%    0/0   0%
set_kind   0/0   0%    0/0   0%    1/2  50%
all        1/11   9%   2/8  25%    9/10  90%
1 requests failed and count as misses
";
        assert_eq!(format_table(&report), expected);
    }

    #[test]
    fn eval_only_tier_two_has_candidates_and_tier_one_has_context() {
        let fixture = fixture("03-auth-flow");
        let case = remove_last_box(&fixture.diagram).unwrap();
        let goal = fixture.recorded.context.task_goal.clone().unwrap();
        let first = &fixture.recorded.candidates.items[0];
        let listed = format!("- \"{}\"", first.title);
        let symbol = first.binding.as_ref().unwrap().symbol.clone().unwrap();
        let zero = build_tier_request(&fixture, &case, Tier::Zero)
            .unwrap()
            .prompt;
        let one = build_tier_request(&fixture, &case, Tier::One)
            .unwrap()
            .prompt;
        let two = build_tier_request(&fixture, &case, Tier::Two)
            .unwrap()
            .prompt;
        assert!(!zero.contains(&goal));
        assert!(one.contains(&goal) && two.contains(&goal));
        assert!(!zero.contains(&listed) && !one.contains(&listed));
        assert!(!zero.contains(&symbol) && !one.contains(&symbol));
        assert!(two.contains(&listed) && two.contains(&symbol));
        assert!(two.contains("Selected box: n"));
    }
}
