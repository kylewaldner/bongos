//! The settings of GitHub-hosted lanes: `definitions/github/github.toml` parsed with line numbers,
//! and their validation.
//!
//! [`HostedSettings::parse`] reads the text, refuses unknown keys, wrong types and negative or
//! oversized numbers, then runs [`HostedSettings::validate`], so a successful parse is a valid
//! value. `validate` can be called on its own for a value built or edited in code.
//!
//! Every provider limit is a value of the file (`provider_job_limit_minutes`, `account_jobs`);
//! this crate only holds their defaults. Nothing here defaults a name: the workflow host, the
//! release source and every token (secret) name stay `None` until the file sets them.

pub mod acted;
pub mod actions;
pub mod alerts;
pub mod budget;
pub mod cache_budget;
pub mod cache_key;
pub mod cache_paths;
pub mod changed;
pub mod dispatch;
pub mod fan;
pub mod generate;
pub mod healing;
pub mod note;
pub mod plan;
pub mod prune;
pub mod requirements;
pub mod setup;
pub mod tokens;
pub mod warm;

mod settings;

#[cfg(test)]
mod acted_tests;
#[cfg(test)]
mod alerts_tests;
#[cfg(test)]
mod budget_tests;
#[cfg(test)]
mod cache_key_tests;
#[cfg(test)]
mod cache_paths_tests;
#[cfg(test)]
mod changed_tests;
#[cfg(test)]
mod fan_tests;
#[cfg(test)]
mod healing_tests;
#[cfg(test)]
mod prune_tests;
#[cfg(test)]
mod requirements_tests;
#[cfg(test)]
mod setup_tests;
#[cfg(test)]
mod tokens_tests;
#[cfg(test)]
mod warm_tests;

pub use settings::*;
#[cfg(test)]
use std::collections::BTreeMap;

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = r#"schema = 1
workflow_host = "app"
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"

[switches]
dispatch = true
health_actions = true
two_lanes = false
stacking = true
cancel = true

[caps]
account_jobs = 20
reserve_jobs = 4
total = 16
kind = { implement = 8, finish = 2 }

[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
wake = "WAKE_TOKEN"
agent = "AGENT_TOKEN"

[timing]
timer_minutes = 10
provider_job_limit_minutes = 360
job_minutes = 330
stop_new_work_minutes = 210
push_interval_minutes = 15
progress_seconds = 300
unknown_run_grace_minutes = 60
start_grace_minutes = 10
queued_grace_minutes = 30
idle_exit_seconds = 120
max_pause_minutes = 360
max_attempts = 3
max_limit_ends = 6
unit_minutes = 0
"#;

    fn errors(text: &str) -> Vec<Diagnostic> {
        HostedSettings::parse(text).expect_err("the text should be refused")
    }

    fn assert_error_at(text: &str, line: usize, needle: &str) {
        let found = errors(text);
        assert!(
            found
                .iter()
                .any(|d| d.line == line && d.message.contains(needle)),
            "no error at line {line} containing {needle:?} in {found:?}"
        );
    }

    #[test]
    fn hosted_the_example_parses_to_the_expected_value() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        let expected = HostedSettings {
            schema: 1,
            workflow_host: Some("app".into()),
            release_source: Some("https://example.com/owner/repo/releases".into()),
            trigger_kind: Some("implement".into()),
            switches: Switches {
                dispatch: true,
                health_actions: true,
                two_lanes: false,
                stacking: true,
                cancel: true,
            },
            caps: Caps {
                account_jobs: 20,
                reserve_jobs: 4,
                total: 16,
                fan_out: 8,
                kinds: BTreeMap::from([("implement".to_string(), 8), ("finish".to_string(), 2)]),
                shares: BTreeMap::from([
                    ("implement".to_string(), KindShare::Fixed(8)),
                    ("finish".to_string(), KindShare::Fixed(2)),
                ]),
                ..Caps::default()
            },
            tokens: Tokens {
                project: Some("PROJECT_TOKEN".into()),
                project_repository: Some("PROJECT_REPOSITORY".into()),
                actions: Some("job".into()),
                wake: Some("WAKE_TOKEN".into()),
                agent: Some("AGENT_TOKEN".into()),
            },
            timing: Timing::default(),
            fan: FanSettings::default(),
            self_healing: SelfHealing::default(),
            approvals: Approvals::default(),
            cache: CacheSettings::default(),
            alerts: Alerts::default(),
            lines: KeyLines::default(),
        };
        assert_eq!(parsed, expected);
        assert!(parsed.tokens.actions_uses_job_token());
        assert_eq!(parsed.caps.kind_cap("implement"), 8);
        assert_eq!(parsed.caps.kind_cap("finish"), 2);
        assert_eq!(parsed.caps.kind_cap("anything"), 1);
        assert!(parsed.validate().is_empty());
    }

    #[test]
    fn hosted_budget_keys_absent_keep_today_s_values() {
        let parsed = HostedSettings::parse("schema = 1\n").unwrap();
        assert_eq!(parsed.caps.hosted_jobs, None);
        assert_eq!(parsed.caps.fan_room, None);
        assert_eq!(parsed.caps.aging_minutes, 60);
        assert!(parsed.caps.shares.is_empty());
        assert_eq!(parsed.fan.wait_policy, WaitPolicy::Wait);
        assert!(!parsed.fan.allow_local);
        assert!(!parsed.written("caps.hosted_jobs"));
    }

    #[test]
    fn hosted_each_form_of_kind_parses() {
        let text = "schema = 1\n[caps]\nhosted_jobs = 10\nfan_room = 2\naging_minutes = 5\n[caps.kind]\na = 3\nb = { min = 2 }\nc = \"rest\"\n";
        let parsed = HostedSettings::parse(text).unwrap();
        assert_eq!(parsed.caps.shares["a"], KindShare::Fixed(3));
        assert_eq!(parsed.caps.shares["b"], KindShare::Min(2));
        assert_eq!(parsed.caps.shares["c"], KindShare::Rest);
        assert_eq!(parsed.caps.kind_cap("a"), 3);
        assert_eq!(parsed.caps.kind_cap("b"), 2);
        assert_eq!(parsed.caps.kind_cap("c"), 1);
        assert_eq!(parsed.caps.hosted_jobs, Some(10));
        assert_eq!(parsed.caps.fan_room, Some(2));
        assert_eq!(parsed.caps.aging_minutes, 5);
        assert!(parsed.written("caps.hosted_jobs"));
        assert!(parsed.written("caps.kind.b"));
        assert!(!parsed.written("caps.fan_room_x"));
    }

    #[test]
    fn hosted_bad_budget_values_are_refused_at_their_line() {
        assert_error_at(
            "schema = 1\n[caps.kind]\nb = { min = 0 }\n",
            3,
            "at least 1",
        );
        assert_error_at("schema = 1\n[caps.kind]\nb = \"half\"\n", 3, "\"half\"");
        assert_error_at("schema = 1\n[caps]\nhosted_jobs = 0\n", 3, "hosted_jobs");
        assert_error_at(
            "schema = 1\n[fan]\nwait_policy = \"sometimes\"\n",
            3,
            "wait_policy",
        );
    }

    #[test]
    fn hosted_local_wait_policy_needs_allow_local() {
        assert_error_at(
            "schema = 1\n[fan]\nwait_policy = \"local\"\n",
            3,
            "allow_local",
        );
        let ok = "schema = 1\n[fan]\nwait_policy = \"local\"\nallow_local = true\n";
        assert_eq!(
            HostedSettings::parse(ok).unwrap().fan.wait_policy,
            WaitPolicy::Local
        );
    }

    #[test]
    fn hosted_jobs_above_a_written_account_jobs_is_refused() {
        let over = "schema = 1\n[caps]\naccount_jobs = 40\nreserve_jobs = 0\nhosted_jobs = 60\n";
        assert_error_at(over, 5, "hosted_jobs (60) is above account_jobs (40)");
        let unwritten = "schema = 1\n[caps]\nhosted_jobs = 60\n";
        assert!(HostedSettings::parse(unwritten).is_ok());
    }

    #[test]
    fn hosted_an_empty_file_with_the_schema_has_the_defaults_and_no_names() {
        let parsed = HostedSettings::parse("schema = 1\n").unwrap();
        assert_eq!(parsed, HostedSettings::default());
        assert_eq!(parsed.switches, Switches::default());
        assert_eq!(parsed.timing.job_minutes, 330);
        assert_eq!(parsed.caps.account_jobs, 20);
        assert_eq!(parsed.workflow_host, None);
        assert_eq!(parsed.release_source, None);
        assert_eq!(parsed.tokens, Tokens::default());
    }

    #[test]
    fn hosted_absent_switches_are_all_false() {
        let parsed = HostedSettings::parse("schema = 1\n[caps]\ntotal = 2\n").unwrap();
        assert_eq!(
            parsed.switches,
            Switches {
                dispatch: false,
                health_actions: false,
                two_lanes: false,
                stacking: false,
                cancel: false,
            }
        );
    }

    #[test]
    fn hosted_unknown_keys_name_their_line_at_every_level() {
        assert_error_at("schema = 1\nbogus = 1\n", 2, "unknown key \"bogus\"");
        assert_error_at(
            "schema = 1\n\n[switches]\ndispatch = true\nbogus = true\n",
            5,
            "[switches]",
        );
        assert_error_at("schema = 1\n[caps]\ntotal = 4\nbogus = 1\n", 4, "[caps]");
        assert_error_at("schema = 1\n[tokens]\n\nbogus = \"X\"\n", 4, "[tokens]");
        assert_error_at("schema = 1\n[timing]\nbogus = 1\n", 3, "[timing]");
    }

    #[test]
    fn hosted_wrong_types_name_their_line() {
        assert_error_at("schema = \"1\"\n", 1, "wrong type");
        assert_error_at("schema = 1\nworkflow_host = 4\n", 2, "must be a string");
        assert_error_at(
            "schema = 1\n[switches]\n\ncancel = \"yes\"\n",
            4,
            "true or false",
        );
        assert_error_at("schema = 1\n[caps]\ntotal = \"x\"\n", 3, "whole number");
        assert_error_at(
            "schema = 1\n[caps]\nkind = { implement = \"x\" }\n",
            3,
            "whole number",
        );
        assert_error_at("schema = 1\n[tokens]\nwake = true\n", 3, "string");
        assert_error_at(
            "schema = 1\n[timing]\n\ntimer_minutes = 1.5\n",
            4,
            "whole number",
        );
        assert_error_at("schema = 1\ntiming = 3\n", 2, "must be a table");
    }

    #[test]
    fn hosted_out_of_range_numbers_name_their_line() {
        assert_error_at("schema = 1\n[timing]\ntimer_minutes = 0\n", 3, "at least 1");
        assert_error_at("schema = 1\n[timing]\n\njob_minutes = 0\n", 4, "at least 1");
        assert_error_at("schema = 1\n[timing]\nmax_attempts = 0\n", 3, "at least 1");
        assert_error_at(
            "schema = 1\n[timing]\npush_interval_minutes = 0\n",
            3,
            "at least 1",
        );
        assert_error_at(
            "schema = 1\n[timing]\n\nprogress_seconds = 0\n",
            4,
            "at least 1",
        );
        assert_error_at(
            "schema = 1\n[timing]\nprogress_seconds = -5\n",
            3,
            "out of range",
        );
        assert_error_at(
            "schema = 1\n[timing]\nmax_attempts = 99999999999\n",
            3,
            "out of range",
        );
        assert_error_at("schema = 1\n[caps]\ntotal = 0\n", 3, "at least 1");
        assert_error_at(
            "schema = 1\n[caps]\nkind = { implement = -1 }\n",
            3,
            "out of range",
        );
    }

    #[test]
    fn hosted_an_empty_name_is_refused() {
        assert_error_at("schema = 1\n[tokens]\nagent = \"\"\n", 3, "empty");
    }

    #[test]
    fn hosted_a_job_longer_than_the_provider_limit_is_refused() {
        let text = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 121\nstop_new_work_minutes = 60\n";
        assert_error_at(text, 4, "above provider_job_limit_minutes");
        let ok = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 120\nstop_new_work_minutes = 60\n";
        assert!(HostedSettings::parse(ok).is_ok());
        // The default job length is above a smaller declared limit.
        assert_error_at(
            "schema = 1\n[timing]\nprovider_job_limit_minutes = 100\n",
            3,
            "provider_job_limit_minutes",
        );
    }

    #[test]
    fn hosted_a_total_above_the_account_less_the_reserve_is_refused() {
        let over = "schema = 1\n[caps]\naccount_jobs = 10\nreserve_jobs = 4\ntotal = 7\n";
        assert_error_at(over, 5, "above account_jobs");
        let exact = "schema = 1\n[caps]\naccount_jobs = 10\nreserve_jobs = 4\ntotal = 6\n";
        assert!(HostedSettings::parse(exact).is_ok());
    }

    #[test]
    fn hosted_stop_new_work_must_be_before_the_job_ends() {
        let equal = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 100\n";
        assert_error_at(equal, 4, "must be below job_minutes");
        let above = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 150\n";
        assert_error_at(above, 4, "must be below job_minutes");
        let below = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 99\n";
        assert!(HostedSettings::parse(below).is_ok());
    }

    #[test]
    fn hosted_the_schema_must_be_present_and_one() {
        assert_error_at("", 1, "missing key \"schema\"");
        assert_error_at("workflow_host = \"app\"\n", 1, "missing key \"schema\"");
        assert_error_at("\nschema = 2\n", 2, "unsupported schema 2");
    }

    #[test]
    fn hosted_a_syntax_error_names_its_line() {
        assert_error_at("schema = 1\n[timing\n", 2, "");
    }

    fn with_fan(extra: &str) -> String {
        format!("{EXAMPLE}{extra}")
    }

    #[test]
    fn hosted_fan_settings_parse_to_their_values() {
        let text = EXAMPLE.replace("total = 16\n", "total = 16\nfan_out = 6\n")
            + "\n[fan]\nmax_branches = 12\nwait_minutes = 20\nretries = 2\njob_minutes = 45\npoll_seconds = 30\nevidence_bytes = 1000\ncache = \"none\"\n";
        let parsed = HostedSettings::parse(&text).unwrap();
        assert_eq!(parsed.caps.fan_out, 6);
        assert_eq!(
            parsed.fan,
            FanSettings {
                max_branches: 12,
                wait_minutes: 20,
                retries: 2,
                job_minutes: 45,
                poll_seconds: 30,
                evidence_bytes: 1000,
                cache: FanCache::None,
                ..FanSettings::default()
            }
        );
        let restore = with_fan("\n[fan]\ncache = \"restore\"\n");
        assert_eq!(
            HostedSettings::parse(&restore).unwrap().fan.cache,
            FanCache::Restore
        );
    }

    #[test]
    fn hosted_cache_defaults_apply_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(
            parsed.cache,
            CacheSettings {
                keyed: true,
                quota_gb: 10,
                restore_minutes: 5,
                write_roots: Vec::new(),
            }
        );
        let parsed = HostedSettings::parse(
            "schema = 1\n[cache]\nkeyed = true\nquota_gb = 20\nrestore_minutes = 7\n",
        )
        .unwrap();
        assert_eq!(
            parsed.cache,
            CacheSettings {
                keyed: true,
                quota_gb: 20,
                restore_minutes: 7,
                write_roots: Vec::new(),
            }
        );
    }

    #[test]
    fn cache_keyed_defaults_to_true() {
        assert!(HostedSettings::parse("schema = 1\n").unwrap().cache.keyed);
        assert!(
            HostedSettings::parse("schema = 1\n[cache]\n")
                .unwrap()
                .cache
                .keyed
        );
        assert!(
            !HostedSettings::parse("schema = 1\n[cache]\nkeyed = false\n")
                .unwrap()
                .cache
                .keyed
        );
    }

    #[test]
    fn hosted_cache_unknown_keys_are_errors() {
        assert_error_at(
            "schema = 1\n[cache]\nbogus = 1\n",
            3,
            "unknown key \"bogus\"",
        );
        assert_error_at("schema = 1\n[cache]\nkeyed = 3\n", 3, "wrong type");
    }

    #[test]
    fn hosted_fan_defaults_apply_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(parsed.caps.fan_out, 8);
        assert_eq!(
            parsed.fan,
            FanSettings {
                max_branches: 16,
                wait_minutes: 30,
                retries: 1,
                job_minutes: 60,
                poll_seconds: 60,
                evidence_bytes: 262_144,
                cache: FanCache::Restore,
                wait_policy: WaitPolicy::Wait,
                allow_local: false,
            }
        );
    }

    #[test]
    fn hosted_fan_evidence_bytes_bounds() {
        let base = "schema = 1\n[fan]\n";
        assert_error_at(
            &format!("{base}evidence_bytes = 0\n"),
            3,
            "evidence_bytes is out of range",
        );
        assert_error_at(
            &format!("{base}evidence_bytes = {}\n", FAN_EVIDENCE_BYTES_MAX + 1),
            3,
            "above the fan evidence record budget",
        );
        let at_max = format!("{base}evidence_bytes = {FAN_EVIDENCE_BYTES_MAX}\n");
        assert_eq!(
            HostedSettings::parse(&at_max).unwrap().fan.evidence_bytes,
            FAN_EVIDENCE_BYTES_MAX
        );
    }

    #[test]
    fn hosted_fan_unknown_keys_and_bad_values_name_their_line() {
        let base = "schema = 1\n[fan]\n";
        assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
        assert_error_at(
            "schema = 1\n[caps]\nfan_outs = 3\n",
            3,
            "unknown key \"fan_outs\"",
        );
        for key in [
            "max_branches",
            "wait_minutes",
            "retries",
            "job_minutes",
            "poll_seconds",
            "evidence_bytes",
        ] {
            assert_error_at(&format!("{base}{key} = \"x\"\n"), 3, "wrong type");
            assert_error_at(&format!("{base}{key} = -1\n"), 3, "out of range");
        }
        assert_error_at("schema = 1\n[caps]\nfan_out = true\n", 3, "wrong type");
        assert_error_at(&format!("{base}cache = 3\n"), 3, "wrong type");
        assert_error_at(
            &format!("{base}cache = \"warm\"\n"),
            3,
            "\"restore\" or \"none\"",
        );
        assert_error_at("schema = 1\nfan = 3\n", 2, "[fan] must be a table");
    }

    #[test]
    fn hosted_fan_refusals() {
        assert_error_at(
            "schema = 1\n[caps]\ntotal = 4\nfan_out = 5\n",
            4,
            "fan_out (5) is above total (4)",
        );
        assert!(HostedSettings::parse("schema = 1\n[caps]\ntotal = 4\nfan_out = 4\n").is_ok());
        assert_error_at(
            "schema = 1\n[timing]\nprovider_job_limit_minutes = 100\njob_minutes = 90\nstop_new_work_minutes = 50\n[fan]\njob_minutes = 101\n",
            7,
            "above provider_job_limit_minutes",
        );
        assert_error_at("schema = 1\n[fan]\nmax_branches = 0\n", 3, "at least 1");
    }

    const HEALING_ALL: &str = "schema = 1\n[self_healing]\nqueue = \"heals\"\nmax_heals = 5\nheal_wait_minutes = 30\nrepair_depth = 3\nevidence_every_minutes = 15\nevidence_max_kib = 512\nstops_kept = 7\n";

    #[test]
    fn hosted_self_healing_is_off_with_defaults_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(parsed.self_healing, SelfHealing::default());
        assert!(!parsed.self_healing.enabled);
        assert_eq!(parsed.self_healing.queue, None);
        assert_eq!(parsed.self_healing.max_heals, 2);
        assert_eq!(parsed.self_healing.heal_wait_minutes, 45);
        assert_eq!(parsed.self_healing.repair_depth, 2);
        assert_eq!(parsed.self_healing.evidence_every_minutes, 10);
        assert_eq!(parsed.self_healing.evidence_max_kib, 256);
        assert_eq!(parsed.self_healing.stops_kept, 20);
    }

    #[test]
    fn hosted_self_healing_keys_parse_to_their_values() {
        let parsed = HostedSettings::parse(HEALING_ALL).unwrap();
        assert_eq!(
            parsed.self_healing,
            SelfHealing {
                enabled: false,
                queue: Some("heals".into()),
                max_heals: 5,
                heal_wait_minutes: 30,
                repair_depth: 3,
                evidence_every_minutes: 15,
                evidence_max_kib: 512,
                stops_kept: 7,
            }
        );
    }

    #[test]
    fn hosted_self_healing_enabled_parses_with_a_queue_and_is_refused_without() {
        let text = "schema = 1\n[self_healing]\nqueue = \"heals\"\nenabled = true\n";
        let parsed = HostedSettings::parse(text).unwrap();
        assert!(parsed.self_healing.enabled);
        assert_eq!(parsed.self_healing.queue.as_deref(), Some("heals"));
        let found = errors("schema = 1\n[self_healing]\nenabled = true\n");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].message.contains("queue is required"), "{found:?}");
        assert!(HostedSettings::parse("schema = 1\n[self_healing]\nenabled = false\n").is_ok());
    }

    #[test]
    fn hosted_self_healing_unknown_keys_and_wrong_types_name_their_line() {
        let base = "schema = 1\n[self_healing]\n";
        assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
        assert_error_at(&format!("{base}enabled = 1\n"), 3, "wrong type");
        assert_error_at(&format!("{base}queue = 3\n"), 3, "wrong type");
        for key in [
            "max_heals",
            "heal_wait_minutes",
            "repair_depth",
            "evidence_every_minutes",
            "evidence_max_kib",
            "stops_kept",
        ] {
            assert_error_at(&format!("{base}{key} = \"x\"\n"), 3, "wrong type");
            assert_error_at(&format!("{base}{key} = -1\n"), 3, "out of range");
        }
        assert_error_at(
            "schema = 1\nself_healing = 3\n",
            2,
            "[self_healing] must be a table",
        );
    }

    #[test]
    fn hosted_self_healing_validation_refuses_on_without_queue_and_zero_depth() {
        let mut settings = HostedSettings::default();
        settings.self_healing = SelfHealing::on_for_tests("heals");
        assert!(settings.validate().is_empty());
        settings.self_healing.queue = None;
        let found = settings.validate();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].message.contains("queue is required"), "{found:?}");

        let mut settings = HostedSettings::default();
        settings.self_healing.repair_depth = 0;
        assert!(settings.validate()[0].message.contains("at least 1"));
        assert_error_at(
            "schema = 1\n[self_healing]\nrepair_depth = 0\n",
            3,
            "at least 1",
        );
    }

    #[test]
    fn hosted_approvals_are_off_when_absent() {
        let parsed = HostedSettings::parse(EXAMPLE).unwrap();
        assert_eq!(parsed.approvals, Approvals::default());
        assert!(!parsed.approvals.unattended);
        let parsed =
            HostedSettings::parse("schema = 1\n[approvals]\nunattended = false\n").unwrap();
        assert!(!parsed.approvals.unattended);
    }

    #[test]
    fn hosted_approvals_unknown_keys_and_wrong_types_name_their_line() {
        let base = "schema = 1\n[approvals]\n";
        assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
        assert_error_at(&format!("{base}unattended = 1\n"), 3, "wrong type");
        assert_error_at(
            "schema = 1\napprovals = 3\n",
            2,
            "[approvals] must be a table",
        );
    }

    #[test]
    fn hosted_unattended_approvals_need_self_healing_on() {
        let mut settings = HostedSettings::default();
        settings.approvals.unattended = true;
        let found = settings.validate();
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0]
                .message
                .contains("unattended approvals need self-healing on"),
            "{found:?}"
        );
        settings.self_healing = SelfHealing::on_for_tests("heals");
        assert!(settings.validate().is_empty());
        assert_error_at(
            "schema = 1\n[self_healing]\nenabled = false\n[approvals]\nunattended = true\n",
            5,
            "need self-healing on",
        );
    }

    #[test]
    fn hosted_spread_limit_names_the_smallest() {
        let mut settings = HostedSettings::default();
        settings.fan.max_branches = 3;
        assert_eq!(settings.spread_limit(), (3, "fan.max_branches"));
        settings.fan.max_branches = 16;
        settings.caps.fan_out = 4;
        assert_eq!(settings.spread_limit(), (4, "caps.fan_out"));
        settings.caps.fan_out = 8;
        settings.caps.total = 5;
        assert_eq!(settings.spread_limit(), (5, "caps.total"));
    }

    #[test]
    fn hosted_spread_limit_prefers_the_first_name_on_a_tie() {
        let mut settings = HostedSettings::default();
        settings.fan.max_branches = 5;
        settings.caps.fan_out = 5;
        settings.caps.total = 5;
        assert_eq!(settings.spread_limit(), (5, "fan.max_branches"));
        settings.fan.max_branches = 9;
        assert_eq!(settings.spread_limit(), (5, "caps.fan_out"));
    }

    #[test]
    fn hosted_validate_checks_a_value_built_in_code() {
        let mut settings = HostedSettings::default();
        assert!(settings.validate().is_empty());
        settings.timing.job_minutes = 400;
        assert_eq!(settings.validate().len(), 1);
    }

    fn alerts_text(body: &str) -> String {
        format!("schema = 1\n[alerts]\n{body}")
    }

    #[test]
    fn hosted_absent_alerts_table_is_off_with_defaults() {
        let parsed = HostedSettings::parse("schema = 1\n").unwrap();
        assert_eq!(parsed.alerts, Alerts::default());
        assert!(!parsed.alerts.is_on());
        assert_eq!(parsed.alerts.update_every_hours, 24);
        assert!(parsed.alerts.assignees.is_empty());
    }

    #[test]
    fn hosted_alerts_keys_without_a_repository_parse() {
        let parsed = HostedSettings::parse(&alerts_text(
            "assignees = [\"octocat\", \"a-b\"]\ntoken = \"ALERTS\"\nupdate_every_hours = 6\n",
        ))
        .unwrap();
        assert_eq!(parsed.alerts.assignees, ["octocat", "a-b"]);
        assert_eq!(parsed.alerts.token.as_deref(), Some("ALERTS"));
        assert_eq!(parsed.alerts.update_every_hours, 6);
        assert!(!parsed.alerts.is_on());
    }

    #[test]
    fn hosted_alerts_on_for_tests_is_on_and_valid() {
        let alerts = Alerts::on_for_tests("owner/issues");
        assert!(alerts.is_on());
        let settings = HostedSettings {
            alerts,
            ..HostedSettings::default()
        };
        assert_eq!(settings.validate(), Vec::new());
        assert!(settings.alerts.token_is_any_of(["X", "ALERTS_TOKEN"]));
        assert!(!settings.alerts.token_is_any_of(["X"]));
    }

    #[test]
    fn hosted_a_set_issue_repository_is_accepted_and_carried_through() {
        let parsed = HostedSettings::parse(&alerts_text(
            "\nissue_repository = \"owner/issues\"\ntoken = \"ALERTS\"\n",
        ))
        .unwrap();
        assert_eq!(
            parsed.alerts.issue_repository.as_deref(),
            Some("owner/issues")
        );
        assert!(parsed.alerts.is_on());
    }

    #[test]
    fn hosted_a_bad_alert_slug_is_refused_with_its_line() {
        assert_error_at(
            &alerts_text("issue_repository = \"no-slash\"\ntoken = \"ALERTS\"\n"),
            3,
            "owner/name",
        );
    }

    #[test]
    fn hosted_write_roots_are_normalized_and_system_folders_refused() {
        let with = |entry: &str| format!("schema = 1\n[cache]\nwrite_roots = [\"{entry}\"]\n");
        let parsed = HostedSettings::parse(&with("/mnt//data/")).unwrap();
        assert_eq!(parsed.cache.write_roots, ["/mnt/data"]);
        assert_eq!(
            HostedSettings::parse(&with("/mnt"))
                .unwrap()
                .cache
                .write_roots,
            ["/mnt"]
        );
        for entry in [
            "/",
            "//",
            "/etc/x",
            "/usr",
            "/var/",
            "rel/x",
            "/mnt/../etc",
            "/a/./b",
        ] {
            assert_error_at(&with(entry), 3, &format!("write_roots entry \"{entry}\""));
        }
    }

    #[test]
    fn hosted_a_bad_assignee_login_is_refused_with_its_line() {
        for login in ["-lead", "has space", "", "under_score", &"a".repeat(40)] {
            assert_error_at(
                &alerts_text(&format!("\nassignees = [\"{login}\"]\n")),
                4,
                "not a GitHub login",
            );
        }
    }

    #[test]
    fn hosted_a_missing_alert_token_is_refused_with_a_line() {
        assert_error_at(
            &alerts_text("issue_repository = \"owner/issues\"\n"),
            3,
            "token is required",
        );
    }

    #[test]
    fn hosted_an_alert_token_equal_to_another_token_name_is_refused() {
        assert_error_at(
            "schema = 1\n[tokens]\nwake = \"WAKE\"\n[alerts]\nissue_repository = \"owner/issues\"\ntoken = \"WAKE\"\n",
            6,
            "already a name in [tokens]",
        );
    }

    #[test]
    fn hosted_zero_update_every_hours_is_refused_with_its_line() {
        assert_error_at(&alerts_text("\nupdate_every_hours = 0\n"), 4, "at least 1");
    }

    #[test]
    fn hosted_an_unknown_alerts_key_is_refused_with_its_line() {
        assert_error_at(&alerts_text("\nbogus = 1\n"), 4, "[alerts]");
    }
}
