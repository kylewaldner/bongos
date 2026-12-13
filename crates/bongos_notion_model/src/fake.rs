//! An in-memory Notion for tests: pages and block trees, children paged by 100 with cursors, and
//! failures injected on demand. The call log records operations and ids, never a credential.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::json;

use crate::api::{ApiError, ChildrenPage, NewBlock, NotionApi};
use crate::id::{BlockId, PageId};
use crate::types::{Block, Page, ParentRef};

/// Children per page, as Notion's.
pub const PAGE_SIZE: usize = 100;

/// One logged call: the operation name and the ids it named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub op: &'static str,
    pub ids: Vec<String>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    pages: HashMap<String, Page>,
    blocks: HashMap<String, Block>,
    children: HashMap<String, Vec<String>>,
    parent: HashMap<String, String>,
    unshared: HashSet<String>,
    failures: VecDeque<ApiError>,
    calls: Vec<Call>,
}

impl State {
    fn fresh_id(&mut self) -> String {
        self.next_id += 1;
        format!("f{:031x}", self.next_id)
    }

    /// Logs the call, then fails it when a failure is queued.
    fn begin(&mut self, op: &'static str, ids: &[&str]) -> Result<(), ApiError> {
        self.calls.push(Call {
            op,
            ids: ids.iter().map(|id| id.to_string()).collect(),
        });
        match self.failures.pop_front() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// The target exists and its page is shared.
    fn check(&self, id: &str) -> Result<(), ApiError> {
        let mut current = id;
        if !self.pages.contains_key(current) && !self.blocks.contains_key(current) {
            return Err(ApiError::NotFound);
        }
        loop {
            if self.unshared.contains(current) {
                return Err(ApiError::NotShared);
            }
            match self.parent.get(current) {
                Some(parent) => current = parent,
                None => return Ok(()),
            }
        }
    }

    fn insert_blocks(
        &mut self,
        parent: &str,
        after: Option<&str>,
        new: Vec<NewBlock>,
    ) -> Result<Vec<Block>, ApiError> {
        let mut index = self.children.get(parent).map_or(0, Vec::len);
        if let Some(after) = after {
            let position = self
                .children
                .get(parent)
                .and_then(|siblings| siblings.iter().position(|id| id == after))
                .ok_or_else(|| {
                    ApiError::Validation("`after` is not a child of the parent".into())
                })?;
            index = position + 1;
        }
        let mut created = Vec::new();
        let mut ids = Vec::new();
        for block in new {
            let (block_record, id) = self.insert_one(parent, block)?;
            created.push(block_record);
            ids.push(id);
        }
        let siblings = self.children.entry(parent.to_string()).or_default();
        siblings.splice(index..index, ids);
        self.mark_has_children(parent);
        Ok(created)
    }

    /// Creates the block and its descendants, but does not link it into its parent's list.
    fn insert_one(&mut self, parent: &str, new: NewBlock) -> Result<(Block, String), ApiError> {
        let id = self.fresh_id();
        let mut raw = new.to_json();
        raw["id"] = json!(id);
        raw["has_children"] = json!(!new.children.is_empty());
        raw["last_edited_time"] = json!("");
        let block = Block::from_json(&raw).map_err(|e| ApiError::Validation(e.to_string()))?;
        self.blocks.insert(id.clone(), block.clone());
        self.parent.insert(id.clone(), parent.to_string());
        let mut child_ids = Vec::new();
        for child in new.children {
            let (_, child_id) = self.insert_one(&id, child)?;
            child_ids.push(child_id);
        }
        if !child_ids.is_empty() {
            self.children.insert(id.clone(), child_ids);
        }
        Ok((block, id))
    }

    fn mark_has_children(&mut self, id: &str) {
        if let Some(block) = self.blocks.get_mut(id) {
            block.has_children = true;
            block.raw["has_children"] = json!(true);
        }
    }

    fn remove_subtree(&mut self, id: &str) {
        for child in self.children.remove(id).unwrap_or_default() {
            self.remove_subtree(&child);
        }
        self.blocks.remove(id);
        self.parent.remove(id);
    }

    fn add_page(&mut self, parent: Option<&PageId>, title: &str) -> Page {
        let id: PageId = self.fresh_id().parse().expect("fake ids are 32 hex digits");
        let page = Page {
            url: id.url(),
            id: id.clone(),
            title: title.to_string(),
            last_edited_time: String::new(),
            parent: Some(match parent {
                Some(parent) => ParentRef::Page(parent.clone()),
                None => ParentRef::Workspace,
            }),
        };
        self.pages.insert(id.to_string(), page.clone());
        if let Some(parent) = parent {
            self.parent.insert(id.to_string(), parent.to_string());
        }
        page
    }
}

/// A fake Notion. Clones share one state, so a test keeps a handle while the code under test owns
/// another.
#[derive(Clone)]
pub struct FakeNotion {
    state: Arc<Mutex<State>>,
    workspace: String,
}

impl Default for FakeNotion {
    fn default() -> Self {
        FakeNotion::new()
    }
}

fn ready<T: Send + 'static>(
    result: Result<T, ApiError>,
) -> BoxFuture<'static, Result<T, ApiError>> {
    futures::future::ready(result).boxed()
}

impl FakeNotion {
    pub fn new() -> FakeNotion {
        FakeNotion {
            state: Arc::default(),
            workspace: "Fake Workspace".to_string(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Seeds a top-level page. Not logged.
    pub fn add_page(&self, title: &str) -> PageId {
        self.lock().add_page(None, title).id
    }

    /// Seeds blocks at the end of a page or block. Not logged, never failed.
    pub fn add_blocks(&self, parent: &BlockId, blocks: Vec<NewBlock>) -> Vec<Block> {
        self.lock()
            .insert_blocks(parent.as_str(), None, blocks)
            .expect("seeding blocks")
    }

    /// Marks a page unshared: calls on it and everything under it answer `NotShared`.
    pub fn unshare(&self, page: &PageId) {
        self.lock().unshared.insert(page.to_string());
    }

    pub fn share(&self, page: &PageId) {
        self.lock().unshared.remove(page.as_str());
    }

    /// Fails the next call with `error`.
    pub fn fail_next(&self, error: ApiError) {
        self.fail_next_n(1, error);
    }

    /// Fails the next `count` calls with `error`.
    pub fn fail_next_n(&self, count: usize, error: ApiError) {
        let mut state = self.lock();
        for _ in 0..count {
            state.failures.push_back(error.clone());
        }
    }

    /// Every call so far, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.lock().calls.clone()
    }

    /// The ids of a block's children, in order, as the fake holds them.
    pub fn child_ids(&self, parent: &BlockId) -> Vec<BlockId> {
        self.lock()
            .children
            .get(parent.as_str())
            .into_iter()
            .flatten()
            .map(|id| id.parse().expect("fake ids are 32 hex digits"))
            .collect()
    }
}

impl NotionApi for FakeNotion {
    fn me(&self) -> BoxFuture<'static, Result<String, ApiError>> {
        let mut state = self.lock();
        ready(state.begin("me", &[]).map(|()| self.workspace.clone()))
    }

    fn page(&self, id: &PageId) -> BoxFuture<'static, Result<Page, ApiError>> {
        let mut state = self.lock();
        let result = state.begin("page", &[id.as_str()]).and_then(|()| {
            state.check(id.as_str())?;
            state
                .pages
                .get(id.as_str())
                .cloned()
                .ok_or(ApiError::NotFound)
        });
        ready(result)
    }

    fn children(
        &self,
        id: &BlockId,
        cursor: Option<String>,
    ) -> BoxFuture<'static, Result<ChildrenPage, ApiError>> {
        let mut state = self.lock();
        let result = state.begin("children", &[id.as_str()]).and_then(|()| {
            state.check(id.as_str())?;
            let start = match cursor {
                None => 0,
                Some(cursor) => cursor
                    .parse::<usize>()
                    .map_err(|_| ApiError::Validation("bad cursor".into()))?,
            };
            let all = state
                .children
                .get(id.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let end = (start + PAGE_SIZE).min(all.len());
            let blocks = all
                .get(start..end)
                .unwrap_or(&[])
                .iter()
                .filter_map(|child| state.blocks.get(child).cloned())
                .collect();
            Ok(ChildrenPage {
                blocks,
                next_cursor: (end < all.len()).then(|| end.to_string()),
            })
        });
        ready(result)
    }

    fn append(
        &self,
        parent: &BlockId,
        after: Option<&BlockId>,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<Block>, ApiError>> {
        let mut state = self.lock();
        let mut ids = vec![parent.as_str()];
        ids.extend(after.map(BlockId::as_str));
        let result = state.begin("append", &ids).and_then(|()| {
            state.check(parent.as_str())?;
            state.insert_blocks(parent.as_str(), after.map(BlockId::as_str), blocks)
        });
        ready(result)
    }

    fn update(&self, id: &BlockId, block: NewBlock) -> BoxFuture<'static, Result<Block, ApiError>> {
        let mut state = self.lock();
        let result = state.begin("update", &[id.as_str()]).and_then(|()| {
            state.check(id.as_str())?;
            let existing = state.blocks.get(id.as_str()).ok_or(ApiError::NotFound)?;
            if existing.kind != block.kind {
                return Err(ApiError::Validation("a block's type cannot change".into()));
            }
            let mut raw = block.to_json();
            raw["id"] = json!(id.as_str());
            raw["has_children"] = json!(existing.has_children);
            raw["last_edited_time"] = json!("");
            let mut updated =
                Block::from_json(&raw).map_err(|e| ApiError::Validation(e.to_string()))?;
            updated.has_children = existing.has_children;
            state.blocks.insert(id.to_string(), updated.clone());
            Ok(updated)
        });
        ready(result)
    }

    fn delete(&self, id: &BlockId) -> BoxFuture<'static, Result<(), ApiError>> {
        let mut state = self.lock();
        let result = state.begin("delete", &[id.as_str()]).and_then(|()| {
            state.check(id.as_str())?;
            let parent = state.parent.get(id.as_str()).cloned();
            if !state.blocks.contains_key(id.as_str()) {
                return Err(ApiError::NotFound);
            }
            if let Some(siblings) = parent.and_then(|parent| state.children.get_mut(&parent)) {
                siblings.retain(|sibling| sibling != id.as_str());
            }
            state.remove_subtree(id.as_str());
            Ok(())
        });
        ready(result)
    }

    fn set_title(&self, id: &PageId, title: &str) -> BoxFuture<'static, Result<(), ApiError>> {
        let mut state = self.lock();
        let result = state.begin("set_title", &[id.as_str()]).and_then(|()| {
            state.check(id.as_str())?;
            let page = state.pages.get_mut(id.as_str()).ok_or(ApiError::NotFound)?;
            page.title = title.to_string();
            Ok(())
        });
        ready(result)
    }

    fn create_page(
        &self,
        parent: &PageId,
        title: &str,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Page, ApiError>> {
        let mut state = self.lock();
        let result = state
            .begin("create_page", &[parent.as_str()])
            .and_then(|()| {
                state.check(parent.as_str())?;
                let page = state.add_page(Some(parent), title);
                state.insert_blocks(page.id.as_str(), None, blocks)?;
                Ok(page)
            });
        ready(result)
    }

    fn search_pages(&self, query: &str) -> BoxFuture<'static, Result<Vec<Page>, ApiError>> {
        let mut state = self.lock();
        let result = state.begin("search_pages", &[]).map(|()| {
            let needle = query.to_lowercase();
            let mut found: Vec<Page> = state
                .pages
                .values()
                .filter(|page| page.title.to_lowercase().contains(&needle))
                .filter(|page| state.check(page.id.as_str()).is_ok())
                .cloned()
                .collect();
            found.sort_by(|a, b| a.id.cmp(&b.id));
            found
        });
        ready(result)
    }
}

#[cfg(test)]
#[path = "fake_tests.rs"]
mod tests;
