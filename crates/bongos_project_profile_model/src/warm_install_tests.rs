use crate::format::ProfileProblem;
use crate::validate::{Rules, validate};
use crate::warm_install::select;
use crate::{Profile, parse_profile};

const FILE: &str = "profiles/desk/profile.toml";

const BODY: &str = "schema = 1\nname = \"desk\"\n\
[links.l]\npath = \"{home}/l\"\ntarget = \"{home}/t\"\n\
[timers.t]\nat = [\"04:30\"]\n\
[[cache]]\nname = \"c\"\npaths = [\"{home}/c\"]\nkey_files_in = [\"crates\"]\nwriter = \"warm\"\n\
[[install]]\nid = \"dirs\"\nmake_directory = [\"{home}/d\"]\n\
[[install]]\nid = \"link\"\nmake_link = \"l\"\n\
[[install]]\nid = \"var\"\nset_variable = \"all\"\n\
[[install]]\nid = \"timer\"\ninstall_timer = \"t\"\n\
[[install]]\nid = \"prep\"\nrun_command = { script = \"scripts/prep.sh\" }\n\
[[install]]\nid = \"conf\"\nwrite_file = { template = \"templates/c\", path = \"{home}/c.conf\" }\n";

fn profile(warm_extra: &str) -> (String, Profile) {
    let text = format!("{BODY}[warm]\nrun = \"build\"\n{warm_extra}");
    let profile = parse_profile(FILE, &text).unwrap_or_else(|problem| panic!("{problem}"));
    (text, profile)
}

fn errors(profile: &Profile) -> Vec<ProfileProblem> {
    let rules = Rules::with_defaults(Vec::new());
    validate(FILE, profile, &rules)
        .into_iter()
        .filter(|p| !p.warning && p.reason.contains("warm install"))
        .collect()
}

fn ids(steps: &[&crate::format::Install]) -> Vec<String> {
    steps.iter().map(|step| step.id.clone()).collect()
}

#[test]
fn absent_install_selects_the_runnable_steps_in_order_and_lists_the_skipped() {
    let (_, profile) = profile("");
    let selection = select(&profile);
    assert_eq!(ids(&selection.steps), ["dirs", "prep", "conf"]);
    let skipped: Vec<_> = selection.skipped.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(skipped, ["link", "var", "timer"]);
    assert!(errors(&profile).is_empty());
}

#[test]
fn a_named_subset_is_selected_in_declared_order() {
    let (_, profile) = profile("install = [\"conf\", \"dirs\"]\n");
    assert!(errors(&profile).is_empty());
    let selection = select(&profile);
    assert_eq!(ids(&selection.steps), ["conf", "dirs"]);
    assert_eq!(selection.skipped.len(), 4);
}

#[test]
fn an_unknown_entry_is_refused_at_its_line() {
    let (text, profile) = profile("install = [\"dirs\", \"nope\"]\n");
    let found = errors(&profile);
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(
        found[0].reason,
        "warm install entry `nope` names no install step"
    );
    let line = text
        .lines()
        .position(|l| l.starts_with("install = "))
        .unwrap()
        + 1;
    assert_eq!(found[0].line, line);
}

#[test]
fn a_timer_entry_is_refused_naming_its_kind() {
    let (_, profile) = profile("install = [\"timer\"]\n");
    let found = errors(&profile);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].reason.contains("`timer`"), "{found:?}");
    assert!(found[0].reason.contains("install_timer"), "{found:?}");
}

#[test]
fn a_repeated_entry_is_refused() {
    let (_, profile) = profile("install = [\"dirs\", \"dirs\"]\n");
    let found = errors(&profile);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0].reason.contains("`dirs` is listed twice"),
        "{found:?}"
    );
}
