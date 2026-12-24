//! The production [`DocumentsSource`]s: a project repository's `main` branch read with git, from
//! its checkout here ([`RepoDocumentsSource`]) or, on a hosted job, fetched from the project
//! repository with the project token ([`HostedDocumentsSource`]).

use std::sync::Arc;

use bongos_hosted::documents_view::ProjectDocuments;
use bongos_project_repo::{MAIN_BRANCH, ProjectRepo};
use bongos_project_repo_model::documents::TaskFolder;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, DOCUMENTS_DIR, PROJECT_FILE};
use bongos_project_repo_model::records::{LogName, RECORD_DIR};
use gpui::{App, AppContext as _, Task};

use crate::project_writes::{DocumentsSource, FolderFile, RecordsSource};

/// The folder of one log's segments, with its trailing `/`.
fn log_prefix(name: &LogName) -> String {
    format!("{RECORD_DIR}/{name}/")
}

/// The project file's path from the repository root.
fn project_path() -> String {
    format!("{DEFINITIONS_DIR}/{PROJECT_FILE}")
}

/// The texts of the `.jsonl` segments directly in a log's folder, oldest first (segment names are
/// UTC days, so the path order is the time order).
fn segment_texts(mut files: Vec<(String, Vec<u8>)>) -> Vec<String> {
    files.retain(|(rel, _)| rel.ends_with(".jsonl") && !rel.contains('/'));
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
        .into_iter()
        .map(|(_, content)| String::from_utf8_lossy(&content).into_owned())
        .collect()
}

/// A failed read of a log, naming it.
fn log_error(name: &LogName, error: impl std::fmt::Display) -> String {
    format!("record log \"{name}\": {error}")
}

/// Reads documents folders of one project repository at its main commit.
pub struct RepoDocumentsSource {
    repo: ProjectRepo,
}

impl RepoDocumentsSource {
    pub fn new(repo: ProjectRepo) -> Self {
        Self { repo }
    }
}

impl DocumentsSource for RepoDocumentsSource {
    fn main_commit(&self) -> Result<String, String> {
        futures::executor::block_on(
            self.repo
                .git()
                .rev_parse(&self.repo.location().repository, MAIN_BRANCH),
        )
        .map_err(|error| error.to_string())
    }

    fn read_folder(&self, commit: &str, folder: &TaskFolder) -> Result<Vec<FolderFile>, String> {
        let git = self.repo.git();
        let directory = &self.repo.location().repository;
        let prefix = format!("{DEFINITIONS_DIR}/{folder}/{DOCUMENTS_DIR}/");
        let entries = futures::executor::block_on(git.ls_tree_r(directory, commit))
            .map_err(|error| error.to_string())?;
        let wanted: Vec<_> = entries
            .into_iter()
            .filter(|entry| entry.kind == "blob" && entry.path.starts_with(&prefix))
            .collect();
        let objects: Vec<String> = wanted.iter().map(|entry| entry.object.clone()).collect();
        let contents = futures::executor::block_on(git.cat_file_batch(directory, &objects))
            .map_err(|error| error.to_string())?;
        wanted
            .into_iter()
            .zip(contents)
            .map(|(entry, content)| {
                let content = content.ok_or_else(|| format!("{} is missing", entry.path))?;
                Ok(FolderFile {
                    rel: entry.path[prefix.len()..].to_string(),
                    content,
                })
            })
            .collect()
    }
}

impl RecordsSource for RepoDocumentsSource {
    fn main_commit(&self, cx: &mut App) -> Task<Result<String, String>> {
        let repo = self.repo.clone();
        cx.background_spawn(async move {
            repo.git()
                .rev_parse(&repo.location().repository, MAIN_BRANCH)
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn read_log(
        &self,
        commit: &str,
        name: &LogName,
        cx: &mut App,
    ) -> Task<Result<Vec<String>, String>> {
        let repo = self.repo.clone();
        let commit = commit.to_string();
        let name = name.clone();
        cx.background_spawn(async move {
            let git = repo.git();
            let directory = &repo.location().repository;
            let prefix = log_prefix(&name);
            let entries = git
                .ls_tree_r(directory, &commit)
                .await
                .map_err(|error| log_error(&name, error))?;
            let wanted: Vec<_> = entries
                .into_iter()
                .filter(|entry| {
                    entry.kind == "blob"
                        && entry.mode != "120000"
                        && entry.path.starts_with(&prefix)
                })
                .collect();
            let objects: Vec<String> = wanted.iter().map(|entry| entry.object.clone()).collect();
            let contents = git
                .cat_file_batch(directory, &objects)
                .await
                .map_err(|error| log_error(&name, error))?;
            let mut files = Vec::new();
            for (entry, content) in wanted.into_iter().zip(contents) {
                let content = content
                    .ok_or_else(|| log_error(&name, format!("{} is missing", entry.path)))?;
                files.push((entry.path[prefix.len()..].to_string(), content));
            }
            Ok(segment_texts(files))
        })
    }

    fn project_file(&self, commit: &str, cx: &mut App) -> Task<Result<Option<String>, String>> {
        let repo = self.repo.clone();
        let commit = commit.to_string();
        cx.background_spawn(async move {
            let git = repo.git();
            let directory = &repo.location().repository;
            let path = project_path();
            let entries = git
                .ls_tree_r(directory, &commit)
                .await
                .map_err(|error| error.to_string())?;
            let Some(entry) = entries
                .into_iter()
                .find(|entry| entry.kind == "blob" && entry.mode != "120000" && entry.path == path)
            else {
                return Ok(None);
            };
            let mut contents = git
                .cat_file_batch(directory, &[entry.object])
                .await
                .map_err(|error| error.to_string())?;
            Ok(contents
                .pop()
                .flatten()
                .map(|content| String::from_utf8_lossy(&content).into_owned()))
        })
    }
}

/// Reads documents folders of the project repository a hosted job fetches into its state
/// directory: each run start fetches the current `main` again.
pub struct HostedDocumentsSource {
    documents: Arc<ProjectDocuments>,
}

impl HostedDocumentsSource {
    pub fn new(documents: ProjectDocuments) -> Self {
        Self {
            documents: Arc::new(documents),
        }
    }
}

impl RecordsSource for HostedDocumentsSource {
    fn main_commit(&self, cx: &mut App) -> Task<Result<String, String>> {
        let documents = self.documents.clone();
        cx.background_spawn(async move {
            documents
                .fetch_main()
                .await
                .map_err(|error| error.to_string())
        })
    }

    fn read_log(
        &self,
        commit: &str,
        name: &LogName,
        cx: &mut App,
    ) -> Task<Result<Vec<String>, String>> {
        let documents = self.documents.clone();
        let commit = commit.to_string();
        let name = name.clone();
        cx.background_spawn(async move {
            documents
                .read_tree(&commit, &log_prefix(&name))
                .await
                .map(segment_texts)
                .map_err(|error| log_error(&name, error))
        })
    }

    fn project_file(&self, commit: &str, cx: &mut App) -> Task<Result<Option<String>, String>> {
        let documents = self.documents.clone();
        let commit = commit.to_string();
        cx.background_spawn(async move {
            documents
                .read_file(&commit, &project_path())
                .await
                .map(|file| file.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
                .map_err(|error| error.to_string())
        })
    }
}

impl DocumentsSource for HostedDocumentsSource {
    fn main_commit(&self) -> Result<String, String> {
        futures::executor::block_on(self.documents.fetch_main()).map_err(|error| error.to_string())
    }

    fn read_folder(&self, commit: &str, folder: &TaskFolder) -> Result<Vec<FolderFile>, String> {
        let files = futures::executor::block_on(self.documents.read_folder(commit, folder))
            .map_err(|error| error.to_string())?;
        Ok(files
            .into_iter()
            .map(|(rel, content)| FolderFile { rel, content })
            .collect())
    }
}
