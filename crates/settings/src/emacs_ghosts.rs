//! Finds and removes "ghost" keybindings: inherited rows (from a base keymap)
//! that an Emacs claim section would leave reachable in some focus path, so the
//! base binding still fires, or half-fires a chord, where Emacs should win.
//!
//! Everything works over JSON keymap sections of the shape
//! `{"context": "...", "bindings": {"keys": action, ...}}` and never builds
//! gpui bindings. Contexts are parsed and evaluated with gpui's own
//! `KeyBindingContextPredicate`, so depth semantics match `Keymap`.
//!
//! Claims: every row of the claim sections except `null` rows (gpui skips a
//! non-user `null` without shadowing). `unbind` maps are ignored. A context-less row is
//! enabled at depth `stack.len()`. Claims load after inherited rows, so at
//! equal depth a claim sorts first.

use gpui::{KeyBindingContextPredicate, KeyContext, Keystroke};
use serde_json::{Map, Value};

/// Focus paths, root first, each element a `KeyContext::parse` string.
pub const SHIPPED_CONTEXT_STACKS: &[&[&str]] = &[
    &["Workspace"],
    &["Workspace", "Pane"],
    &["Workspace", "Pane", "Editor mode=full extension=kt"],
    &["Workspace", "Pane", "Editor mode=full extension=md"],
    &["Workspace", "Pane", "Editor mode=full extension=svg"],
    &["Workspace", "Pane", "Editor mode=full selection_mode"],
    &["Workspace", "Pane", "Editor mode=full showing_completions"],
    &[
        "Workspace",
        "Pane",
        "Editor mode=full showing_signature_help",
    ],
    &["Workspace", "Pane", "Editor mode=full showing_code_actions"],
    &["Workspace", "Pane", "Editor mode=full renaming"],
    &["Workspace", "Pane", "Editor mode=full edit_prediction"],
    &["Workspace", "Pane", "Editor mode=full jupyter"],
    &[
        "Workspace",
        "Pane",
        "Editor mode=full in_snippet has_next_tabstop has_previous_tabstop",
    ],
    &["Workspace", "Pane", "Editor mode=auto_height"],
    &["Workspace", "Pane", "Editor mode=full editor_agent_diff"],
    &["Workspace", "Pane", "Editor mode=full multibuffer"],
    &["Workspace", "Pane", "Editor mode=full scratch_buffer"],
    &["Workspace", "Pane", "Editor mode=full wait_buffer"],
    &["Workspace", "Pane", "AgentDiff"],
    &["Workspace", "Pane", "Markdown"],
    &["Workspace", "Pane", "MarkdownPreview"],
    &["Workspace", "Pane", "ImageViewer"],
    &["Workspace", "Pane", "InvalidBuffer"],
    &["Workspace", "Pane", "NotebookEditor notebook_mode=command"],
    &["Workspace", "Pane", "NotebookEditor", "Editor mode=full"],
    &["Workspace", "Pane", "KeymapEditor"],
    &["Workspace", "Pane", "KeymapEditor", "KeystrokeInput"],
    &["Workspace", "Pane", "Diagnostics"],
    &["Workspace", "Pane", "UndoTree"],
    &["Workspace", "Pane", "InboxView"],
    &["Workspace", "Pane", "GitGraph"],
    &[
        "Workspace",
        "Pane",
        "GitGraph",
        "GitGraphSearchBar",
        "Editor mode=single_line",
    ],
    &["Workspace", "Pane", "ProjectSearchView"],
    &[
        "Workspace",
        "Pane",
        "ProjectSearchView",
        "ProjectSearchBar",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "Pane",
        "ProjectSearchView",
        "ProjectSearchBar in_replace",
        "Editor mode=single_line",
    ],
    &["Workspace", "Pane", "SettingsWindow"],
    &["Workspace", "Pane", "SettingsWindow", "NavigationMenu"],
    &["Workspace", "Pane", "Terminal"],
    &[
        "Workspace",
        "Pane",
        "BufferSearchBar",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "Pane",
        "BufferSearchBar in_replace",
        "Editor mode=single_line",
    ],
    &["Workspace", "Isearch", "Editor mode=full"],
    &["Workspace", "Minibuffer", "Isearch", "Editor mode=full"],
    &["Workspace", "KillRing", "Editor"],
    &["Workspace", "Minibuffer", "KillRing", "Editor"],
    &["Workspace", "QueryReplace"],
    &["Workspace", "Minibuffer", "QueryReplace"],
    &["Workspace", "QueryReplacePrompt", "Editor mode=single_line"],
    &["Workspace", "Pane", "Editor mode=full QueryReplaceBatch"],
    &["Workspace", "NavSwitcher", "Picker", "Editor mode=full"],
    &["Workspace", "FindInFiles", "Picker", "Editor mode=full"],
    &["Workspace", "TextFinder"],
    &[
        "Workspace",
        "TextFinder",
        "Picker",
        "Editor mode=single_line",
    ],
    &["Workspace", "Pane", "Editor mode=full markdown_table"],
    &["Workspace", "Pane", "Editor mode=full prompts"],
    &["Workspace", "Pane", "ChatList"],
    &["Workspace", "Dock", "ChatPanel", "Terminal"],
    &["Workspace", "Dock", "WorkPanel"],
    &["Workspace", "Pane", "TaskDetailView"],
    &["Workspace", "Pane", "LandingView"],
    &["Workspace", "Dock", "RunsPanel"],
    &["Workspace", "Pane", "RunView"],
    &["Workspace", "Pane", "GraphEditsView"],
    &["Workspace", "Pane", "RepositoryTreesView"],
    &["Workspace", "Pane", "ProposalView"],
    &["Workspace", "Pane", "LanesView"],
    &["Workspace", "Pane", "LanesView", "LanesPoolsSection"],
    &["Workspace", "Pane", "QueueView"],
    &["Workspace", "Pane", "LedgerView"],
    &["Workspace", "Pane", "SupervisionView"],
    &["Workspace", "ProjectProfileInstall"],
    &["Workspace", "ProjectProfileInstall", "Editor mode=full"],
    &["Workspace", "ProjectProfileStatus"],
    &["Workspace", "ProjectProfileStatus", "Editor mode=full"],
    &["Workspace", "ProjectProfileProblems"],
    &["Workspace", "ProjectProfileProblems", "Editor mode=full"],
    &["Workspace", "Pane", "ScratchList"],
    &["Workspace", "Pane", "ReviewDiff", "Editor mode=full"],
    &[
        "Workspace",
        "Pane",
        "ReviewDiff",
        "Editor mode=full",
        "Editor mode=auto_height ReviewInput",
    ],
    &[
        "Workspace",
        "Modal",
        "Minibuffer",
        "Picker",
        "Editor mode=single_line",
    ],
    &["Workspace", "Minibuffer", "Editor mode=single_line"],
    &[
        "Workspace",
        "Minibuffer",
        "Picker",
        "Editor mode=single_line",
    ],
    &["Workspace", "Dock", "Terminal"],
    &["Workspace", "Dock", "ProjectPanel menu"],
    &["Workspace", "Dock", "ProjectPanel not_editing"],
    &[
        "Workspace",
        "Dock",
        "ProjectPanel",
        "Editor mode=single_line",
    ],
    &["Workspace", "Dock", "OutlinePanel not_editing"],
    &["Workspace", "Dock", "GitPanel ChangesList"],
    &[
        "Workspace",
        "Dock",
        "GitPanel CommitEditor",
        "Editor mode=auto_height",
    ],
    &["Workspace", "Dock", "DebugPanel"],
    &["Workspace", "Dock", "DebugPanel", "VariableList"],
    &["Workspace", "Dock", "DebugPanel", "BreakpointList"],
    &[
        "Workspace",
        "Dock",
        "DebugPanel",
        "DebugConsole",
        "Editor mode=single_line",
    ],
    &["Workspace", "Dock", "ThreadsSidebar"],
    &["Workspace", "Dock", "ThreadsSidebar not_searching"],
    &[
        "Workspace",
        "Dock",
        "ThreadsSidebar",
        "Editor mode=single_line",
    ],
    &["Workspace", "Dock", "AgentPanel"],
    &["Workspace", "Dock", "AgentPanel", "Markdown"],
    &["Workspace", "Dock", "AgentPanel", "Terminal"],
    &["Workspace", "Dock", "AgentPanel", "AcpThread"],
    &[
        "Workspace",
        "Dock",
        "AgentPanel",
        "AcpThread",
        "Editor mode=full start_of_input end_of_input",
    ],
    &[
        "Workspace",
        "Dock",
        "AgentPanel",
        "AcpThread",
        "Editor mode=full use_modifier_to_send",
    ],
    &[
        "Workspace",
        "Dock",
        "AgentPanel",
        "AcpThread",
        "ModeSelector",
    ],
    &["Workspace", "Dock", "AgentPanel", "AgentConfiguration"],
    &[
        "Workspace",
        "Dock",
        "AgentPanel",
        "AcpThreadSearchBar",
        "Editor mode=single_line",
    ],
    &["Workspace", "Dock", "AgentPanel", "ThreadHistory"],
    &["Workspace", "ThreadsArchiveView"],
    &["Workspace", "ThreadSwitcher"],
    &["Workspace", "ApplicationMenu"],
    &["Workspace", "InlineAssistant", "Editor mode=auto_height"],
    &["Workspace", "Prompt"],
    &[
        "Workspace",
        "FileFinder",
        "Picker",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "FileFinder",
        "Picker with_preview",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "RecentProjects",
        "Picker",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "StashList",
        "Picker",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "GitBranchSelector",
        "Picker",
        "Editor mode=single_line",
    ],
    &[
        "Workspace",
        "WorktreePicker",
        "Picker",
        "Editor mode=single_line",
    ],
    &["Workspace", "GitPicker"],
    &["Workspace", "TabSwitcher"],
    &["Workspace", "ToolchainSelector"],
    &["Workspace", "RunModal"],
    &["Workspace", "KeybindEditorModal", "Editor mode=single_line"],
    &["Workspace", "SkillCreator", "Editor mode=single_line"],
    &["Workspace", "InboxItemModal"],
    &["Workspace", "ContextServerToolsModal"],
    &[
        "Workspace",
        "ConfigureContextServerModal",
        "Editor mode=single_line",
    ],
    &["Workspace", "OnboardingAiConfigurationModal"],
    &["Workspace", "AskPass", "Editor mode=single_line"],
    &["Workspace", "GitDiff", "Editor mode=full"],
    &["Workspace", "StashDiff", "Editor mode=full"],
    &["Workspace", "EditPredictionContext", "Editor mode=full"],
    &["Workspace debugger_running"],
    &["Workspace debugger_stopped"],
    &["Workspace", "menu"],
    &["Workspace", "Pane", "menu"],
    &["Workspace", "Picker"],
];

/// Contexts named in a shipped keymap that are deliberately not modeled, with
/// the reason.
pub const UNSHIPPED_CONTEXTS: &[(&str, &str)] = &[
    (
        "AgentFeedbackMessageEditor",
        "transient feedback editor inside agent diff, not a focus path users type Emacs keys in",
    ),
    (
        "GitCommit",
        "commit message modal is covered through the CommitEditor stack",
    ),
    (
        "ReviewSubmitDialog",
        "submit dialog of the review tab; its rows are the dialog's own keys and its summary editor is the Editor stack",
    ),
    (
        "ReviewDiff",
        "review surface diff view; its single Enter row is read-only navigation, not a focus path users type Emacs keys in",
    ),
    (
        "ReviewFiles",
        "file list of the review tab; its only key is a bare `t` list/tree toggle, not a focus path users type Emacs keys in",
    ),
    (
        "DiagramCanvas",
        "tab of a diagram; the canvas owns its single letters and arrows, not a focus path users type Emacs keys in",
    ),
    (
        "DiagramFocus",
        "focus mode of the diagram canvas, only named together with `DiagramCanvas`",
    ),
    (
        "DiagramTitleEdit",
        "title being typed on a freeform diagram canvas, named with its `Editor`; its rows are Esc, Tab, C-Tab, S-Tab, Up, Down, C-k, M-] and M-[",
    ),
    (
        "freeform",
        "freeform mode of the diagram canvas, only named together with `DiagramCanvas`",
    ),
    (
        "suggestion",
        "a diagram suggestion is shown on the diagram canvas, only named together with `DiagramCanvas`; its only row is Tab",
    ),
    (
        "DiagramSearch",
        "prompt of a diagram box search, a minibuffer whose rows are C-s, C-r and M-r for the next, previous and regexp switch",
    ),
    (
        "agent_diff",
        "named only negated (`!agent_diff`); every stack models it absent, as in a plain editor",
    ),
    (
        "vim_mode",
        "named only negated (`!vim_mode`); every stack models vim mode off",
    ),
];

/// Context-less keys that are treated as claims sorting before every inherited
/// row on that exact key in every stack.
pub const EMACS_GLOBAL_KEYS: &[&str] = &["ctrl-n", "ctrl-p"];

/// Keys that are a single Emacs command (`C-k` kill-line, `C-g` keyboard-quit). An inherited
/// chord that starts with one is a ghost in each focus path where the Emacs keymap binds that
/// single key (C-g in Workspace, so everywhere; C-k in Editor only): it would make the key wait
/// for the pending-key timeout before the command runs. In stacks where the key is not an Emacs
/// key the chord is kept.
pub const EMACS_OWNED_FIRST_KEYS: &[&str] = &["ctrl-k", "ctrl-g"];

/// An inherited row deliberately kept even though it would otherwise be a ghost.
pub struct AllowedInherited {
    pub context: &'static str,
    pub keystrokes: &'static str,
    pub action: &'static str,
    pub reason: &'static str,
}

/// Inherited rows kept although they are ghosts, each because its Zed meaning is also the Emacs
/// one. Allowed rows are not claims, so allowing a row never makes another row a ghost.
pub const EMACS_INHERITED_ALLOW: &[AllowedInherited] = &[
    AllowedInherited {
        context: "",
        keystrokes: "ctrl-n",
        action: "menu::SelectNext",
        reason: "C-n moves to the next line; pickers, menus and the project panel follow it as a \
                 list, which is the Emacs meaning",
    },
    AllowedInherited {
        context: "",
        keystrokes: "ctrl-p",
        action: "menu::SelectPrevious",
        reason: "C-p moves to the previous line; pickers, menus and the project panel follow it \
                 as a list, which is the Emacs meaning",
    },
    AllowedInherited {
        context: "UndoTree",
        keystrokes: "ctrl-g",
        action: "undo_tree::VundoQuit",
        reason: "C-g quits, and quitting the undo tree is what it does there",
    },
    AllowedInherited {
        context: "Editor && edit_prediction",
        keystrokes: "alt-l",
        action: "editor::AcceptEditPrediction",
        reason: "a shown edit prediction keeps its accept key deeper than the Meta command, so \
                 the prediction can be accepted while it shows",
    },
    AllowedInherited {
        context: "Editor",
        keystrokes: "alt-g b",
        action: "git::Blame",
        reason: "completes the M-g prefix (alt-g g, alt-g n and alt-g p are the Emacs rows), so \
                 the row is reachable and runs; it is not a ghost",
    },
    AllowedInherited {
        context: "Editor",
        keystrokes: "alt-g m",
        action: "git::OpenModifiedFiles",
        reason: "completes the M-g prefix (alt-g g, alt-g n and alt-g p are the Emacs rows), so \
                 the row is reachable and runs; it is not a ghost",
    },
    AllowedInherited {
        context: "Editor",
        keystrokes: "alt-g r",
        action: "git::ReviewDiff",
        reason: "completes the M-g prefix (alt-g g, alt-g n and alt-g p are the Emacs rows), so \
                 the row is reachable and runs; it is not a ghost",
    },
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GhostRow {
    pub context: String,
    pub keystrokes: String,
    /// The serialized action value (JSON).
    pub action: String,
    /// Descriptions (contexts joined with " > ") of the stacks it is a ghost in.
    pub ghost_in: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GhostReport {
    /// Ghost in every stack where the row is enabled.
    pub dropped: Vec<GhostRow>,
    /// Ghost in some stacks only.
    pub partial: Vec<GhostRow>,
}

struct Stack {
    description: String,
    contexts: Vec<KeyContext>,
}

struct Claim {
    /// Position in the merged keymap (inherited rows, then claims).
    ix: usize,
    keys: Vec<String>,
    /// Depth per stack index.
    depths: Vec<Option<usize>>,
    /// Context predicate of the section the row is in.
    context: String,
}

struct Analyzed {
    section: usize,
    key: String,
    row: GhostRow,
    dropped: bool,
    /// Contexts of the claims that make an owned-first-key chord a ghost in some stacks. A kept
    /// row is narrowed to run only where none of them applies.
    narrow: Vec<String>,
}

fn normalize_keystrokes(keystrokes: &str) -> Vec<String> {
    keystrokes
        .split_whitespace()
        .map(|keystroke| match Keystroke::parse(keystroke) {
            Ok(parsed) => parsed.unparse(),
            Err(_) => keystroke.to_lowercase(),
        })
        .collect()
}

fn parse_stacks(stacks: &[&[&str]]) -> Vec<Stack> {
    stacks
        .iter()
        .filter_map(|stack| {
            let contexts = stack
                .iter()
                .map(|source| KeyContext::parse(source).ok())
                .collect::<Option<Vec<_>>>()?;
            Some(Stack {
                description: stack.join(" > "),
                contexts,
            })
        })
        .collect()
}

fn section_parts(section: &Value) -> (&str, Option<&Map<String, Value>>) {
    let context = section.get("context").and_then(Value::as_str).unwrap_or("");
    (context, section.get("bindings").and_then(Value::as_object))
}

fn depths_for(context: &str, stacks: &[Stack]) -> Vec<Option<usize>> {
    let predicate = if context.trim().is_empty() {
        None
    } else {
        match KeyBindingContextPredicate::parse(context) {
            Ok(predicate) => Some(predicate),
            Err(_) => return vec![None; stacks.len()],
        }
    };
    stacks
        .iter()
        .map(|stack| match &predicate {
            Some(predicate) => predicate.depth_of(&stack.contexts),
            None => Some(stack.contexts.len()),
        })
        .collect()
}

fn action_name(action: &Value) -> String {
    match action {
        Value::String(name) => name.clone(),
        Value::Array(items) => items
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

fn is_allowed(allow: &[AllowedInherited], context: &str, keys: &[String], action: &Value) -> bool {
    let name = action_name(action);
    allow.iter().any(|allowed| {
        allowed.context == context
            && normalize_keystrokes(allowed.keystrokes) == keys
            && allowed.action == name
    })
}

fn analyze(
    inherited: &[Value],
    claims: &[Value],
    stacks: &[&[&str]],
    allow: &[AllowedInherited],
) -> Vec<Analyzed> {
    let stacks = parse_stacks(stacks);
    let globals: Vec<Vec<String>> = EMACS_GLOBAL_KEYS
        .iter()
        .map(|keys| normalize_keystrokes(keys))
        .collect();

    // Binding order in the merged keymap: inherited rows first, then claims.
    // `null` rows are not claims (a non-user null does not shadow in gpui).
    let mut next_ix = 0usize;
    let mut inherited_singles: Vec<Claim> = Vec::new();
    for section in inherited {
        let (context, bindings) = section_parts(section);
        let Some(bindings) = bindings else { continue };
        let depths = depths_for(context, &stacks);
        for (key, action) in bindings {
            let ix = next_ix;
            next_ix += 1;
            let keys = normalize_keystrokes(key);
            if !action.is_null() && keys.len() == 1 {
                inherited_singles.push(Claim {
                    ix,
                    keys,
                    depths: depths.clone(),
                    context: context.to_string(),
                });
            }
        }
    }

    let mut claim_rows = Vec::new();
    for section in claims {
        let (context, bindings) = section_parts(section);
        let Some(bindings) = bindings else { continue };
        let depths = depths_for(context, &stacks);
        for (keys, action) in bindings {
            let ix = next_ix;
            next_ix += 1;
            if action.is_null() {
                continue;
            }
            claim_rows.push(Claim {
                ix,
                keys: normalize_keystrokes(keys),
                depths: depths.clone(),
                context: context.to_string(),
            });
        }
    }

    let mut result = Vec::new();
    for (section_ix, section) in inherited.iter().enumerate() {
        let (context, bindings) = section_parts(section);
        let Some(bindings) = bindings else { continue };
        let depths = depths_for(context, &stacks);
        for (key, action) in bindings {
            let keys = normalize_keystrokes(key);
            if action.is_null() {
                continue;
            }
            if keys.is_empty() || is_allowed(allow, context, &keys, action) {
                continue;
            }
            let mut ghost_in = Vec::new();
            let mut narrow: Vec<String> = Vec::new();
            let mut enabled = 0;
            for (stack_ix, stack) in stacks.iter().enumerate() {
                let Some(depth) = depths[stack_ix] else {
                    continue;
                };
                enabled += 1;
                let deep_enough = |claim: &Claim| {
                    claim.depths[stack_ix].is_some_and(|claim_depth| claim_depth >= depth)
                };
                let shadowed = globals.contains(&keys)
                    || claim_rows
                        .iter()
                        .any(|claim| claim.keys == keys && deep_enough(claim));
                // gpui drops a pending match only when the first exact match
                // (highest depth, then latest row) is a binding added after it.
                // Only a claim can be added after a claim's pending match.
                let replayed = keys.len() == 1 && {
                    let first_exact = inherited_singles
                        .iter()
                        .map(|row| (row, false))
                        .chain(claim_rows.iter().map(|row| (row, true)))
                        .filter(|(row, _)| row.keys == keys)
                        .filter_map(|(row, is_claim)| {
                            row.depths[stack_ix].map(|d| (d, row.ix, is_claim))
                        })
                        .max();
                    claim_rows.iter().any(|claim| {
                        claim.keys.len() >= 2
                            && claim.keys[0] == keys[0]
                            && claim.depths[stack_ix].is_some()
                            && !first_exact.is_some_and(|(_, first_ix, is_claim)| {
                                is_claim && first_ix > claim.ix
                            })
                    })
                };
                let dead = keys.len() >= 2
                    && (1..keys.len()).any(|prefix_len| {
                        claim_rows
                            .iter()
                            .any(|claim| claim.keys == keys[..prefix_len] && deep_enough(claim))
                    });
                let owned = keys.len() >= 2
                    && EMACS_OWNED_FIRST_KEYS
                        .iter()
                        .any(|owned| normalize_keystrokes(owned) == keys[..1])
                    && claim_rows
                        .iter()
                        .any(|claim| claim.keys == keys[..1] && claim.depths[stack_ix].is_some());
                if owned {
                    for claim in &claim_rows {
                        if claim.keys == keys[..1]
                            && claim.depths[stack_ix].is_some()
                            && !narrow.contains(&claim.context)
                        {
                            narrow.push(claim.context.clone());
                        }
                    }
                }
                if shadowed || replayed || dead || owned {
                    ghost_in.push(stack.description.clone());
                }
            }
            if enabled == 0 || ghost_in.is_empty() {
                continue;
            }
            result.push(Analyzed {
                section: section_ix,
                key: key.clone(),
                dropped: ghost_in.len() == enabled,
                narrow,
                row: GhostRow {
                    context: context.to_string(),
                    keystrokes: key.clone(),
                    action: action.to_string(),
                    ghost_in,
                },
            });
        }
    }
    result
}

pub fn find_ghosts(
    inherited: &[Value],
    claims: &[Value],
    stacks: &[&[&str]],
    allow: &[AllowedInherited],
) -> GhostReport {
    let mut report = GhostReport::default();
    for analyzed in analyze(inherited, claims, stacks, allow) {
        if analyzed.dropped {
            report.dropped.push(analyzed.row);
        } else {
            report.partial.push(analyzed.row);
        }
    }
    report
}

/// Removes exactly the `dropped` rows from the inherited sections, keeping
/// order and every other field. A section whose bindings map becomes empty
/// because of the removal is dropped entirely; sections that were already
/// empty are kept.
pub fn drop_ghosts(
    inherited: &[Value],
    claims: &[Value],
    stacks: &[&[&str]],
    allow: &[AllowedInherited],
) -> Vec<Value> {
    let analyzed = analyze(inherited, claims, stacks, allow);
    let dropped: Vec<(usize, &str)> = analyzed
        .iter()
        .filter(|analyzed| analyzed.dropped)
        .map(|analyzed| (analyzed.section, analyzed.key.as_str()))
        .collect();
    // Kept chords on an owned first key (C-k) are ghosts in the stacks where the Emacs keymap
    // binds that key: they move to a section that does not apply there.
    let narrowed: Vec<&Analyzed> = analyzed
        .iter()
        .filter(|analyzed| !analyzed.dropped && !analyzed.narrow.is_empty())
        .collect();

    let mut result = Vec::new();
    for (section_ix, section) in inherited.iter().enumerate() {
        let mut section = section.clone();
        let mut removed_any = false;
        let mut now_empty = false;
        let mut moved = Map::new();
        if let Some(bindings) = section.get_mut("bindings").and_then(Value::as_object_mut) {
            let before = bindings.len();
            let kept: Map<String, Value> = std::mem::take(bindings)
                .into_iter()
                .filter(|(key, action)| {
                    if dropped.iter().any(|(s, k)| *s == section_ix && k == key) {
                        return false;
                    }
                    if narrowed
                        .iter()
                        .any(|a| a.section == section_ix && &a.key == key)
                    {
                        moved.insert(key.clone(), action.clone());
                        return false;
                    }
                    true
                })
                .collect();
            removed_any = kept.len() != before;
            now_empty = kept.is_empty();
            *bindings = kept;
        }
        if !(removed_any && now_empty) {
            result.push(section.clone());
        }
        if !moved.is_empty() {
            let (context, _) = section_parts(&section);
            let mut narrow: Vec<String> = Vec::new();
            for analyzed in &narrowed {
                if analyzed.section == section_ix && moved.contains_key(&analyzed.key) {
                    for claim_context in &analyzed.narrow {
                        if !narrow.contains(claim_context) {
                            narrow.push(claim_context.clone());
                        }
                    }
                }
            }
            let negated = narrow
                .iter()
                .map(|context| format!("!({context})"))
                .collect::<Vec<_>>()
                .join(" && ");
            let context = if context.trim().is_empty() {
                negated
            } else {
                format!("({context}) && {negated}")
            };
            let mut moved_section = section.clone();
            if let Some(object) = moved_section.as_object_mut() {
                object.insert("context".to_string(), Value::String(context));
                object.insert("bindings".to_string(), Value::Object(moved));
            }
            result.push(moved_section);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn section(context: &str, bindings: Value) -> Value {
        json!({ "context": context, "bindings": bindings })
    }

    const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];
    const PICKER: &[&str] = &["Workspace", "Picker", "Editor mode=single_line"];

    #[test]
    fn workspace_row_under_deeper_claim_is_dropped() {
        let inherited = [section("Workspace", json!({"ctrl-a": "a::One"}))];
        let claims = [section("Editor", json!({"ctrl-a": "a::Two"}))];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report.dropped.len(), 1);
        assert!(report.partial.is_empty());
        assert_eq!(report.dropped[0].keystrokes, "ctrl-a");
    }

    #[test]
    fn row_at_claim_depth_is_ghost() {
        let inherited = [section("Editor", json!({"ctrl-a": "a::One"}))];
        let claims = [section(
            "Editor && mode == full",
            json!({"ctrl-a": "a::Two"}),
        )];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report.dropped.len(), 1);
    }

    #[test]
    fn row_deeper_than_claim_is_not_ghost() {
        let inherited = [section("Picker > Editor", json!({"up": "a::One"}))];
        let claims = [section("Workspace", json!({"up": "a::Two"}))];
        let report = find_ghosts(&inherited, &claims, &[PICKER], &[]);
        assert_eq!(report, GhostReport::default());
    }

    #[test]
    fn ghost_in_one_stack_is_partial() {
        let inherited = [section("Workspace", json!({"ctrl-a": "a::One"}))];
        let claims = [section(
            "Editor && mode == full",
            json!({"ctrl-a": "a::Two"}),
        )];
        let report = find_ghosts(&inherited, &claims, &[EDITOR, PICKER], &[]);
        assert!(report.dropped.is_empty());
        assert_eq!(report.partial.len(), 1);
        assert_eq!(report.partial[0].ghost_in, vec![EDITOR.join(" > ")]);
    }

    #[test]
    fn allowed_rows_kept_and_global_keys_shadow_widgets() {
        let allow = [AllowedInherited {
            context: "Workspace",
            keystrokes: "ctrl-n",
            action: "a::One",
            reason: "test",
        }];
        let inherited = [
            section("Workspace", json!({"ctrl-n": "a::One"})),
            section(
                "Picker > Editor",
                json!({"ctrl-n": "a::Down", "tab": "a::Tab"}),
            ),
        ];
        let claims = [section("Editor", json!({"ctrl-q": "a::Two"}))];
        let report = find_ghosts(&inherited, &claims, &[PICKER], &allow);
        assert_eq!(report.dropped.len(), 1);
        assert_eq!(report.dropped[0].action, "\"a::Down\"");
        assert!(report.partial.is_empty());
    }

    #[test]
    fn prefix_claims_kill_single_key_and_continuations() {
        let inherited = [
            section("Workspace", json!({"ctrl-x": "a::Prefix"})),
            section("Workspace", json!({"ctrl-x ctrl-f": "a::Find"})),
        ];
        let claims = [section("Editor", json!({"ctrl-x ctrl-s": "a::Save"}))];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report.dropped.len(), 1);
        assert_eq!(report.dropped[0].keystrokes, "ctrl-x");

        let claims = [section("Editor", json!({"ctrl-x": "a::Exact"}))];
        let inherited = [section("Workspace", json!({"ctrl-x ctrl-f": "a::Find"}))];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report.dropped.len(), 1);
        assert_eq!(report.dropped[0].keystrokes, "ctrl-x ctrl-f");
    }

    #[test]
    fn drop_ghosts_removes_exactly_dropped_rows() {
        let inherited = vec![
            json!({"context": "Workspace", "use_key_equivalents": true, "bindings": {
                "ctrl-b": "a::Keep", "ctrl-a": "a::Ghost", "ctrl-c": null}}),
            section("Workspace", json!({"ctrl-a": "a::OnlyGhost"})),
            section("Nowhere", json!({"ctrl-a": "a::Unreachable"})),
        ];
        let claims = [section("Editor", json!({"ctrl-a": "a::Two"}))];
        let result = drop_ghosts(&inherited, &claims, &[EDITOR], &[]);
        let expected = vec![
            json!({"context": "Workspace", "use_key_equivalents": true, "bindings": {
                "ctrl-b": "a::Keep", "ctrl-c": null}}),
            section("Nowhere", json!({"ctrl-a": "a::Unreachable"})),
        ];
        assert_eq!(result, expected);
    }

    #[test]
    fn null_claims_and_unbind_sections_do_not_ghost() {
        let inherited = [
            section("Workspace", json!({"ctrl-a": "a::One", "ctrl-b": null})),
            section("Workspace", json!({"ctrl-x ctrl-f": "a::Find"})),
        ];
        let claims = [
            section("Editor", json!({"ctrl-a": null, "ctrl-b": "a::Two"})),
            json!({"context": "Editor", "unbind": {"ctrl-x": "a::Prefix"},
                "bindings": {"ctrl-x ctrl-s": null}}),
        ];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report, GhostReport::default());

        let claims = [section("Editor", json!({"ctrl-a": "a::Two"}))];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report.dropped.len(), 1);
        assert_eq!(report.dropped[0].keystrokes, "ctrl-a");
    }

    #[test]
    fn shallower_exact_claim_does_not_discard_prefix_pending() {
        let inherited = [section("Editor", json!({"ctrl-x": "a::Prefix"}))];
        let claims = [section(
            "Workspace",
            json!({"ctrl-x": "a::Exact", "ctrl-x ctrl-s": "a::Save"}),
        )];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report.dropped.len(), 1);
        let claims = [section("Workspace", json!({"ctrl-x": "a::Exact"}))];
        let report = find_ghosts(&inherited, &claims, &[EDITOR], &[]);
        assert_eq!(report, GhostReport::default());
    }

    #[test]
    fn shipped_stacks_parse() {
        for stack in SHIPPED_CONTEXT_STACKS {
            assert!(!stack.is_empty());
            for source in *stack {
                assert!(KeyContext::parse(source).is_ok(), "{source}");
            }
        }
    }
}
