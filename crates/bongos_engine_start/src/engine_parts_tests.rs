//! The engine's parts: each kind of process starts today's parts in today's order, a part shared
//! by both is in both orders, and no binary starts a part's crate outside `engine_parts.rs`.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{App, TestAppContext};

use crate::engine_parts::{
    EngineRole, Part, PartGroup, PartRole, not_started_error, order, require, requirement_error,
    run, started, started_line,
};

/// The order a window starts its parts in, written out.
const WINDOW: &[Part] = &[
    Part::ApprovalsWatch,
    Part::ApprovalSigner,
    Part::WindowHosting,
    Part::InboxEngine,
    Part::Work,
    Part::Workflow,
    Part::Checks,
    Part::Lanes,
    Part::Notify,
    Part::Authority,
    Part::Mcp,
    Part::Graph,
    Part::Pools,
    Part::GroupJobs,
    Part::ProjectProfile,
    Part::ProjectCheck,
    Part::Unattended,
    Part::Supervision,
    Part::SupervisionWriter,
    Part::HostedEngine,
    Part::EngineHost,
    Part::WorkSeams,
    Part::LandingGroup,
    Part::RecordsSink,
];

/// The order an engine host starts its parts in, written out.
const HOST: &[Part] = &[
    Part::ApprovalsWatch,
    Part::InboxEngine,
    Part::Work,
    Part::Workflow,
    Part::Checks,
    Part::Lanes,
    Part::Notify,
    Part::Authority,
    Part::Mcp,
    Part::HostedSetup,
    Part::Graph,
    Part::Pools,
    Part::GroupJobs,
    Part::ProjectProfile,
    Part::ProjectCheck,
    Part::Unattended,
    Part::Supervision,
    Part::SupervisionWriter,
    Part::HostedEngine,
    Part::EngineHost,
    Part::NotifyHost,
    Part::CacheFacts,
];

/// Every part, once.
const ALL: &[Part] = &[
    Part::ApprovalsWatch,
    Part::InboxEngine,
    Part::Work,
    Part::Workflow,
    Part::Mcp,
    Part::Checks,
    Part::Lanes,
    Part::Notify,
    Part::NotifyHost,
    Part::HostedSetup,
    Part::Graph,
    Part::Pools,
    Part::GroupJobs,
    Part::WorkSeams,
    Part::LandingGroup,
    Part::ProjectProfile,
    Part::CacheFacts,
    Part::ProjectCheck,
    Part::Unattended,
    Part::Supervision,
    Part::SupervisionWriter,
    Part::HostedEngine,
    Part::EngineHost,
    Part::Authority,
    Part::WindowHosting,
    Part::ApprovalSigner,
    Part::RecordsSink,
];

// The tables, not a run of the real parts: those register process-wide exporters and read the
// process's data directory, which a test must not touch. `run` is checked with stand-in bodies.
#[test]
fn each_role_starts_todays_parts_in_todays_order() {
    assert_eq!(order(EngineRole::Window), WINDOW);
    assert_eq!(order(EngineRole::Host), HOST);
}

// The GitHub authority system is registered before any project opens, so both kinds of process
// start it right after notify (a host test app cannot run the real parts; see the note above).
#[test]
fn authority_starts_right_after_notify_in_both_orders() {
    for role in [EngineRole::Window, EngineRole::Host] {
        let parts = order(role);
        let notify = parts
            .iter()
            .position(|p| *p == Part::Notify)
            .expect("notify");
        assert_eq!(parts.get(notify + 1), Some(&Part::Authority), "{role:?}");
    }
}

// The MCP server starts right after the authority system in both kinds of process, so a node
// launched after start finds the process's own server.
#[test]
fn mcp_starts_right_after_authority_in_both_orders() {
    for role in [EngineRole::Window, EngineRole::Host] {
        let parts = order(role);
        let authority = parts
            .iter()
            .position(|p| *p == Part::Authority)
            .expect("authority");
        assert_eq!(parts.get(authority + 1), Some(&Part::Mcp), "{role:?}");
    }
}

// The project check registers its validation hooks before unattended registers its preflights, in
// both kinds of process. The order is the only faithful check: running the real parts registers
// process-wide state a test must not touch, and `run` with stand-in bodies sees no hooks.
#[test]
fn project_check_starts_right_before_unattended_in_both_orders() {
    for role in [EngineRole::Window, EngineRole::Host] {
        let parts = order(role);
        let unattended = parts
            .iter()
            .position(|p| *p == Part::Unattended)
            .expect("unattended");
        assert_eq!(
            parts.get(unattended.wrapping_sub(1)),
            Some(&Part::ProjectCheck),
            "{role:?}"
        );
    }
}

// A part both kinds of process start comes in one relative order in each.
#[test]
fn both_orders_share_one_relative_order_of_both_parts() {
    let shared = |role| -> Vec<Part> {
        order(role)
            .iter()
            .copied()
            .filter(|part| part.role() == PartRole::Both)
            .collect()
    };
    assert_eq!(shared(EngineRole::Window), shared(EngineRole::Host));
}

#[test]
fn a_part_is_in_the_orders_of_its_roles_only() {
    for &part in ALL {
        let in_window = order(EngineRole::Window).contains(&part);
        let in_host = order(EngineRole::Host).contains(&part);
        let expected = match part.role() {
            PartRole::Both => (true, true),
            PartRole::Window => (true, false),
            PartRole::Host => (false, true),
        };
        assert_eq!((in_window, in_host), expected, "{part:?}");
    }
    for role in [EngineRole::Window, EngineRole::Host] {
        let parts = order(role);
        let mut sorted = parts.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), parts.len(), "{role:?} starts each part once");
    }
}

// Suspected drift, which a later change may align: these window parts are seams the engine runs
// on, not a window's hosting or views, and an engine host starts none of them.
#[test]
fn the_host_lacks_the_windows_seams() {
    // A window's own matters: attaching to or serving a host, signing a person's approvals, and
    // keeping the group records where its row chips read them.
    let window_matters = [Part::WindowHosting, Part::ApprovalSigner, Part::RecordsSink];
    let lacked: Vec<Part> = order(EngineRole::Window)
        .iter()
        .copied()
        .filter(|part| !order(EngineRole::Host).contains(part))
        .filter(|part| !window_matters.contains(part))
        .collect();
    assert_eq!(lacked, vec![Part::WorkSeams, Part::LandingGroup]);
}

#[gpui::test]
fn run_records_each_part_as_it_starts(cx: &mut TestAppContext) {
    let calls: RefCell<Vec<(Part, usize)>> = RefCell::new(Vec::new());
    cx.update(|cx| {
        assert!(started(cx).is_empty(), "nothing started before a run");
        run(
            &[Part::Work, Part::Graph],
            &mut |part, cx: &mut App| calls.borrow_mut().push((part, started(cx).len())),
            cx,
        );
        assert_eq!(started(cx), &[Part::Work, Part::Graph]);
    });
    assert_eq!(calls.into_inner(), vec![(Part::Work, 1), (Part::Graph, 2)]);
}

// The window's views start after `init` returns, so a run of the window's order with stand-in
// bodies records exactly the order the window started its parts in before the views moved.
#[gpui::test]
fn a_run_of_the_windows_order_starts_the_parts_in_the_windows_order(cx: &mut TestAppContext) {
    cx.update(|cx| {
        run(order(EngineRole::Window), &mut |_, _: &mut App| {}, cx);
        assert_eq!(started(cx), WINDOW);
    });
}

// The window's signer setup runs right after the signer part started, and its work setup right
// after the work part and before the workflow part, whatever else the parts do.
#[gpui::test]
fn the_window_setups_run_right_after_their_parts(cx: &mut TestAppContext) {
    use crate::engine_parts::{WindowInputs, WindowParts};
    let log: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let note = |what: &'static str| {
        let log = log.clone();
        move |_: &mut App| log.borrow_mut().push(what.to_string())
    };
    let mut window = WindowParts::new(WindowInputs {
        attached: false,
        after_signer: Box::new(note("after signer")),
        after_work: Box::new(note("after work")),
        inbox_view: Box::new(|_, _, _| {}),
        work_view: Box::new(|_, _, _| {}),
        production_seams: Box::new(|_| {}),
        records_sink: Box::new(|_| {}),
        echo: Box::new(|_, _| {}),
    });
    cx.update(|cx| {
        run(
            order(EngineRole::Window),
            &mut |part, cx: &mut App| {
                log.borrow_mut().push(format!("{part:?}"));
                window.run_after(part, cx);
            },
            cx,
        );
    });
    let log = log.borrow();
    let at = |what: &str| log.iter().position(|line| line == what).expect(what);
    assert_eq!(at("after signer"), at("ApprovalSigner") + 1);
    assert_eq!(at("after work"), at("Work") + 1);
    assert_eq!(at("Workflow"), at("after work") + 1);
}

/// The window's view inits that document "Call after" an engine part, with the part each needs.
const UI_INITS: &[(&str, Part)] = &[
    ("bongos_checks_ui::init", Part::Checks),
    ("bongos_lanes_ui::init", Part::Lanes),
    ("bongos_graph_ui::init", Part::Graph),
    ("bongos_pools_ui::init", Part::Pools),
    ("bongos_project_profile_ui::init", Part::ProjectProfile),
    ("bongos_unattended_ui::init", Part::Unattended),
    ("bongos_notes::init", Part::Work),
];

// What each view init needs is a part of the window, and the views keep the Lanes view's section
// order: pools before the project profile.
#[test]
fn every_view_init_needs_a_part_the_window_starts() {
    for (init, part) in UI_INITS {
        assert!(
            order(EngineRole::Window).contains(part),
            "{init} needs {part:?}, which the window does not start"
        );
    }
    let at = |part| {
        UI_INITS
            .iter()
            .position(|(_, p)| *p == part)
            .expect("listed")
    };
    assert!(at(Part::Pools) < at(Part::ProjectProfile));
}

// A view init gated by `require` panics when its part has not started, even with the parts
// before it started.
#[gpui::test]
#[cfg(debug_assertions)]
#[should_panic(expected = "Pools is not started")]
fn a_view_init_before_its_part_started_panics(cx: &mut TestAppContext) {
    cx.update(|cx| {
        run(&[Part::Lanes, Part::Graph], &mut |_, _: &mut App| {}, cx);
        require(Part::Pools, cx);
    });
}

#[gpui::test]
fn every_view_init_passes_after_the_windows_parts_started(cx: &mut TestAppContext) {
    cx.update(|cx| {
        run(order(EngineRole::Window), &mut |_, _: &mut App| {}, cx);
        for (_, part) in UI_INITS {
            require(*part, cx);
        }
    });
}

// Each order starts its groups in turn: services, then engines, then the extensions that wire one
// engine into another.
#[test]
fn each_order_is_monotone_by_group() {
    for role in [EngineRole::Window, EngineRole::Host] {
        let groups: Vec<PartGroup> = order(role).iter().map(|part| part.group()).collect();
        assert!(groups.is_sorted(), "{role:?}: {groups:?}");
        assert!(
            groups
                .iter()
                .all(|group| !matches!(group, PartGroup::Core | PartGroup::Ui)),
            "{role:?} starts no core or UI part"
        );
    }
}

#[test]
fn every_requirement_starts_earlier_in_each_order_holding_the_part() {
    for &part in ALL {
        for &needed in part.requires() {
            assert_ne!(part, needed, "{part:?} requires itself");
            for role in [EngineRole::Window, EngineRole::Host] {
                let parts = order(role);
                let Some(at) = parts.iter().position(|p| *p == part) else {
                    continue;
                };
                let earlier = parts[..at].contains(&needed);
                assert!(earlier, "{role:?}: {part:?} needs {needed:?} earlier");
            }
        }
    }
}

#[gpui::test]
#[cfg(debug_assertions)]
#[should_panic(expected = "Unattended needs Workflow started first")]
fn a_part_started_before_what_it_needs_panics_naming_it(cx: &mut TestAppContext) {
    cx.update(|cx| {
        run(
            &[Part::Unattended, Part::Workflow],
            &mut |_, _: &mut App| {},
            cx,
        );
    });
}

#[gpui::test]
#[cfg(debug_assertions)]
#[should_panic(expected = "HostedEngine needs SupervisionWriter started first")]
fn the_hosted_engine_started_before_the_supervision_writer_panics_naming_it(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        run(
            &[
                Part::Lanes,
                Part::Pools,
                Part::ProjectProfile,
                Part::Supervision,
                Part::HostedEngine,
                Part::SupervisionWriter,
            ],
            &mut |_, _: &mut App| {},
            cx,
        );
    });
}

#[test]
fn the_hosted_engine_requirement_error_names_it() {
    assert_eq!(
        requirement_error(Part::HostedEngine, Part::SupervisionWriter),
        "HostedEngine needs SupervisionWriter started first"
    );
}

/// Runs `role`'s order with stand-in bodies, but the hosted engine's own, and checks the `github`
/// host command and read mode are served after it. The other parts' real bodies register
/// process-wide state a test must not touch (see the note above the tables).
fn github_is_served_after_the_start_of(role: EngineRole, cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(bongos_engine_host::HostCommands::handler("github", cx).is_none());
        assert!(!bongos_engine_host::ReadModes::is_registered("github", cx));
        run(
            order(role),
            &mut |part, cx: &mut App| {
                if part == Part::HostedEngine {
                    bongos_hosted_engine::init(cx);
                }
            },
            cx,
        );
        assert!(
            bongos_engine_host::HostCommands::handler("github", cx).is_some(),
            "{role:?} serves the github host command"
        );
        assert!(
            bongos_engine_host::ReadModes::is_registered("github", cx),
            "{role:?} serves the github read mode"
        );
    });
}

#[gpui::test]
fn the_windows_start_serves_the_github_command_and_read_mode(cx: &mut TestAppContext) {
    github_is_served_after_the_start_of(EngineRole::Window, cx);
}

#[gpui::test]
fn the_hosts_start_serves_the_github_command_and_read_mode(cx: &mut TestAppContext) {
    github_is_served_after_the_start_of(EngineRole::Host, cx);
}

#[gpui::test]
fn a_part_started_after_what_it_needs_runs(cx: &mut TestAppContext) {
    cx.update(|cx| {
        run(
            &[Part::Workflow, Part::Unattended],
            &mut |_, _: &mut App| {},
            cx,
        );
        assert_eq!(started(cx), &[Part::Workflow, Part::Unattended]);
    });
}

#[gpui::test]
fn a_requirement_outside_the_order_is_not_checked(cx: &mut TestAppContext) {
    cx.update(|cx| {
        run(&[Part::Unattended], &mut |_, _: &mut App| {}, cx);
        assert_eq!(started(cx), &[Part::Unattended]);
    });
}

#[gpui::test]
#[cfg(debug_assertions)]
#[should_panic(expected = "Lanes is not started")]
fn require_panics_naming_a_part_not_started(cx: &mut TestAppContext) {
    cx.update(|cx| require(Part::Lanes, cx));
}

#[gpui::test]
fn require_passes_for_a_started_part(cx: &mut TestAppContext) {
    cx.update(|cx| {
        run(&[Part::Lanes], &mut |_, _: &mut App| {}, cx);
        require(Part::Lanes, cx);
    });
}

// The message a release build logs instead of panicking.
#[test]
fn the_errors_name_the_parts() {
    assert_eq!(
        requirement_error(Part::Unattended, Part::Workflow),
        "Unattended needs Workflow started first"
    );
    assert!(not_started_error(Part::Lanes).starts_with("Lanes is not started"));
}

/// The starts that make a binary call a part's crate.
const PART_CALLS: &[&str] = &[
    "bongos_approvals::watch(",
    "bongos_approvals::window::init_",
    "bongos_engine_host::install_window(",
    "bongos_inbox_engine::init_engine(",
    "bongos_inbox::init(",
    "bongos_work::init(",
    "bongos_workflow::init(",
    "bongos_mcp::init",
    "bongos_mcp::start(",
    "bongos_checks::init(",
    "bongos_lanes::init(",
    "bongos_notify::init(",
    "bongos_notify::set_",
    "bongos_hosted_setup::init(",
    "bongos_graph::init(",
    "bongos_pools::init(",
    "bongos_lanes::group_jobs::init(",
    "install_production_seams(",
    "landing_group::install(",
    "bongos_lanes::group_jobs::set_records_sink(",
    "bongos_project_profile::init(",
    "cache_facts::init(",
    "project_check::init(",
    "bongos_unattended::init(",
    "bongos_supervision::init",
    "bongos_engine_host::init(",
    "bongos_hosted_engine::init(",
    "bongos_authority::init(",
];

/// The sources of the binaries' starts, by name.
const SOURCES: &[(&str, &str)] = &[
    (
        "bongos/src/main.rs",
        include_str!("../../bongos/src/main.rs"),
    ),
    (
        "bongos_engine_start/src/engine_host.rs",
        include_str!("engine_host.rs"),
    ),
    (
        "bongos_engine_start/src/reentry.rs",
        include_str!("reentry.rs"),
    ),
    (
        "bongos_headless/src/main.rs",
        include_str!("../../bongos_headless/src/main.rs"),
    ),
];

/// What a binary calls outside `engine_parts.rs` on purpose: the file, the call, and why.
const ALLOWED: &[(&str, &str, &str)] = &[
    (
        "bongos/src/main.rs",
        "bongos_approvals::init(",
        "the process's approval keys, before the app",
    ),
    (
        "bongos_engine_start/src/reentry.rs",
        "bongos_approvals::init(",
        "the process's approval keys, before the app",
    ),
    (
        "bongos_headless/src/main.rs",
        "bongos_approvals::init(",
        "the process's approval keys, before the app",
    ),
    (
        "bongos/src/main.rs",
        "bongos_approvals::project_sources::init(",
        "a project source: the per-machine records a project removal counts",
    ),
    (
        "bongos/src/main.rs",
        "bongos_inbox::project_sources::init(",
        "a project source: the per-machine records a project removal counts",
    ),
    (
        "bongos/src/main.rs",
        "bongos_work::recent_records::init(",
        "a project source of the window only: its recent projects",
    ),
    (
        "bongos/src/main.rs",
        "bongos_engine_start::set_build_identity(",
        "the version stamp, set before the app",
    ),
    (
        "bongos_headless/src/main.rs",
        "bongos_engine_start::set_build_identity(",
        "the version stamp, set before the app",
    ),
    (
        "bongos_engine_start/src/engine_host.rs",
        "bongos_slack_engine::init_engine_host_in(",
        "part of the host's network setup, a core start",
    ),
    (
        "bongos/src/main.rs",
        "Box::new(bongos_inbox::init)",
        "the window's inbox with its views, a crate a headless binary never links, called by \
         the inbox part",
    ),
    (
        "bongos/src/main.rs",
        "Box::new(bongos_work::init)",
        "the window's work with its views, a crate a headless binary never links, called by the \
         work part",
    ),
    (
        "bongos/src/main.rs",
        "install_production_seams(",
        "the window's group branch seams live in work's view crate, which a headless binary \
         never links; the app makes the call and the seams part runs it at its place",
    ),
    (
        "bongos/src/main.rs",
        "bongos_lanes::group_jobs::set_records_sink(",
        "the window's row chips cache lives in work's view crate, which a headless binary never \
         links; the app makes the call and the records sink part runs it at its place",
    ),
];

/// The calls of `PART_CALLS` in `text`, outside comments, that `allowed` does not name; each
/// starts where no identifier character is right before it.
fn part_calls(text: &str, allowed: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for line in text.lines() {
        let code = line.find("//").map_or(line, |at| &line[..at]);
        for pattern in PART_CALLS {
            for (at, _) in code.match_indices(pattern) {
                let before = code[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                let covered = |call: &&str| {
                    code.match_indices(*call)
                        .any(|(start, _)| start <= at && at < start + call.len())
                };
                if allowed.iter().any(covered) {
                    continue;
                }
                found.push(code.trim().to_string());
            }
        }
    }
    found
}

#[test]
fn the_scan_finds_a_part_started_outside_the_parts() {
    let seeded = "    bongos_lanes::init(cx);\n    bongos_lanes_ui::init(cx);\n    \
                  // bongos_graph::init(cx);\n    my_bongos_pools::init(cx);\n";
    assert_eq!(part_calls(seeded, &[]), vec!["bongos_lanes::init(cx);"]);
    let seams = "    bongos_work::install_production_seams(None, cx);\n";
    assert_eq!(part_calls(seams, &[]).len(), 1);
    assert!(part_calls(seams, &["install_production_seams("]).is_empty());
}

#[test]
fn no_binary_starts_a_part_outside_the_parts() {
    let mut violations = Vec::new();
    for (name, text) in SOURCES {
        let allowed: Vec<&str> = ALLOWED
            .iter()
            .filter(|(file, _, _)| file == name)
            .map(|(_, call, _)| *call)
            .collect();
        for call in part_calls(text, &allowed) {
            violations.push(format!("{name}: {call}"));
        }
    }
    assert!(
        violations.is_empty(),
        "a binary starts a part's crate outside engine_parts.rs:\n{}",
        violations.join("\n")
    );
    for (file, call, reason) in ALLOWED {
        let (_, text) = SOURCES
            .iter()
            .find(|(name, _)| name == file)
            .unwrap_or_else(|| panic!("{file} is scanned"));
        assert!(
            text.contains(call),
            "{file} no longer holds {call} ({reason}); drop it from the allowed calls"
        );
    }
}

#[test]
fn claude_md_states_the_engine_wiring_section() {
    let text = include_str!("../../../CLAUDE.md");
    let buffer = text
        .find("## Every surface is a buffer")
        .expect("the every-surface rule heading is missing");
    let heading = text
        .find("## Engine wiring")
        .expect("CLAUDE.md lost its Engine wiring heading");
    let gpui = text.find("\n# GPUI").expect("the GPUI heading is missing");
    assert!(
        buffer < heading && heading < gpui,
        "the Engine wiring section must sit after the every-surface rule and before GPUI"
    );
    let section = &text[heading..gpui];
    for needle in [
        "bongos_registry",
        "Registry",
        "LocalRegistry",
        "Slot",
        "engine_parts",
        "requires",
        "engine-wiring-check",
        "engine-wiring-baseline",
    ] {
        assert!(
            section.contains(needle),
            "the Engine wiring section lost {needle}"
        );
    }
}

#[test]
fn the_started_line_names_the_role_and_the_parts_in_order() {
    assert_eq!(
        started_line(
            EngineRole::Host,
            &[Part::ApprovalsWatch, Part::InboxEngine, Part::Work]
        ),
        "engine parts (host): ApprovalsWatch, InboxEngine, Work"
    );
    assert_eq!(
        started_line(EngineRole::Window, &[Part::Work]),
        "engine parts (window): Work"
    );
    assert_eq!(
        started_line(EngineRole::Window, &[]),
        "engine parts (window): "
    );
}
