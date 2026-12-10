//! The stop list (`unattended.stop_list`): what an unattended run never decides alone. A step
//! that meets an item ends blocked, not failed, and waits for a person.
//!
//! Three items are baked in and always on (`secret`, `fix-rounds`, `deletions`); two ship as
//! defaults a project may drop (`merge-unresolved`, `permission-no-route`); a project adds its
//! own by id and text.

use bongos_workflow_model::StopItem;

/// A secret or a purchase.
pub const SECRET: &str = "secret";
/// A third fix round.
pub const FIX_ROUNDS: &str = "fix-rounds";
/// Deleting more than the task plans.
pub const DELETIONS: &str = "deletions";
/// A merge conflict a clean rebase or merge does not resolve.
pub const MERGE_UNRESOLVED: &str = "merge-unresolved";
/// A permission denial with no non-destructive route.
pub const PERMISSION_NO_ROUTE: &str = "permission-no-route";
/// More questions from one node than `unattended.max_questions_per_node`.
pub const TOO_MANY_QUESTIONS: &str = "questions";
/// A question with neither a recommended option nor any option.
pub const QUESTION_WITH_NO_DEFAULT: &str = "question-with-no-default";

/// One item of the stop list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopListItem {
    pub id: String,
    pub text: String,
    /// Baked in: always on, never dropped.
    pub baked: bool,
}

/// The stop list of a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopList {
    items: Vec<StopListItem>,
}

impl Default for StopList {
    fn default() -> Self {
        Self::shipped()
    }
}

impl StopList {
    /// The baked-in items and the shipped defaults.
    pub fn shipped() -> Self {
        let item = |id: &str, text: &str, baked: bool| StopListItem {
            id: id.to_string(),
            text: text.to_string(),
            baked,
        };
        Self {
            items: vec![
                item(SECRET, "a secret or a purchase", true),
                item(FIX_ROUNDS, "a third fix round", true),
                item(DELETIONS, "deleting more than the task plans", true),
                item(
                    MERGE_UNRESOLVED,
                    "a merge conflict a clean rebase or merge does not resolve",
                    false,
                ),
                item(
                    PERMISSION_NO_ROUTE,
                    "a permission denial with no non-destructive route",
                    false,
                ),
            ],
        }
    }

    /// The list with a project's own items added after the shipped ones (an item whose id is on
    /// the list already replaces that item's text, unless it is baked in), and the editable items
    /// named in `dropped` removed. A baked-in item is never dropped.
    pub fn for_project(
        items: impl IntoIterator<Item = (String, String)>,
        dropped: &[String],
    ) -> Self {
        let mut list = Self::shipped();
        list.items
            .retain(|item| item.baked || !dropped.contains(&item.id));
        for (id, text) in items {
            match list.items.iter_mut().find(|item| item.id == id) {
                Some(item) if item.baked => {}
                Some(item) => item.text = text,
                None => list.items.push(StopListItem {
                    id,
                    text,
                    baked: false,
                }),
            }
        }
        list
    }

    pub fn items(&self) -> &[StopListItem] {
        &self.items
    }

    pub fn get(&self, id: &str) -> Option<&StopListItem> {
        self.items.iter().find(|item| item.id == id)
    }

    /// Whether `id` is on the list.
    pub fn contains(&self, id: &str) -> bool {
        self.get(id).is_some()
    }

    /// The stop of item `id` with `detail`, worded with the item's text when it is on the list.
    pub fn stop(&self, id: &str, detail: impl Into<String>) -> StopItem {
        StopItem {
            id: id.to_string(),
            text: self
                .get(id)
                .map(|item| item.text.clone())
                .unwrap_or_default(),
            detail: detail.into(),
        }
    }
}
