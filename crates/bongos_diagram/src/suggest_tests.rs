use super::*;
use bongos_suggest_model::types::CandidateOrigin;
use gpui::TestAppContext;

struct FakeTitles;

impl TitleSource for FakeTitles {
    fn complete(
        &self,
        _project: WeakEntity<Project>,
        prefix: String,
        _cx: &mut App,
    ) -> Task<Vec<TitleCandidate>> {
        Task::ready(vec![TitleCandidate {
            title: format!("{prefix}Cache"),
            detail: None,
        }])
    }
}

#[gpui::test]
async fn title_source_global_is_read_back(cx: &mut TestAppContext) {
    let task = cx.update(|cx| {
        cx.set_global(GlobalTitleSource(Arc::new(FakeTitles)));
        let source = cx.global::<GlobalTitleSource>().0.clone();
        source.complete(WeakEntity::new_invalid(), "Read".to_string(), cx)
    });
    let titles = task.await;
    assert_eq!(titles.len(), 1);
    assert_eq!(titles[0].title, "ReadCache");
}

#[gpui::test]
fn suggest_status_defaults_then_updates(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert_eq!(suggest_status(cx), SuggestStatus::default());
        update_suggest_status(cx, |status| {
            status.fetching = true;
            status.calls = 2;
            status.origin = Some(CandidateOrigin::References);
        });
        let status = suggest_status(cx);
        assert!(status.fetching);
        assert_eq!(status.calls, 2);
        assert_eq!(status.origin, Some(CandidateOrigin::References));
    });
}
