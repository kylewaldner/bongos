//! The scrub of a queue item's text: a fake scrub in the parts of one `Queues` (or the one store)
//! scrubs, parts with none do not, and nothing is shared between tests. The wiring tests use their
//! own `TestAppContext`. Nothing sleeps.

use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_hosted::scrub::Scrub;
use bongos_lanes::hosted_write_filter::{install, item_scrub_slot};
use bongos_pools_model::scope::ScopeSource;
use bongos_pools_model::{Item, ItemScrub};
use bongos_project_repo_model::authority::RetryPolicy;
use gpui::TestAppContext;

use crate::host_commands::{SourceParts, source_over};
use crate::queue_links::Links;
use crate::queues::{QueueBook, Queues, QueuesParts, RemoteQueues};
use crate::queues_tests::{FIXES, book, clock, fields, items};
use crate::remote_queues::{RemoteQueueStore, follow_item_scrub, queue_key};
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

const SECRET: &str = "hunter2-key";
const REPO: &str = "acme/widgets";

/// Replaces the secret with `<secret>` and nothing else (repository names stay).
struct Fake;

impl ItemScrub for Fake {
    fn text(&self, s: &str) -> String {
        s.replace(SECRET, "<secret>")
    }
}

fn fake() -> Option<Arc<dyn ItemScrub>> {
    Some(Arc::new(Fake))
}

fn parts(
    writer: &Arc<bongos_project_repo::StateWriter>,
    book: &QueueBook,
    item_scrub: Option<Arc<dyn ItemScrub>>,
) -> QueuesParts {
    QueuesParts {
        project: "p".to_string(),
        writer: writer.clone(),
        book: book.clone(),
        secret_patterns: Vec::new(),
        item_scrub,
        now: clock(),
    }
}

/// Links that name the secret in an area, a path and the scope note, and a repository.
fn leaky_links() -> Links {
    Links {
        areas: vec![format!("area-{SECRET}"), "ui".to_string()],
        paths: vec![format!("src/{SECRET}.rs"), format!("{REPO}/lib.rs")],
        scope: Some(ScopeSource::Unknown {
            why: format!("saw {SECRET}"),
        }),
        ..Links::default()
    }
}

fn leaky_fields() -> BTreeMap<String, String> {
    fields(&[("test", &format!("{REPO} failed with {SECRET}"))])
}

fn assert_scrubbed(item: &Item) {
    assert_eq!(item.fields["test"], format!("{REPO} failed with <secret>"));
    assert_eq!(item.areas, vec!["area-<secret>", "ui"]);
    assert_eq!(
        item.paths,
        vec!["src/<secret>.rs", &format!("{REPO}/lib.rs")]
    );
    assert_eq!(
        item.scope,
        Some(ScopeSource::Unknown {
            why: "saw <secret>".to_string()
        })
    );
    let stored = toml::to_string(item).unwrap();
    assert!(!stored.contains(SECRET), "{stored}");
}

#[gpui::test]
fn a_push_with_a_scrub_stores_no_secret_and_keeps_repository_names(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let queues = Queues::new(parts(&bench.writer, &book("p", FIXES), fake()));
    let item = queues
        .push("fixes", leaky_fields(), None, leaky_links(), "kim")
        .unwrap();
    assert_scrubbed(&item);
    assert_scrubbed(&items(&bench.writer)[0]);
}

#[gpui::test]
fn a_push_with_no_scrub_is_unchanged(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let queues = Queues::new(parts(&bench.writer, &book("p", FIXES), None));
    let item = queues
        .push("fixes", leaky_fields(), None, leaky_links(), "kim")
        .unwrap();
    assert_eq!(item.fields["test"], format!("{REPO} failed with {SECRET}"));
    assert_eq!(item.areas, vec![format!("area-{SECRET}"), "ui".to_string()]);
    assert_eq!(
        item.scope,
        Some(ScopeSource::Unknown {
            why: format!("saw {SECRET}")
        })
    );
}

const DEDUPE_FIXES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" }, signature = { type = \"text\" } }\ndedupe = \"signature\"\n";

fn signed(signature: &str) -> BTreeMap<String, String> {
    fields(&[("test", "a::b"), ("signature", signature)])
}

#[gpui::test]
fn two_pushes_of_one_secret_bearing_input_fold_into_one_item(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let queues = Queues::new(parts(&bench.writer, &book("p", DEDUPE_FIXES), fake()));
    let first = queues
        .push_folding("fixes", signed(SECRET), None, Links::default(), "kim")
        .unwrap();
    let second = queues
        .push_folding("fixes", signed(SECRET), None, Links::default(), "kim")
        .unwrap();
    assert!(!first.folded);
    assert!(second.folded);
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].fields["signature"], "<secret>");
    assert_eq!(stored[0].healing.as_ref().unwrap().count, 2);
}

#[gpui::test]
fn without_a_scrub_the_same_pushes_fold_on_the_raw_value(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let queues = Queues::new(parts(&bench.writer, &book("p", DEDUPE_FIXES), None));
    queues
        .push_folding("fixes", signed(SECRET), None, Links::default(), "kim")
        .unwrap();
    queues
        .push_folding("fixes", signed("<secret>"), None, Links::default(), "kim")
        .unwrap();
    assert_eq!(items(&bench.writer).len(), 2);
}

fn remote_store(remote: &Arc<FakeRemote>) -> Arc<RemoteQueueStore> {
    let clock = Clock::new();
    Arc::new(RemoteQueueStore::new(
        engine("desk"),
        remote.clone(),
        Arc::new(move || clock.seconds()),
        RetryPolicy::default(),
        Arc::new(InstantWaiter),
        600,
    ))
}

fn remote_items(remote: &FakeRemote) -> Vec<Item> {
    let body = remote.body(&queue_key("fixes").unwrap()).unwrap();
    let record: crate::remote_queues::QueueRecord = toml::from_str(&body).unwrap();
    record.items.into_iter().map(|remote| remote.item).collect()
}

#[gpui::test]
async fn a_push_on_the_remote_scrubs_and_folds_on_the_scrubbed_value(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let remote = Arc::new(FakeRemote::default());
    let queues = Queues::new(parts(&bench.writer, &book("p", FIXES), fake()))
        .with_remote(Some(remote_store(&remote)));
    let item = queues
        .push_shared("fixes", leaky_fields(), None, leaky_links(), "kim")
        .await
        .unwrap();
    assert_scrubbed(&item);
    assert_scrubbed(&remote_items(&remote)[0]);

    let dedupe = Queues::new(parts(&bench.writer, &book("p", DEDUPE_FIXES), fake()))
        .with_remote(Some(remote_store(&Arc::new(FakeRemote::default()))));
    let first = dedupe
        .push_shared_folding("fixes", signed(SECRET), None, Links::default(), "kim")
        .await
        .unwrap();
    let second = dedupe
        .push_shared_folding("fixes", signed(SECRET), None, Links::default(), "kim")
        .await
        .unwrap();
    assert!(!first.folded && second.folded);
}

#[gpui::test]
async fn a_remote_push_with_no_scrub_is_unchanged(_cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let remote = Arc::new(FakeRemote::default());
    let queues = Queues::new(parts(&bench.writer, &book("p", FIXES), None))
        .with_remote(Some(remote_store(&remote)));
    queues
        .push_shared("fixes", leaky_fields(), None, leaky_links(), "kim")
        .await
        .unwrap();
    assert_eq!(
        remote_items(&remote)[0].fields["test"],
        format!("{REPO} failed with {SECRET}")
    );
}

#[gpui::test]
async fn a_store_with_a_scrub_scrubs_enqueue_with(_cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let store = remote_store(&remote);
    store
        .enqueue_with("fixes", "id-1", leaky_fields(), None, "trigger t")
        .await
        .unwrap();
    store.set_item_scrub(fake());
    store
        .enqueue_with("fixes", "id-2", leaky_fields(), None, "trigger t")
        .await
        .unwrap();
    let stored = remote_items(&remote);
    assert_eq!(
        stored[0].fields["test"],
        format!("{REPO} failed with {SECRET}")
    );
    assert_eq!(
        stored[1].fields["test"],
        format!("{REPO} failed with <secret>")
    );
}

#[gpui::test]
async fn install_reaches_a_remote_store_built_before_it(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let store = remote_store(&remote);
    cx.update(|cx| follow_item_scrub(&store, cx));
    cx.update(|cx| install(Scrub::for_project([SECRET], None, &[], None), cx));
    store
        .enqueue_with("fixes", "id-1", leaky_fields(), None, "trigger t")
        .await
        .unwrap();
    assert_eq!(
        remote_items(&remote)[0].fields["test"],
        format!("{REPO} failed with <secret>")
    );
}

#[gpui::test]
fn a_dropped_store_is_not_told_again(cx: &mut TestAppContext) {
    let remote = Arc::new(FakeRemote::default());
    let store = remote_store(&remote);
    cx.update(|cx| follow_item_scrub(&store, cx));
    drop(store);
    // The observer drops itself on this install and the next one runs none.
    cx.update(|cx| install(Scrub::for_project([SECRET], None, &[], None), cx));
    cx.update(|cx| install(Scrub::for_project([SECRET], None, &[], None), cx));
}

#[gpui::test]
async fn a_queues_source_made_before_install_scrubs_its_next_push(cx: &mut TestAppContext) {
    let bench = crate::queue_links_tests::bench();
    let slot = cx.update(|cx| item_scrub_slot(cx));
    let source = source_over(SourceParts {
        project: "p".to_string(),
        writer: bench.writer,
        book: book("p", FIXES),
        secret_patterns: Vec::new(),
        remotes: Some(RemoteQueues::default()),
        links_on: false,
        fix_scope_on: false,
        graph: None,
        checks: None,
        scrub_slot: slot,
    });
    let before = source()
        .unwrap()
        .push("fixes", leaky_fields(), None, Links::default(), "kim")
        .unwrap();
    assert!(before.fields["test"].contains(SECRET));

    cx.update(|cx| install(Scrub::for_project([SECRET], None, &[], None), cx));
    let after = source()
        .unwrap()
        .push("fixes", leaky_fields(), None, Links::default(), "kim")
        .unwrap();
    assert_eq!(after.fields["test"], format!("{REPO} failed with <secret>"));
}

#[gpui::test]
fn a_trigger_push_scrubs_its_fields(cx: &mut TestAppContext) {
    use crate::queues::read_all_items;
    use crate::trigger_actions_tests::with_fixes;
    use crate::triggers_tests::{Bench, entry, file, manual};
    let text = file(&[entry(
        "requeue",
        "{ task_done = \"t1\" }",
        &format!(
            "{{ push = {{ queue = \"fixes\", fields = {{ test = \"literal:{REPO} {SECRET}\" }} }} }}"
        ),
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    *bench.host.item_scrub.borrow_mut() = fake();
    with_fixes(&bench);
    cx.update(|cx| bench.triggers.fire("requeue", manual(), cx));
    cx.run_until_parked();
    let stored = bench
        .writer
        .read(|read| read_all_items(&read.kv(bongos_pools_model::QUEUES_NAMESPACE)))
        .unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].fields["test"], format!("{REPO} <secret>"));
}

#[gpui::test]
fn a_trigger_push_with_no_scrub_is_unchanged(cx: &mut TestAppContext) {
    use crate::queues::read_all_items;
    use crate::trigger_actions_tests::with_fixes;
    use crate::triggers_tests::{Bench, entry, file, manual};
    let text = file(&[entry(
        "requeue",
        "{ task_done = \"t1\" }",
        &format!(
            "{{ push = {{ queue = \"fixes\", fields = {{ test = \"literal:{SECRET}\" }} }} }}"
        ),
        "",
    )]);
    let bench = Bench::new("p", &text, cx);
    with_fixes(&bench);
    cx.update(|cx| bench.triggers.fire("requeue", manual(), cx));
    cx.run_until_parked();
    let stored = bench
        .writer
        .read(|read| read_all_items(&read.kv(bongos_pools_model::QUEUES_NAMESPACE)))
        .unwrap();
    assert_eq!(stored[0].fields["test"], SECRET);
}
