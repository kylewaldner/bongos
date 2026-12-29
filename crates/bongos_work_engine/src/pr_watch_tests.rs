//! The pull request watch: a merged pull request writes `merged` through `set_result` and frees the
//! task waiting on it, a closed one writes `closed`, an open one is left, the poll interval follows
//! the clock the test passes in, and a provider error, a missing `gh` sign-in and the setting off
//! each change nothing.

use std::cell::Cell;

use bongos_forge::{CallOptions, FakeForge, ForgeError, PrInfo, PrState};
use bongos_work_model::derive::blocked;
use bongos_work_model::fixtures::{after, ctx, file_mut, find, id_of, pr_ship, tree, update};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Extra, ResultKind, ResultState, TaskResult, UnblockPoint};
use gpui::TestAppContext;

use crate::pr_watch::{
    Authority, PollSettings, Provider, Skip, Trigger, Verdict, Watch, WatchedPr, parse_pr_url,
    poll, record, run, watched, with_verdicts,
};

const PR_ONE: &str = "https://github.com/acme/widgets/pull/1";
const PR_TWO: &str = "https://github.com/acme/widgets/pull/2";

fn result(url: &str, state: ResultState) -> TaskResult {
    TaskResult {
        kind: ResultKind::Pr,
        url: Some(url.to_string()),
        state: Some(state),
        urls: Vec::new(),
        extra: Extra::new(),
    }
}

/// A tree of task `a` with a pull request result in `state`, and task `b` waiting on it
/// (`unblock = "merged"`).
fn waiting_tree(url: &str, state: ResultState) -> WorkTree {
    let mut a = pr_ship("a");
    file_mut(&mut a).result = Some(result(url, state));
    tree(vec![a, after(pr_ship("b"), "a", UnblockPoint::Merged)])
}

fn info(number: u64, state: PrState) -> PrInfo {
    PrInfo {
        number,
        url: format!("https://github.com/acme/widgets/pull/{number}"),
        state,
        head_branch: "a".to_string(),
        base_branch: String::new(),
        merge_commit: None,
    }
}

fn settings(poll_seconds: u32) -> PollSettings {
    PollSettings {
        enabled: true,
        poll_seconds,
    }
}

/// Reads the pull requests of `tree` through `forge` and writes each verdict the way the work store
/// does, in memory.
fn watch_once(tree: &mut WorkTree, forge: &FakeForge) -> Vec<Verdict> {
    let verdicts = poll(&watched(tree), forge, &CallOptions::default());
    for verdict in &verdicts {
        let change = record(verdict.clone())(tree, &ctx()).expect("the write is accepted");
        update(tree, &change);
    }
    verdicts
}

fn state_of(tree: &WorkTree, slug: &str) -> Option<ResultState> {
    find(tree, slug)
        .file
        .as_ref()
        .and_then(|file| file.result.as_ref())
        .and_then(|result| result.state)
}

#[test]
fn a_merged_pull_request_becomes_merged_and_frees_the_waiting_task() {
    let mut tree = waiting_tree(PR_ONE, ResultState::Open);
    assert!(blocked(find(&tree, "b"), &tree), "b waits for the merge");
    let forge = FakeForge::new();
    forge.push_pr_view(Ok(info(1, PrState::Merged)));

    let verdicts = watch_once(&mut tree, &forge);

    assert_eq!(
        verdicts,
        vec![Verdict {
            task: id_of(&tree, "a"),
            url: PR_ONE.to_string(),
            state: ResultState::Merged,
            merge_commit: None,
        }]
    );
    assert_eq!(state_of(&tree, "a"), Some(ResultState::Merged));
    assert!(
        !blocked(find(&tree, "b"), &tree),
        "b is ready once a merged"
    );
    assert_eq!(forge.calls().len(), 1);
    assert_eq!(forge.calls()[0].method, "pr_view");
    assert_eq!(forge.calls()[0].args, ["acme/widgets", "1"]);
}

// The verdicts laid over a tree in memory free the waiting task as the written result does; a
// result that changed since the poll is left as it is.
#[test]
fn verdicts_laid_over_a_tree_free_the_waiting_task() {
    let mut tree = waiting_tree(PR_ONE, ResultState::Open);
    let merged = Verdict {
        task: id_of(&tree, "a"),
        url: PR_ONE.to_string(),
        state: ResultState::Merged,
        merge_commit: None,
    };
    let other = Verdict {
        url: PR_TWO.to_string(),
        ..merged.clone()
    };

    assert_eq!(with_verdicts(&mut tree, std::slice::from_ref(&other)), 0);
    assert!(blocked(find(&tree, "b"), &tree));

    assert_eq!(with_verdicts(&mut tree, std::slice::from_ref(&merged)), 1);
    assert_eq!(state_of(&tree, "a"), Some(ResultState::Merged));
    assert!(
        !blocked(find(&tree, "b"), &tree),
        "b is ready once a merged"
    );
    assert_eq!(with_verdicts(&mut tree, &[merged]), 0, "merged already");
}

#[test]
fn an_approved_pull_request_is_watched_too() {
    let mut tree = waiting_tree(PR_ONE, ResultState::Approved);
    let forge = FakeForge::new();
    forge.push_pr_view(Ok(info(1, PrState::Merged)));
    watch_once(&mut tree, &forge);
    assert_eq!(state_of(&tree, "a"), Some(ResultState::Merged));
    assert!(!blocked(find(&tree, "b"), &tree));
}

#[test]
fn a_closed_pull_request_becomes_closed_and_does_not_free_the_waiting_task() {
    let mut tree = waiting_tree(PR_ONE, ResultState::Open);
    let forge = FakeForge::new();
    forge.push_pr_view(Ok(info(1, PrState::Closed)));
    watch_once(&mut tree, &forge);
    assert_eq!(state_of(&tree, "a"), Some(ResultState::Closed));
    assert!(blocked(find(&tree, "b"), &tree), "a closed PR is no merge");
}

#[test]
fn an_open_pull_request_is_left_as_it_is() {
    let mut tree = waiting_tree(PR_ONE, ResultState::Open);
    let before = tree.clone();
    let forge = FakeForge::new();
    forge.push_pr_view(Ok(info(1, PrState::Open)));
    assert!(watch_once(&mut tree, &forge).is_empty());
    assert_eq!(tree, before);
}

#[test]
fn only_open_and_approved_pr_results_are_watched() {
    let mut open = pr_ship("open");
    file_mut(&mut open).result = Some(result(PR_ONE, ResultState::Open));
    let mut approved = pr_ship("approved");
    file_mut(&mut approved).result = Some(result(PR_TWO, ResultState::Approved));
    let mut merged = pr_ship("merged");
    file_mut(&mut merged).result = Some(result(PR_ONE, ResultState::Merged));
    let mut closed = pr_ship("closed");
    file_mut(&mut closed).result = Some(result(PR_ONE, ResultState::Closed));
    let mut stateless = pr_ship("stateless");
    file_mut(&mut stateless).result = Some(TaskResult {
        state: None,
        ..result(PR_ONE, ResultState::Open)
    });
    let mut document = pr_ship("document");
    file_mut(&mut document).result = Some(TaskResult {
        kind: ResultKind::Document,
        ..result(PR_ONE, ResultState::Open)
    });
    let tree = tree(vec![
        open,
        approved,
        merged,
        closed,
        stateless,
        document,
        pr_ship("none"),
    ]);
    let found = watched(&tree);
    assert_eq!(
        found,
        vec![
            WatchedPr {
                task: id_of(&tree, "open"),
                url: PR_ONE.to_string()
            },
            WatchedPr {
                task: id_of(&tree, "approved"),
                url: PR_TWO.to_string()
            },
        ]
    );
}

#[test]
fn a_provider_error_changes_nothing() {
    for error in [
        ForgeError::Offline,
        ForgeError::Denied,
        ForgeError::NotFound,
        ForgeError::Other("boom".to_string()),
        ForgeError::RateLimited { resets_at: None },
    ] {
        let mut tree = waiting_tree(PR_ONE, ResultState::Open);
        let before = tree.clone();
        let forge = FakeForge::new();
        forge.push_pr_view(Err(error));
        assert!(watch_once(&mut tree, &forge).is_empty());
        assert_eq!(tree, before);
    }
}

#[test]
fn an_error_for_one_pull_request_does_not_hide_another() {
    let mut a = pr_ship("a");
    file_mut(&mut a).result = Some(result(PR_ONE, ResultState::Open));
    let mut b = pr_ship("b");
    file_mut(&mut b).result = Some(result(PR_TWO, ResultState::Open));
    let mut tree = tree(vec![a, b]);
    let forge = FakeForge::new();
    forge.push_pr_view(Err(ForgeError::Offline));
    forge.push_pr_view(Ok(info(2, PrState::Merged)));
    watch_once(&mut tree, &forge);
    assert_eq!(state_of(&tree, "a"), Some(ResultState::Open));
    assert_eq!(state_of(&tree, "b"), Some(ResultState::Merged));
}

#[test]
fn a_result_changed_since_the_poll_is_not_overwritten() {
    let tree = waiting_tree(PR_ONE, ResultState::Open);
    let verdict = Verdict {
        task: id_of(&tree, "a"),
        url: PR_ONE.to_string(),
        state: ResultState::Merged,
        merge_commit: None,
    };
    // Another pull request now.
    let other = waiting_tree(PR_TWO, ResultState::Open);
    let moved = Verdict {
        task: id_of(&other, "a"),
        ..verdict.clone()
    };
    assert!(record(moved)(&other, &ctx()).is_err());
    // Already merged by someone's hand.
    let done = waiting_tree(PR_ONE, ResultState::Merged);
    let again = Verdict {
        task: id_of(&done, "a"),
        ..verdict
    };
    assert!(record(again)(&done, &ctx()).is_err());
}

#[test]
fn the_poll_interval_follows_the_clock() {
    let mut watch = Watch::default();
    let on = settings(120);
    let signed_in = || true;
    let tick =
        |watch: &mut Watch, now| watch.admit(on, Authority::Local, Trigger::Tick, now, signed_in);

    assert_eq!(tick(&mut watch, 1_000), Ok(()));
    assert_eq!(tick(&mut watch, 1_001), Err(Skip::NotDue));
    assert_eq!(tick(&mut watch, 1_119), Err(Skip::NotDue));
    assert_eq!(tick(&mut watch, 1_120), Ok(()));
    assert_eq!(tick(&mut watch, 1_121), Err(Skip::NotDue));
    // A clock that went back is not a poll either.
    assert_eq!(tick(&mut watch, 900), Err(Skip::NotDue));
    // The interval is the setting's.
    assert_eq!(
        watch.admit(
            settings(5),
            Authority::Local,
            Trigger::Tick,
            1_126,
            signed_in
        ),
        Ok(())
    );
}

#[test]
fn the_end_of_a_run_polls_at_once_and_counts_as_a_poll() {
    let mut watch = Watch::default();
    let on = settings(120);
    assert_eq!(
        watch.admit(on, Authority::Remote, Trigger::Tick, 500, || true),
        Ok(())
    );
    assert_eq!(
        watch.admit(on, Authority::Remote, Trigger::RunEnded, 501, || true),
        Ok(())
    );
    // The run's poll was the last: the tick right after it waits.
    assert_eq!(
        watch.admit(on, Authority::Remote, Trigger::Tick, 502, || true),
        Err(Skip::NotDue)
    );
}

#[test]
fn local_authority_waits_for_gh_to_be_signed_in() {
    let mut watch = Watch::default();
    let on = settings(10);
    let asked = Cell::new(0);
    let signed_out = || {
        asked.set(asked.get() + 1);
        false
    };
    assert_eq!(
        watch.admit(on, Authority::Local, Trigger::Tick, 100, signed_out),
        Err(Skip::SignedOut)
    );
    assert_eq!(asked.get(), 1);
    // Not due: `gh` is not asked again before the interval ends.
    assert_eq!(
        watch.admit(on, Authority::Local, Trigger::Tick, 101, signed_out),
        Err(Skip::NotDue)
    );
    assert_eq!(asked.get(), 1);
    // Signed in later: it polls.
    assert_eq!(
        watch.admit(on, Authority::Local, Trigger::Tick, 110, || true),
        Ok(())
    );
    // A remote authority never asks `gh`.
    let mut remote = Watch::default();
    assert_eq!(
        remote.admit(on, Authority::Remote, Trigger::Tick, 100, || panic!(
            "asked gh"
        )),
        Ok(())
    );
}

#[test]
fn the_setting_off_means_nothing_runs() {
    let mut watch = Watch::default();
    let off = PollSettings {
        enabled: false,
        poll_seconds: 120,
    };
    for trigger in [Trigger::Tick, Trigger::RunEnded] {
        for authority in [Authority::Local, Authority::Remote] {
            assert_eq!(
                watch.admit(off, authority, trigger, 100, || panic!("asked gh")),
                Err(Skip::Off)
            );
        }
    }
}

#[gpui::test]
fn the_app_poll_does_not_run_while_the_settings_are_not_registered(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(run(Trigger::Tick, Authority::Local, cx).is_none());
        assert!(run(Trigger::RunEnded, Authority::Remote, cx).is_none());
    });
}

#[test]
fn pull_request_addresses_are_read_strictly() {
    let (repo, number) = parse_pr_url("https://github.com/acme/widgets/pull/42").unwrap();
    assert_eq!((repo.as_str(), number), ("acme/widgets", 42));
    for good in [
        "https://github.com/acme/widgets/pull/42/files",
        "https://github.com/acme/widgets/pull/42?w=1",
        "https://github.com/acme/widgets/pull/42#discussion_r1",
        "https://GitHub.com/acme/widgets/pull/42",
        " https://github.com/acme/widgets/pull/42\n",
    ] {
        assert_eq!(
            parse_pr_url(good).map(|(_, number)| number),
            Some(42),
            "{good}"
        );
    }
    for bad in [
        "",
        "http://github.com/acme/widgets/pull/42",
        "https://gitlab.com/acme/widgets/pull/42",
        "https://github.com.evil.com/acme/widgets/pull/42",
        "https://user@github.com/acme/widgets/pull/42",
        "https://github.com/acme/widgets/issues/42",
        "https://github.com/acme/widgets/pull/",
        "https://github.com/acme/widgets/pull/0",
        "https://github.com/acme/widgets/pull/x",
        "https://github.com/acme/widgets/pull/18446744073709551616",
        "https://github.com/acme/pull/42",
        "https://github.com/-acme/widgets/pull/42",
    ] {
        assert!(parse_pr_url(bad).is_none(), "{bad}");
    }
}

const MERGE_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// A tree whose group `g` owns the branch `topic/x` and holds the pull request leaf `a`; a leaf
/// `loose` with a pull request of its own sits outside any group.
fn group_tree() -> WorkTree {
    let mut a = pr_ship("a");
    file_mut(&mut a).result = Some(result(PR_ONE, ResultState::Open));
    let mut loose = pr_ship("loose");
    file_mut(&mut loose).result = Some(result(PR_TWO, ResultState::Open));
    let mut g = bongos_work_model::fixtures::group("g", vec![a]);
    file_mut(&mut g).group_branch = Some(Box::new(bongos_work_model::GroupBranch {
        name: "topic/x".to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }));
    tree(vec![g, loose])
}

fn written(tree: &WorkTree, slug: &str, verdict: Verdict) -> TaskResult {
    let mut tree = tree.clone();
    let change = record(verdict)(&tree, &ctx()).expect("the write is accepted");
    update(&mut tree, &change);
    find(&tree, slug)
        .file
        .as_ref()
        .and_then(|file| file.result.clone())
        .expect("a result")
}

fn verdict(
    tree: &WorkTree,
    slug: &str,
    url: &str,
    state: ResultState,
    commit: Option<&str>,
) -> Verdict {
    Verdict {
        task: id_of(tree, slug),
        url: url.to_string(),
        state,
        merge_commit: commit.map(str::to_string),
    }
}

#[test]
fn a_merged_leaf_of_a_branch_group_records_where_it_landed() {
    let tree = group_tree();
    let result = written(
        &tree,
        "a",
        verdict(&tree, "a", PR_ONE, ResultState::Merged, Some(MERGE_COMMIT)),
    );
    assert_eq!(result.state, Some(ResultState::Merged));
    assert_eq!(
        result.landed(),
        Some(bongos_work_model::Landed {
            into: "topic/x".to_string(),
            commit: MERGE_COMMIT.to_string(),
            at: ctx().at,
        })
    );
}

#[test]
fn a_merge_without_a_commit_writes_no_landed() {
    let tree = group_tree();
    let result = written(
        &tree,
        "a",
        verdict(&tree, "a", PR_ONE, ResultState::Merged, None),
    );
    assert_eq!(result.state, Some(ResultState::Merged));
    assert_eq!(result.landed(), None);
}

#[test]
fn a_leaf_outside_a_group_and_a_closed_pull_request_write_no_landed() {
    let tree = group_tree();
    let loose = written(
        &tree,
        "loose",
        verdict(
            &tree,
            "loose",
            PR_TWO,
            ResultState::Merged,
            Some(MERGE_COMMIT),
        ),
    );
    assert_eq!(loose.state, Some(ResultState::Merged));
    assert_eq!(loose.landed(), None);
    let closed = written(
        &tree,
        "a",
        verdict(&tree, "a", PR_ONE, ResultState::Closed, Some(MERGE_COMMIT)),
    );
    assert_eq!(closed.state, Some(ResultState::Closed));
    assert_eq!(closed.landed(), None);
}

#[test]
fn the_poll_carries_the_merge_commit_of_a_merged_pull_request() {
    let tree = waiting_tree(PR_ONE, ResultState::Open);
    let forge = FakeForge::new();
    forge.push_pr_view(Ok(PrInfo {
        merge_commit: Some(MERGE_COMMIT.to_string()),
        ..info(1, PrState::Merged)
    }));
    let verdicts = poll(&watched(&tree), forge.as_ref(), &CallOptions::default());
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0].merge_commit.as_deref(), Some(MERGE_COMMIT));

    // A closed pull request names no commit, even when the provider carries one.
    let forge = FakeForge::new();
    forge.push_pr_view(Ok(PrInfo {
        merge_commit: Some(MERGE_COMMIT.to_string()),
        ..info(1, PrState::Closed)
    }));
    let verdicts = poll(&watched(&tree), forge.as_ref(), &CallOptions::default());
    assert_eq!(verdicts[0].merge_commit, None);
}

/// A tree whose branch group `g` (holding the landed leaf `a`) has its finish's pull request
/// `PR_ONE` open as its result, and task `b` waits for `g` to merge.
fn finished_group_tree() -> WorkTree {
    let mut a = pr_ship("a");
    file_mut(&mut a).status = bongos_work_model::Status::Done;
    let mut g = bongos_work_model::fixtures::group("g", vec![a]);
    file_mut(&mut g).group_branch = Some(Box::new(bongos_work_model::GroupBranch {
        name: "topic/x".to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }));
    file_mut(&mut g).result = Some(result(PR_ONE, ResultState::Open));
    tree(vec![g, after(pr_ship("b"), "g", UnblockPoint::Merged)])
}

#[test]
fn the_merge_of_a_groups_pull_request_makes_the_group_done_and_its_edge_reached() {
    use bongos_work_model::derive::{State, state};
    let mut tree = finished_group_tree();
    assert!(
        watched(&tree).iter().any(|pr| pr.url == PR_ONE),
        "the group's pull request is watched"
    );
    assert_eq!(state(find(&tree, "g"), &tree), State::InProgress);
    assert!(blocked(find(&tree, "b"), &tree), "b waits for the group");
    let forge = FakeForge::new();
    forge.push_pr_view(Ok(info(1, PrState::Merged)));

    watch_once(&mut tree, &forge);

    assert_eq!(state_of(&tree, "g"), Some(ResultState::Merged));
    let written = find(&tree, "g")
        .file
        .as_ref()
        .unwrap()
        .result
        .clone()
        .unwrap();
    assert_eq!(written.landed(), None, "a group lands nowhere");
    assert_eq!(state(find(&tree, "g"), &tree), State::Done);
    assert!(
        !blocked(find(&tree, "b"), &tree),
        "b is ready once the group merged"
    );
}

#[test]
fn the_gh_provider_reads_the_actions_token_through_its_lookup() {
    let token = |pairs: &'static [(&'static str, &'static str)]| {
        let lookup = move |name: &str| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string())
        };
        Provider::gh_with(&lookup)
            .call
            .token
            .map(|token| token.expose().to_string())
    };
    assert_eq!(
        token(&[
            ("ACTIONS_API_TOKEN", "v-actions"),
            ("GITHUB_TOKEN", "v-job")
        ]),
        Some("v-actions".to_string())
    );
    // An empty actions token falls through to the job's own.
    assert_eq!(
        token(&[("ACTIONS_API_TOKEN", ""), ("GITHUB_TOKEN", "v-job")]),
        Some("v-job".to_string())
    );
    // Without either, `gh`'s own sign-in; no other variable is read.
    assert_eq!(token(&[("GH_TOKEN", "v-gh")]), None);
    assert_eq!(Provider::gh_with(&|_| None).call, CallOptions::default());
}
