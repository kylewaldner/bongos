use super::*;
use crate::plan::fixtures::{host_is_project, private_with_host};

fn fixture_plans() -> Vec<crate::plan::HostedPlan> {
    vec![
        host_is_project().build().unwrap(),
        private_with_host().build().unwrap(),
    ]
}

#[test]
fn archive_suffix_is_linux_x86_64() {
    assert_eq!(Platform::LinuxX86_64.archive_suffix(), "linux-x86_64");
    assert_eq!(Platform::default().archive_suffix(), "linux-x86_64");
}

#[test]
fn from_label_is_linux_for_every_fixture_label() {
    for label in [
        "ubuntu-latest",
        "ubuntu-24.04",
        "ubuntu-22.04",
        "self-hosted",
        "",
    ] {
        assert_eq!(
            Platform::from_label(label),
            Platform::LinuxX86_64,
            "{label}"
        );
    }
    for plan in fixture_plans() {
        for kind in &plan.kinds {
            assert_eq!(Platform::from_label(&kind.label), Platform::LinuxX86_64);
        }
    }
}

#[test]
fn runner_shell_snippets_are_todays_text() {
    let shell = RunnerShell(Platform::LinuxX86_64);
    assert_eq!(
        shell.sha256_check("expected"),
        "sha256sum --check --strict expected"
    );
    assert_eq!(shell.sha256_file("'a b'"), "sha256sum -- 'a b'");
    assert_eq!(shell.sha256_of_stdin(), "sha256sum");
    assert_eq!(shell.mktemp_dir(), "mktemp -d");
    assert_eq!(shell.hosted_root(), "/tmp/bongos-hosted");
    assert_eq!(shell.app_dir(), "/tmp/bongos-hosted/headless");
    assert_eq!(shell.project_dir(), "/tmp/bongos-hosted/project");
    assert_eq!(shell.data_dir(), "/tmp/bongos-hosted/data");
    assert_eq!(
        shell.headless(),
        "/tmp/bongos-hosted/headless/bin/bongos-headless"
    );
}

#[test]
fn every_fixture_kind_has_the_linux_platform() {
    for plan in fixture_plans() {
        assert!(!plan.kinds.is_empty());
        for kind in &plan.kinds {
            assert_eq!(kind.platform, Platform::LinuxX86_64, "{}", kind.name);
        }
    }
}

#[test]
fn firing_kinds_is_the_trigger_kind() {
    for plan in fixture_plans() {
        let trigger = plan.trigger_kind.as_deref().expect("a trigger kind");
        let names: Vec<&str> = plan
            .firing_kinds()
            .iter()
            .map(|kind| kind.name.as_str())
            .collect();
        assert_eq!(names, vec![trigger]);
    }
}
