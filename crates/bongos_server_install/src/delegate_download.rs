//! A pinned server's download for its language server adapter: status, progress and cancel go
//! through the adapter's `LspAdapterDelegate`, and the error is the status text.

use std::{path::Path, sync::Arc};

use gpui::{AppContext as _, AsyncApp};
use language::{BinaryStatus, LspAdapterDelegate};
use lsp::LanguageServerName;

use crate::{
    install::InstallCancelled,
    locks::LockRegistry,
    manifest::ManifestEntry,
    pinned::{self, PinnedInstall, PinnedServer},
};

/// Installs the pin `entry` of `server` under `languages_dir` on the background executor, with the
/// process's lock registry. The delegate gets the `Downloading` status, the progress and the cancel
/// flag, all under `server.adapter_name`. A cancel's error is `InstallCancelled`'s text; any other
/// is `could not download <display name>` followed by the cause.
pub async fn download_with_delegate(
    delegate: &Arc<dyn LspAdapterDelegate>,
    server: PinnedServer,
    entry: &ManifestEntry,
    languages_dir: &Path,
    cx: &mut AsyncApp,
) -> Result<PinnedInstall, String> {
    let name = LanguageServerName::new_static(server.adapter_name);
    delegate.update_status(name.clone(), BinaryStatus::Downloading);
    let cancel = delegate.download_cancel_flag(name);
    let locks = cx.update(|cx| LockRegistry::global(cx));
    let task = cx.update(|cx| {
        let delegate = delegate.clone();
        let http = delegate.http_client();
        let entry = entry.clone();
        let languages_dir = languages_dir.to_path_buf();
        cx.background_spawn(async move {
            let progress = {
                let delegate = delegate.clone();
                move |done, total| {
                    delegate.report_download_progress(
                        LanguageServerName::new_static(server.adapter_name),
                        done,
                        total,
                    )
                }
            };
            pinned::ensure_installed(
                &locks,
                server,
                &entry,
                &languages_dir,
                http.as_ref(),
                &progress,
                &cancel,
            )
            .await
        })
    });
    match task.await {
        Ok(installed) => Ok(installed),
        Err(error) if error.downcast_ref::<InstallCancelled>().is_some() => Err(error.to_string()),
        Err(error) => Err(format!(
            "could not download {}\n{error:#}",
            server.display_name
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsStr,
        fs,
        path::PathBuf,
        sync::{
            Mutex,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
    };

    use anyhow::{Result, bail};
    use async_trait::async_trait;
    use collections::HashMap;
    use futures::{
        FutureExt as _, StreamExt as _,
        channel::{mpsc, oneshot},
        future::Shared,
    };
    use gpui::{App, TestAppContext};
    use http_client::{AsyncBody, FakeHttpClient, HttpClient, Response};
    use language::LspAdapter;
    use lsp::LanguageServerBinary;
    use settings::WorktreeId;
    use util::rel_path::RelPath;

    use super::*;
    use crate::{
        install::{
            PROGRESS_STEP,
            test_support::{VERSION, entry_for, files, sha256, tar_gz},
            tests::{serving, zip},
        },
        installed::{MARKER, Marker},
        manifest::ArchiveKind,
        pinned::{JDTLS, TERRAFORM_LS, check_installed},
    };

    /// A delegate that records what a download reports, with a cancel flag the test can reach.
    struct Delegate {
        http: Arc<dyn HttpClient>,
        statuses: Mutex<Vec<(LanguageServerName, BinaryStatus)>>,
        progress: Mutex<Vec<(LanguageServerName, u64, Option<u64>)>>,
        cancel: Arc<AtomicBool>,
    }

    impl Delegate {
        fn new(http: Arc<dyn HttpClient>) -> Arc<Self> {
            Self::with_cancel(http, Arc::default())
        }

        fn with_cancel(http: Arc<dyn HttpClient>, cancel: Arc<AtomicBool>) -> Arc<Self> {
            Arc::new(Self {
                http,
                statuses: Mutex::default(),
                progress: Mutex::default(),
                cancel,
            })
        }

        fn statuses(&self) -> Vec<(LanguageServerName, BinaryStatus)> {
            self.statuses.lock().unwrap().clone()
        }

        fn progress(&self) -> Vec<(LanguageServerName, u64, Option<u64>)> {
            self.progress.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LspAdapterDelegate for Delegate {
        fn show_notification(&self, _: &str, _: &mut App) {}
        fn http_client(&self) -> Arc<dyn HttpClient> {
            self.http.clone()
        }
        fn worktree_id(&self) -> WorktreeId {
            WorktreeId::from_usize(1)
        }
        fn worktree_root_path(&self) -> &Path {
            Path::new("/")
        }
        fn resolve_relative_path(&self, path: PathBuf) -> PathBuf {
            path
        }
        fn update_status(&self, name: LanguageServerName, status: BinaryStatus) {
            self.statuses.lock().unwrap().push((name, status));
        }
        fn registered_lsp_adapters(&self) -> Vec<Arc<dyn LspAdapter>> {
            Vec::new()
        }
        async fn language_server_download_dir(&self, _: &LanguageServerName) -> Option<Arc<Path>> {
            None
        }
        async fn npm_package_installed_version(
            &self,
            _: &str,
        ) -> Result<Option<(PathBuf, semver::Version)>> {
            Ok(None)
        }
        async fn which(&self, _: &OsStr) -> Option<PathBuf> {
            None
        }
        async fn shell_env(&self) -> HashMap<String, String> {
            Default::default()
        }
        async fn read_text_file(&self, _: &RelPath) -> Result<String> {
            bail!("no files")
        }
        async fn try_exec(&self, _: LanguageServerBinary) -> Result<()> {
            Ok(())
        }
        fn report_download_progress(
            &self,
            name: LanguageServerName,
            done: u64,
            total: Option<u64>,
        ) {
            self.progress.lock().unwrap().push((name, done, total));
        }
        /// Resets the flag as a download starts, like the app's delegate.
        fn download_cancel_flag(&self, _: LanguageServerName) -> Arc<AtomicBool> {
            self.cancel.store(false, Ordering::SeqCst);
            self.cancel.clone()
        }
    }

    fn start(
        cx: &mut TestAppContext,
        delegate: &Arc<Delegate>,
        server: PinnedServer,
        entry: &ManifestEntry,
        languages: &Path,
    ) -> gpui::Task<Result<PinnedInstall, String>> {
        let delegate: Arc<dyn LspAdapterDelegate> = delegate.clone();
        let entry = entry.clone();
        let languages = languages.to_path_buf();
        cx.update(|cx| {
            cx.spawn(async move |cx| {
                download_with_delegate(&delegate, server, &entry, &languages, cx).await
            })
        })
    }

    /// The entries under `server`'s install dir, lock files left out (they are never deleted).
    fn left_behind(server: PinnedServer, languages: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(server.install_dir(languages))
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| !name.ends_with(".lock"))
            .collect();
        names.sort();
        names
    }

    /// A client that serves `archive` only once `release` fires, counting the requests and
    /// announcing each on the returned channel.
    struct Gated {
        client: Arc<dyn HttpClient>,
        requests: Arc<AtomicUsize>,
        arrived: mpsc::UnboundedReceiver<()>,
        release: oneshot::Sender<()>,
    }

    fn gated(archive: Vec<u8>) -> Gated {
        let (release, gate) = oneshot::channel::<()>();
        let gate: Shared<oneshot::Receiver<()>> = gate.shared();
        let (announce, arrived) = mpsc::unbounded();
        let requests = Arc::new(AtomicUsize::new(0));
        let archive = Arc::new(archive);
        let client = FakeHttpClient::create({
            let requests = requests.clone();
            move |_| {
                requests.fetch_add(1, Ordering::SeqCst);
                announce.unbounded_send(()).ok();
                let (gate, archive) = (gate.clone(), archive.clone());
                async move {
                    gate.await.ok();
                    Ok(Response::builder()
                        .status(200)
                        .header("Content-Length", archive.len())
                        .body(AsyncBody::from(archive.to_vec()))
                        .unwrap())
                }
            }
        });
        Gated {
            client,
            requests,
            arrived,
            release,
        }
    }

    #[gpui::test]
    async fn test_delegate_download_sets_downloading_and_reports_progress_under_the_adapter(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let languages = tempfile::tempdir().unwrap();
        let archive = zip(&files(0, true));
        let entry = entry_for(&archive, ArchiveKind::Zip);
        let delegate = Delegate::new(serving(archive.clone(), None));

        start(cx, &delegate, TERRAFORM_LS, &entry, languages.path())
            .await
            .unwrap();

        let name = LanguageServerName::new_static("terraform-ls");
        assert_eq!(
            delegate.statuses(),
            [(name.clone(), BinaryStatus::Downloading)]
        );
        let progress = delegate.progress();
        assert!(!progress.is_empty());
        assert!(progress.iter().all(|(reported, _, _)| *reported == name));
        let length = archive.len() as u64;
        assert_eq!(
            progress.last().map(|(_, done, total)| (*done, *total)),
            Some((length, Some(length)))
        );
    }

    #[gpui::test]
    async fn test_delegate_download_first_install_writes_the_marker(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let languages = tempfile::tempdir().unwrap();
        let archive = tar_gz(&files(0, true));
        let entry = entry_for(&archive, ArchiveKind::TarGz);
        let delegate = Delegate::new(serving(archive.clone(), None));

        let installed = start(cx, &delegate, JDTLS, &entry, languages.path())
            .await
            .unwrap();

        let version_dir = JDTLS.version_dir(languages.path(), VERSION);
        assert_eq!(installed.server, JDTLS);
        assert_eq!(installed.version, VERSION);
        assert_eq!(installed.dir, version_dir);
        assert_eq!(installed.binary.path, version_dir.join("bin/launcher"));
        let marker: Marker =
            serde_json::from_str(&fs::read_to_string(version_dir.join(MARKER)).unwrap()).unwrap();
        assert_eq!(marker.version, VERSION);
        assert_eq!(marker.sha256, sha256(&archive));
        assert!(check_installed(JDTLS, &entry, languages.path()).is_some());
        assert_eq!(left_behind(JDTLS, languages.path()), [VERSION]);
    }

    #[gpui::test]
    async fn test_delegate_download_cancel_is_the_cancelled_text_and_leaves_nothing(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let languages = tempfile::tempdir().unwrap();
        let archive = tar_gz(&files(3 * 1024 * 1024, true));
        let entry = entry_for(&archive, ArchiveKind::TarGz);
        // The server raises the delegate's cancel flag partway through the body.
        let cancel = Arc::new(AtomicBool::new(false));
        let delegate = Delegate::with_cancel(
            serving(archive, Some((PROGRESS_STEP as usize, cancel.clone()))),
            cancel,
        );

        let error = start(cx, &delegate, JDTLS, &entry, languages.path())
            .await
            .unwrap_err();

        assert_eq!(error, InstallCancelled.to_string());
        assert!(delegate.cancel.load(Ordering::SeqCst));
        assert!(!JDTLS.version_dir(languages.path(), VERSION).exists());
        assert!(check_installed(JDTLS, &entry, languages.path()).is_none());
        assert_eq!(left_behind(JDTLS, languages.path()), Vec::<String>::new());
    }

    #[gpui::test]
    async fn test_delegate_download_failure_names_the_server_and_cleans_up(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let languages = tempfile::tempdir().unwrap();
        let archive = tar_gz(&files(0, true));
        let entry = entry_for(&archive, ArchiveKind::TarGz);

        // An HTTP error.
        let failing: Arc<dyn HttpClient> = FakeHttpClient::create(|_| async move {
            Ok(Response::builder()
                .status(500)
                .body(AsyncBody::default())
                .unwrap())
        });
        let delegate = Delegate::new(failing);
        let error = start(cx, &delegate, JDTLS, &entry, languages.path())
            .await
            .unwrap_err();
        assert!(error.starts_with("could not download jdtls\n"), "{error}");
        assert!(error.contains("500"), "{error}");
        assert_eq!(left_behind(JDTLS, languages.path()), Vec::<String>::new());

        // A digest mismatch, under the other server's display name.
        let mut tampered = zip(&files(0, true));
        let entry = entry_for(&tampered, ArchiveKind::Zip);
        let middle = tampered.len() / 2;
        tampered[middle] ^= 0xff;
        let delegate = Delegate::new(serving(tampered.clone(), None));
        let error = start(cx, &delegate, TERRAFORM_LS, &entry, languages.path())
            .await
            .unwrap_err();
        assert!(
            error.starts_with("could not download terraform-ls\n"),
            "{error}"
        );
        assert!(error.contains(&sha256(&tampered)), "{error}");
        assert_eq!(
            left_behind(TERRAFORM_LS, languages.path()),
            Vec::<String>::new()
        );
        assert!(check_installed(TERRAFORM_LS, &entry, languages.path()).is_none());
    }

    #[gpui::test]
    async fn test_delegate_download_waits_for_a_lock_held_by_another_install(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let languages = tempfile::tempdir().unwrap();
        let archive = tar_gz(&files(0, true));
        let entry = entry_for(&archive, ArchiveKind::TarGz);
        let served = gated(archive);
        served.release.send(()).unwrap();
        let delegate = Delegate::new(served.client.clone());

        // Another install of the same build holds its version lock until told to let go.
        let locks = cx.update(|cx| LockRegistry::global(cx));
        let (held_tx, held_rx) = oneshot::channel::<()>();
        let (let_go_tx, let_go_rx) = oneshot::channel::<()>();
        let holder = cx.executor().spawn({
            let install_dir = JDTLS.install_dir(languages.path());
            async move {
                let guard = locks
                    .version_lock(&install_dir, VERSION, &AtomicBool::new(false))
                    .await
                    .unwrap();
                held_tx.send(()).unwrap();
                let_go_rx.await.ok();
                drop(guard);
            }
        });
        held_rx.await.unwrap();

        let mut task = Some(start(cx, &delegate, JDTLS, &entry, languages.path()));
        cx.run_until_parked();
        assert!(task.as_mut().unwrap().now_or_never().is_none());
        assert_eq!(served.requests.load(Ordering::SeqCst), 0);
        assert_eq!(
            delegate.statuses(),
            [(
                LanguageServerName::new_static("jdtls"),
                BinaryStatus::Downloading
            )]
        );
        assert!(delegate.progress().is_empty());

        let_go_tx.send(()).unwrap();
        holder.await;
        let installed = task.take().unwrap().await.unwrap();
        assert_eq!(installed.dir, JDTLS.version_dir(languages.path(), VERSION));
        assert_eq!(served.requests.load(Ordering::SeqCst), 1);
    }

    #[gpui::test]
    async fn test_delegate_download_two_adapters_one_installs_the_other_waits(
        cx: &mut TestAppContext,
    ) {
        cx.executor().allow_parking();
        let languages = tempfile::tempdir().unwrap();
        let archive = tar_gz(&files(0, true));
        let entry = entry_for(&archive, ArchiveKind::TarGz);
        let mut served = gated(archive);
        let first = Delegate::new(served.client.clone());
        let second = Delegate::new(served.client.clone());

        // The first holds the version lock while its request waits on the gate.
        let first_task = start(cx, &first, JDTLS, &entry, languages.path());
        served.arrived.next().await.unwrap();

        let mut second_task = Some(start(cx, &second, JDTLS, &entry, languages.path()));
        cx.run_until_parked();
        assert!(second_task.as_mut().unwrap().now_or_never().is_none());
        assert_eq!(served.requests.load(Ordering::SeqCst), 1);
        let downloading = [(
            LanguageServerName::new_static("jdtls"),
            BinaryStatus::Downloading,
        )];
        assert_eq!(second.statuses(), downloading);
        assert!(second.progress().is_empty());

        served.release.send(()).unwrap();
        let first_installed = first_task.await.unwrap();
        let second_installed = second_task.take().unwrap().await.unwrap();
        assert_eq!(first_installed.dir, second_installed.dir);
        assert_eq!(first.statuses(), downloading);
        assert!(!first.progress().is_empty());
        // The waiter found the build installed once the lock was free: no second request.
        assert_eq!(served.requests.load(Ordering::SeqCst), 1);
        assert!(second.progress().is_empty());
        assert_eq!(left_behind(JDTLS, languages.path()), [VERSION]);
    }
}
