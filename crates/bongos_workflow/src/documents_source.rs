//! The production [`DocumentsSource`]s: a project repository's `main` branch read with git, from
//! its checkout here ([`RepoDocumentsSource`]) or, on a hosted job, fetched from the project
//! repository with the project token ([`HostedDocumentsSource`]).

use bongos_hosted::documents_view::ProjectDocuments;
use bongos_project_repo::{MAIN_BRANCH, ProjectRepo};
use bongos_project_repo_model::documents::TaskFolder;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, DOCUMENTS_DIR};

use crate::project_writes::{DocumentsSource, FolderFile};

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

/// Reads documents folders of the project repository a hosted job fetches into its state
/// directory: each run start fetches the current `main` again.
pub struct HostedDocumentsSource {
    documents: ProjectDocuments,
}

impl HostedDocumentsSource {
    pub fn new(documents: ProjectDocuments) -> Self {
        Self { documents }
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
