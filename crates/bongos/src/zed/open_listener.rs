use crate::handle_open_request;
use crate::restore_or_create_workspace;
use agent_ui::ExternalSourcePrompt;
use anyhow::{Context as _, Result, anyhow};
use cli::{CliRequest, CliResponse, CliResponseSink};
use cli::{IpcHandshake, ipc};
use editor::Editor;
use fs::Fs;
use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender};
use futures::channel::{mpsc, oneshot};
use futures::future;

use futures::{FutureExt, StreamExt};
use git_ui::{file_diff_view::FileDiffView, multi_diff_view::MultiDiffView};
use gpui::{App, AsyncApp, Global, TaskExt, WindowHandle};
use recent_projects::{RemoteSettings, navigate_to_positions, open_remote_project};
use remote::{RemoteConnectionOptions, WslConnectionOptions};
use settings::Settings;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use ui::SharedString;
use util::ResultExt;
use util::debug_panic;
use util::paths::PathWithPosition;
use workspace::PathList;
use workspace::item::ItemHandle;
use workspace::{AppState, MultiWorkspace, OpenOptions, OpenResult, SerializedWorkspaceLocation};

#[derive(Default, Debug)]
pub struct OpenRequest {
    pub kind: Option<OpenRequestKind>,
    pub open_paths: Vec<String>,
    pub diff_paths: Vec<[String; 2]>,
    pub diff_all: bool,
    pub dev_container: bool,
    pub remote_connection: Option<RemoteConnectionOptions>,
    pub open_behavior: Option<cli::OpenBehavior>,
}

pub enum OpenRequestKind {
    CliConnection(
        (
            mpsc::UnboundedReceiver<CliRequest>,
            Box<dyn CliResponseSink>,
        ),
    ),
    FocusApp,
    Extension {
        extension_id: String,
    },
    AgentPanel {
        external_source_prompt: Option<ExternalSourcePrompt>,
    },
    InstallSkill {
        /// Full `SKILL.md` contents embedded in a `bongos://skill` share link.
        content: String,
    },
    DockMenuAction {
        index: usize,
    },
    BuiltinJsonSchema {
        schema_path: String,
    },
    Setting {
        /// `None` opens settings without navigating to a specific path.
        setting_path: Option<String>,
    },
    GitClone {
        repo_url: SharedString,
    },
    GitCommit {
        sha: String,
    },
}

impl std::fmt::Debug for OpenRequestKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CliConnection(_) => write!(f, "CliConnection(..)"),
            Self::FocusApp => write!(f, "FocusApp"),
            Self::Extension { extension_id } => f
                .debug_struct("Extension")
                .field("extension_id", extension_id)
                .finish(),
            Self::AgentPanel {
                external_source_prompt,
            } => f
                .debug_struct("AgentPanel")
                .field("external_source_prompt", external_source_prompt)
                .finish(),
            Self::InstallSkill { content } => f
                .debug_struct("InstallSkill")
                .field("content_len", &content.len())
                .finish(),
            Self::DockMenuAction { index } => f
                .debug_struct("DockMenuAction")
                .field("index", index)
                .finish(),
            Self::BuiltinJsonSchema { schema_path } => f
                .debug_struct("BuiltinJsonSchema")
                .field("schema_path", schema_path)
                .finish(),
            Self::Setting { setting_path } => f
                .debug_struct("Setting")
                .field("setting_path", setting_path)
                .finish(),
            Self::GitClone { repo_url } => f
                .debug_struct("GitClone")
                .field("repo_url", repo_url)
                .finish(),
            Self::GitCommit { sha } => f.debug_struct("GitCommit").field("sha", sha).finish(),
        }
    }
}

impl OpenRequest {
    pub fn is_focus_app_only(&self) -> bool {
        matches!(self.kind, Some(OpenRequestKind::FocusApp))
            && self.open_paths.is_empty()
            && self.diff_paths.is_empty()
            && self.remote_connection.is_none()
    }

    pub fn parse(request: RawOpenRequest, cx: &App) -> Result<Self> {
        let mut this = Self::default();

        this.diff_paths = request.diff_paths;
        this.diff_all = request.diff_all;
        this.dev_container = request.dev_container;
        this.open_behavior = request.open_behavior;
        if let Some(wsl) = request.wsl {
            let (user, distro_name) = if let Some((user, distro)) = wsl.split_once('@') {
                if user.is_empty() {
                    anyhow::bail!("user is empty in wsl argument");
                }
                (Some(user.to_string()), distro.to_string())
            } else {
                (None, wsl)
            };
            this.remote_connection = Some(RemoteConnectionOptions::Wsl(WslConnectionOptions {
                distro_name,
                user,
            }));
        }

        for url in request.urls {
            if let Some(server_name) = url.strip_prefix("bongos-cli://") {
                this.kind = Some(OpenRequestKind::CliConnection(connect_to_cli(server_name)?));
            } else if let Some(action_index) = url.strip_prefix("bongos-dock-action://") {
                this.kind = Some(OpenRequestKind::DockMenuAction {
                    index: action_index.parse()?,
                });
            } else if let Some(file) = url.strip_prefix("file://") {
                this.parse_file_path(file)
            } else if let Some(file) = url.strip_prefix("bongos://file") {
                this.parse_file_path(file)
            } else if let Some(file) = url.strip_prefix("bongos://ssh") {
                let ssh_url = "ssh:/".to_string() + file;
                this.parse_ssh_file_path(&ssh_url, cx)?
            } else if let Some(extension_id) = url.strip_prefix("bongos://extension/") {
                this.kind = Some(OpenRequestKind::Extension {
                    extension_id: extension_id.to_string(),
                });
            } else if url.starts_with(agent_skills::SKILL_SHARE_LINK_PREFIX) {
                this.parse_skill_install_url(&url)?
            } else if let Some(agent_path) = url.strip_prefix("bongos://agent") {
                this.parse_agent_url(agent_path)
            } else if url == "bongos://" || url == "bongos://open" || url == "bongos://open/" {
                this.kind = Some(OpenRequestKind::FocusApp);
            } else if let Some(schema_path) = url.strip_prefix("bongos://schemas/") {
                this.kind = Some(OpenRequestKind::BuiltinJsonSchema {
                    schema_path: schema_path.to_string(),
                });
            } else if url == "bongos://settings" || url == "bongos://settings/" {
                this.kind = Some(OpenRequestKind::Setting { setting_path: None });
            } else if let Some(setting_path) = url.strip_prefix("bongos://settings/") {
                this.kind = Some(OpenRequestKind::Setting {
                    setting_path: Some(setting_path.to_string()),
                });
            } else if let Some(clone_path) = url.strip_prefix("bongos://git/clone") {
                this.parse_git_clone_url(clone_path)?
            } else if let Some(commit_path) = url.strip_prefix("bongos://git/commit/") {
                this.parse_git_commit_url(commit_path)?
            } else if url.starts_with("ssh://") {
                this.parse_ssh_file_path(&url, cx)?
            } else {
                log::error!("unhandled url: {}", url);
            }
        }

        Ok(this)
    }

    fn parse_file_path(&mut self, file: &str) {
        if let Some(decoded) = urlencoding::decode(file).log_err() {
            self.open_paths.push(decoded.into_owned())
        }
    }

    fn parse_agent_url(&mut self, agent_path: &str) {
        // Format: "" or "?prompt=<text>".
        let agent_path = agent_path.strip_prefix('/').unwrap_or(agent_path);
        let external_source_prompt = agent_path.strip_prefix('?').and_then(|query| {
            url::form_urlencoded::parse(query.as_bytes())
                .find_map(|(key, value)| (key == "prompt").then_some(value))
                .and_then(|prompt| ExternalSourcePrompt::new(prompt.as_ref()))
        });
        self.kind = Some(OpenRequestKind::AgentPanel {
            external_source_prompt,
        });
    }

    fn parse_skill_install_url(&mut self, url: &str) -> Result<()> {
        // Format: bongos://skill?data=<base64url of SKILL.md contents>
        let content = agent_skills::decode_skill_share_link(url)?;
        self.kind = Some(OpenRequestKind::InstallSkill { content });
        Ok(())
    }

    fn parse_git_clone_url(&mut self, clone_path: &str) -> Result<()> {
        // Format: /?repo=<url> or ?repo=<url>
        let clone_path = clone_path.strip_prefix('/').unwrap_or(clone_path);

        let query = clone_path
            .strip_prefix('?')
            .context("invalid git clone url: missing query string")?;

        let repo_url = url::form_urlencoded::parse(query.as_bytes())
            .find_map(|(key, value)| (key == "repo").then_some(value))
            .filter(|s| !s.is_empty())
            .context("invalid git clone url: missing repo query parameter")?
            .to_string()
            .into();

        self.kind = Some(OpenRequestKind::GitClone { repo_url });

        Ok(())
    }

    fn parse_git_commit_url(&mut self, commit_path: &str) -> Result<()> {
        // Format: <sha>?repo=<path>
        let (sha, query) = commit_path
            .split_once('?')
            .context("invalid git commit url: missing query string")?;
        anyhow::ensure!(!sha.is_empty(), "invalid git commit url: missing sha");

        let repo = url::form_urlencoded::parse(query.as_bytes())
            .find_map(|(key, value)| (key == "repo").then_some(value))
            .filter(|s| !s.is_empty())
            .context("invalid git commit url: missing repo query parameter")?
            .to_string();

        self.open_paths.push(repo);

        self.kind = Some(OpenRequestKind::GitCommit {
            sha: sha.to_string(),
        });

        Ok(())
    }

    fn parse_ssh_file_path(&mut self, file: &str, cx: &App) -> Result<()> {
        let url = parse_ssh_url(file)?;
        let host = match url
            .host()
            .with_context(|| format!("missing host in ssh url: {url}"))?
        {
            url::Host::Domain(host) => host.to_string(),
            url::Host::Ipv4(host) => host.to_string(),
            url::Host::Ipv6(host) => host.to_string(),
        };
        let username = if url.username().is_empty() {
            None
        } else {
            Some(urlencoding::decode(url.username())?.into_owned())
        };
        let port = url.port();
        anyhow::ensure!(
            self.open_paths.is_empty(),
            "cannot open both local and ssh paths"
        );
        let mut connection_options =
            RemoteSettings::get_global(cx).connection_options_for(host, port, username);
        if let Some(password) = url.password() {
            connection_options.password = Some(urlencoding::decode(password)?.into_owned());
        }

        let connection_options = RemoteConnectionOptions::Ssh(connection_options);
        if let Some(ssh_connection) = &self.remote_connection {
            anyhow::ensure!(
                *ssh_connection == connection_options,
                "cannot open multiple different remote connections"
            );
        }
        self.remote_connection = Some(connection_options);
        self.parse_file_path(url.path());
        Ok(())
    }
}

fn parse_ssh_url(url: &str) -> Result<url::Url> {
    if let Ok(url) = url::Url::parse(url) {
        return Ok(url);
    }
    // SCP/git style urls use ':' to separate from Authority and Path.
    // They are unsupported by Url::parse, but can be normalized into a Url.
    //   SCPUrl("ssh://user@host:~/relpath") => Url("ssh://user@host/~/relpath")
    //   SCPUrl("ssh://user@host:/abs/path") => Url("ssh://user@host/abs/path")
    //
    // TODO: Add IPv6 support: "ssh://[2600::]:~/foo"
    let ssh_target = url
        .strip_prefix("ssh://")
        .with_context(|| format!("invalid ssh url: {url}"))?;

    let (authority, path) = if let Some((authority, path)) = ssh_target.rsplit_once(":~/") {
        (authority, format!("/~/{path}"))
    } else if let Some((authority, path)) = ssh_target.rsplit_once(":/") {
        (authority, format!("/{path}"))
    } else {
        anyhow::bail!("invalid ssh url: {url}");
    };

    let (userinfo, host) = authority
        .rsplit_once('@')
        .map_or((None, authority), |(userinfo, host)| (Some(userinfo), host));
    anyhow::ensure!(
        !host.is_empty() && !host.starts_with('[') && !host.contains(':'),
        "invalid ssh url: {url}"
    );

    let normalized_authority = if let Some(userinfo) = userinfo {
        let (username, colon_password) =
            if let Some((username, password)) = userinfo.split_once(':') {
                (
                    urlencoding::encode(&urlencoding::decode(username)?).into_owned(),
                    format!(
                        ":{}",
                        urlencoding::encode(&urlencoding::decode(password)?).into_owned()
                    ),
                )
            } else {
                (
                    urlencoding::encode(&urlencoding::decode(userinfo)?).into_owned(),
                    String::new(),
                )
            };
        format!("{username}{colon_password}@{host}")
    } else {
        authority.to_string()
    };

    Ok(url::Url::parse(&format!(
        "ssh://{normalized_authority}{path}"
    ))?)
}

#[derive(Clone)]
pub struct OpenListener(UnboundedSender<RawOpenRequest>);

#[derive(Default)]
pub struct RawOpenRequest {
    pub urls: Vec<String>,
    pub diff_paths: Vec<[String; 2]>,
    pub diff_all: bool,
    pub dev_container: bool,
    pub wsl: Option<String>,
    pub open_behavior: Option<cli::OpenBehavior>,
}

impl Global for OpenListener {}

impl OpenListener {
    pub fn new() -> (Self, UnboundedReceiver<RawOpenRequest>) {
        let (tx, rx) = mpsc::unbounded();
        (OpenListener(tx), rx)
    }

    pub fn open(&self, request: RawOpenRequest) {
        self.0
            .unbounded_send(request)
            .context("no listener for open requests")
            .log_err();
    }
}

/// Opens every URL another process sends to the single instance's socket, which the instance guard
/// bound while holding the instance lock.
#[cfg(unix)]
pub fn listen_for_cli_connections(
    instance: &bongos_server_model::InstanceGuard,
    opener: OpenListener,
) -> Result<()> {
    let listener = instance.socket().try_clone()?;
    thread::spawn(move || {
        let mut buf = [0u8; 1024];
        while let Ok(len) = listener.recv(&mut buf) {
            opener.open(RawOpenRequest {
                urls: vec![String::from_utf8_lossy(&buf[..len]).to_string()],
                ..Default::default()
            });
        }
    });
    Ok(())
}

fn connect_to_cli(
    server_name: &str,
) -> Result<(
    mpsc::UnboundedReceiver<CliRequest>,
    Box<dyn CliResponseSink>,
)> {
    let handshake_tx = ipc::IpcSender::<IpcHandshake>::connect(server_name.to_string())
        .context("error connecting to cli")?;
    let (request_tx, request_rx) = ipc::channel::<CliRequest>()?;
    let (response_tx, response_rx) = ipc::channel::<CliResponse>()?;

    handshake_tx
        .send(IpcHandshake {
            requests: request_tx,
            responses: response_rx,
        })
        .context("error sending ipc handshake")?;

    let (async_request_tx, async_request_rx) = futures::channel::mpsc::unbounded::<CliRequest>();
    thread::spawn(move || {
        while let Ok(cli_request) = request_rx.recv() {
            if async_request_tx.unbounded_send(cli_request).is_err() {
                break;
            }
        }
        anyhow::Ok(())
    });

    Ok((async_request_rx, Box::new(response_tx)))
}

pub async fn open_paths_with_positions(
    path_positions: &[PathWithPosition],
    diff_paths: &[[String; 2]],
    diff_all: bool,
    app_state: Arc<AppState>,
    open_options: workspace::OpenOptions,
    cx: &mut AsyncApp,
) -> Result<(
    WindowHandle<MultiWorkspace>,
    Vec<Option<Result<Box<dyn ItemHandle>>>>,
)> {
    let paths = path_positions
        .iter()
        .map(|path_with_position| path_with_position.path.clone())
        .collect::<Vec<_>>();

    let OpenResult {
        window: multi_workspace,
        opened_items: mut items,
        ..
    } = cx
        .update(|cx| workspace::open_paths(&paths, app_state.clone(), open_options, cx))
        .await?;

    if diff_all && !diff_paths.is_empty() {
        if let Ok(diff_view) = multi_workspace.update(cx, |multi_workspace, window, cx| {
            multi_workspace.workspace().update(cx, |workspace, cx| {
                MultiDiffView::open(diff_paths.to_vec(), workspace, window, cx)
            })
        }) {
            if let Some(diff_view) = diff_view.await.log_err() {
                items.push(Some(Ok(Box::new(diff_view))));
            }
        }
    } else {
        let workspace_weak = multi_workspace.read_with(cx, |multi_workspace, _cx| {
            multi_workspace.workspace().downgrade()
        })?;
        let canonicalize = async |raw: &str| {
            app_state
                .fs
                .canonicalize(Path::new(raw))
                .await
                .with_context(|| format!("opening --diff path {raw:?}"))
        };
        for diff_pair in diff_paths {
            let (old_path, new_path) =
                match futures::join!(canonicalize(&diff_pair[0]), canonicalize(&diff_pair[1])) {
                    (Ok(old), Ok(new)) => (old, new),
                    (old, new) => {
                        for result in [old, new] {
                            if let Err(err) = result {
                                items.push(Some(Err(err)));
                            }
                        }
                        continue;
                    }
                };
            if let Ok(diff_view) = multi_workspace.update(cx, |_multi_workspace, window, cx| {
                FileDiffView::open(old_path, new_path, workspace_weak.clone(), window, cx)
            }) {
                if let Some(diff_view) = diff_view.await.log_err() {
                    items.push(Some(Ok(Box::new(diff_view))))
                }
            }
        }
    }

    for (item, path) in items.iter_mut().zip(&paths) {
        if let Some(Err(error)) = item {
            *error = anyhow!("error opening {path:?}: {error:#}");
        }
    }

    let items_for_navigation = items
        .iter()
        .map(|item| item.as_ref().and_then(|r| r.as_ref().ok()).cloned())
        .collect::<Vec<_>>();
    navigate_to_positions(&multi_workspace, items_for_navigation, path_positions, cx);

    Ok((multi_workspace, items))
}

pub async fn handle_cli_connection(
    (mut requests, responses): (
        mpsc::UnboundedReceiver<CliRequest>,
        Box<dyn CliResponseSink>,
    ),
    app_state: Arc<AppState>,
    cx: &mut AsyncApp,
) {
    if let Some(request) = requests.next().await {
        match request {
            CliRequest::Open {
                urls,
                paths,
                diff_paths,
                diff_all,
                wait,
                wsl,
                mut open_behavior,
                env,
                user_data_dir: _,
                dev_container,
                cwd,
                new_window,
            } => {
                // With the server on, `-n` is `window::New` from the most recent window, with the
                // files opened in it.
                if new_window && urls.is_empty() && diff_paths.is_empty() {
                    cx.update(|cx| cx.activate(true));
                    if let Some(status) =
                        open_in_new_window(&paths, wait, &app_state, responses.as_ref(), cx).await
                    {
                        responses.send(CliResponse::Exit { status }).log_err();
                        return;
                    }
                }
                // Otherwise (the server off, no window to start from, a directory, a URL or a
                // diff) it is an always-new open.
                if new_window {
                    open_behavior = cli::OpenBehavior::AlwaysNew;
                }
                if !urls.is_empty() {
                    cx.update(|cx| {
                        match OpenRequest::parse(
                            RawOpenRequest {
                                urls,
                                diff_paths,
                                diff_all,
                                dev_container,
                                wsl,
                                open_behavior: Some(open_behavior),
                            },
                            cx,
                        ) {
                            Ok(open_request) => {
                                cx.activate(true);
                                handle_open_request(open_request, app_state.clone(), cx);
                                responses.send(CliResponse::Exit { status: 0 }).log_err();
                            }
                            Err(e) => {
                                responses
                                    .send(CliResponse::Stderr {
                                        message: format!("{e}"),
                                    })
                                    .log_err();
                                responses.send(CliResponse::Exit { status: 1 }).log_err();
                            }
                        };
                    });
                    return;
                }

                if open_behavior == cli::OpenBehavior::Default {
                    match resolve_open_behavior(
                        &paths,
                        &app_state,
                        responses.as_ref(),
                        &mut requests,
                        cx,
                    )
                    .await
                    {
                        Some(settings::CliDefaultOpenBehavior::ExistingWindow) => {
                            open_behavior = cli::OpenBehavior::ExistingWindow;
                        }
                        Some(settings::CliDefaultOpenBehavior::NewWindow) => {
                            open_behavior = cli::OpenBehavior::Classic;
                        }
                        None => {}
                    }
                }

                cx.update(|cx| cx.activate(true));

                let open_workspace_result = open_workspaces(
                    paths,
                    diff_paths,
                    diff_all,
                    open_behavior,
                    responses.as_ref(),
                    wait,
                    dev_container,
                    app_state.clone(),
                    env,
                    cwd,
                    cx,
                )
                .await;

                let status = open_workspace_result.unwrap_or(1);
                responses.send(CliResponse::Exit { status }).log_err();
            }
            CliRequest::SetOpenBehavior { .. } => {
                // We handle this case in a situation-specific way in
                // resolve_open_behavior
                debug_panic!("unexpected SetOpenBehavior message");
            }
            CliRequest::Status => {
                let windows = cx.update(|cx| open_window_count(cx));
                responses
                    .send(CliResponse::Status {
                        pid: std::process::id(),
                        windows,
                    })
                    .log_err();
                responses.send(CliResponse::Exit { status: 0 }).log_err();
            }
            CliRequest::Daemon => {
                // The instance is running; a daemon start opens no window, and one that finds it
                // already running has nothing to add.
                responses.send(CliResponse::Exit { status: 0 }).log_err();
            }
            CliRequest::Quit { force, interactive } => {
                if !cx.update(|cx| bongos_server::quit::takes_over(cx)) {
                    // The exit code goes out first: quitting ends this process.
                    responses.send(CliResponse::Exit { status: 0 }).log_err();
                    cx.update(|cx| super::quit(&zed_actions::Quit, cx));
                    return;
                }
                // The server's quit: the list when something would be lost, then the exit code of
                // the decision (0 only when the app quits).
                let responses: std::rc::Rc<dyn CliResponseSink> = std::rc::Rc::from(responses);
                let reply = {
                    let responses = responses.clone();
                    std::rc::Rc::new(move |reply| {
                        let response = match reply {
                            bongos_server::quit::CliReply::Blockers(summary) => {
                                CliResponse::QuitBlockers(summary)
                            }
                            bongos_server::quit::CliReply::Stderr(message) => {
                                CliResponse::Stderr { message }
                            }
                            bongos_server::quit::CliReply::Exit(status) => {
                                CliResponse::Exit { status }
                            }
                        };
                        responses.send(response).log_err();
                    })
                };
                let answers = requests.filter_map(|request| async move {
                    match request {
                        CliRequest::QuitAnswer(choice) => Some(choice),
                        _ => None,
                    }
                });
                bongos_server::quit::quit_from_cli(
                    force,
                    interactive,
                    Box::pin(answers),
                    reply,
                    cx,
                )
                .await;
            }
            CliRequest::QuitAnswer(_) => {
                debug_panic!("unexpected QuitAnswer message");
            }
        }
    }
}

/// How many windows of workspaces are open.
fn open_window_count(cx: &App) -> usize {
    cx.windows()
        .iter()
        .filter(|window| window.downcast::<MultiWorkspace>().is_some())
        .count()
}

/// Opens `paths` (files) in a new window opened by `window::New` from the most recent window, and
/// returns the exit status. `None` when that does not apply and `-n` is an always-new open: the
/// server is off, no window is open to start from, or a path is a directory (a window on that
/// directory's project).
async fn open_in_new_window(
    paths: &[String],
    wait: bool,
    app_state: &Arc<AppState>,
    responses: &dyn CliResponseSink,
    cx: &mut AsyncApp,
) -> Option<i32> {
    let source = cx.update(|cx| {
        if !bongos_server::survival::keeps_running(cx) {
            return None;
        }
        let session = bongos_server::Session::global(cx)?;
        let most_recent = session.read(cx).windows_by_recency(cx).first().copied();
        most_recent.or_else(|| {
            cx.active_window()
                .and_then(|window| window.downcast::<MultiWorkspace>())
        })
    })?;
    let paths_with_position =
        derive_paths_with_position(app_state.fs.as_ref(), paths.to_vec()).await;
    for path in &paths_with_position {
        if app_state.fs.is_dir(&path.path).await {
            return None;
        }
    }

    let opened = match cx
        .update(|cx| bongos_server::windows::open_new_window(source, cx))
        .await
    {
        Ok(opened) => opened,
        Err(error) => {
            log::error!("opening a new window failed: {error:#}");
            responses
                .send(CliResponse::Stderr {
                    message: format!("could not open a new window: {error:#}"),
                })
                .log_err();
            return Some(1);
        }
    };
    if paths_with_position.is_empty() {
        return Some(0);
    }

    let abs_paths = paths_with_position
        .iter()
        .map(|path| path.path.clone())
        .collect::<Vec<_>>();
    let workspace = opened.workspace.clone();
    let items = match opened.window.update(cx, |_, window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.open_paths(
                abs_paths,
                workspace::OpenOptions {
                    visible: Some(workspace::OpenVisible::None),
                    ..Default::default()
                },
                None,
                window,
                cx,
            )
        })
    }) {
        Ok(open) => open.await,
        Err(error) => {
            responses
                .send(CliResponse::Stderr {
                    message: format!("could not open the files: {error:#}"),
                })
                .log_err();
            return Some(1);
        }
    };
    let items = items
        .into_iter()
        .zip(&paths_with_position)
        .map(|(item, path)| {
            item.map(|item| item.with_context(|| format!("error opening {:?}", path.path)))
        })
        .collect::<Vec<_>>();
    let items_for_navigation = items
        .iter()
        .map(|item| item.as_ref().and_then(|item| item.as_ref().ok()).cloned())
        .collect::<Vec<_>>();
    navigate_to_positions(
        &opened.window,
        items_for_navigation,
        &paths_with_position,
        cx,
    );

    if wait {
        let waited = wait_on_buffers(items, responses, cx).await;
        return Some(if waited.errored {
            1
        } else {
            waited.wait_status
        });
    }
    let mut status = 0;
    for item in items {
        if let Some(Err(error)) = item {
            log::error!("{error:#}");
            responses
                .send(CliResponse::Stderr {
                    message: format!("{error:#}"),
                })
                .log_err();
            status = 1;
        }
    }
    Some(status)
}

/// Resolves the CLI open behavior when no explicit flag (`-n`, `-e`, `--reuse`)
/// was given. May prompt the user interactively on first run.
///
/// Returns `Some(behavior)` to override the default, or `None` if no override
/// is needed (e.g. no existing windows, paths already in a workspace, or the
/// user has already configured `cli_default_open_behavior` in settings).
async fn resolve_open_behavior(
    paths: &[String],
    app_state: &Arc<AppState>,
    responses: &dyn CliResponseSink,
    requests: &mut mpsc::UnboundedReceiver<CliRequest>,
    cx: &mut AsyncApp,
) -> Option<settings::CliDefaultOpenBehavior> {
    let has_existing_windows = cx.update(|cx| {
        cx.windows()
            .iter()
            .any(|window| window.downcast::<MultiWorkspace>().is_some())
    });

    if !has_existing_windows {
        return None;
    }

    if !paths.is_empty() {
        let paths_as_pathbufs: Vec<PathBuf> = paths.iter().map(PathBuf::from).collect();
        let paths_in_existing_workspace = cx.update(|cx| {
            for window in cx.windows() {
                if let Some(multi_workspace) = window.downcast::<MultiWorkspace>() {
                    if let Ok(multi_workspace) = multi_workspace.read(cx) {
                        for workspace in multi_workspace.workspaces() {
                            let project = workspace.read(cx).project().read(cx);
                            if project
                                .visibility_for_paths(&paths_as_pathbufs, false, cx)
                                .is_some()
                            {
                                return true;
                            }
                        }
                    }
                }
            }
            false
        });

        if paths_in_existing_workspace {
            return None;
        }
    }

    if !paths.is_empty() {
        let has_directory =
            futures::future::join_all(paths.iter().map(|p| app_state.fs.is_dir(Path::new(p))))
                .await
                .into_iter()
                .any(|is_dir| is_dir);

        if !has_directory {
            return None;
        }
    }

    let settings_text = app_state
        .fs
        .load(paths::settings_file())
        .await
        .unwrap_or_default();

    if settings_text.contains("cli_default_open_behavior") {
        return None;
    }

    responses.send(CliResponse::PromptOpenBehavior).log_err()?;

    if let Some(CliRequest::SetOpenBehavior { behavior }) = requests.next().await {
        let behavior = match behavior {
            cli::CliBehaviorSetting::ExistingWindow => {
                settings::CliDefaultOpenBehavior::ExistingWindow
            }
            cli::CliBehaviorSetting::NewWindow => settings::CliDefaultOpenBehavior::NewWindow,
        };

        let fs = app_state.fs.clone();
        cx.update(|cx| {
            settings::update_settings_file(fs, cx, move |content, _cx| {
                content.workspace.cli_default_open_behavior = Some(behavior);
            });
        });

        return Some(behavior);
    }

    None
}

pub(crate) fn open_options_for_request(
    open_behavior: Option<cli::OpenBehavior>,
    location: &SerializedWorkspaceLocation,
    cx: &App,
) -> workspace::OpenOptions {
    open_behavior.map_or_else(workspace::OpenOptions::default, |open_behavior| {
        open_options_for_behavior(open_behavior, location, cx)
    })
}

pub(crate) fn open_options_for_behavior(
    open_behavior: cli::OpenBehavior,
    location: &SerializedWorkspaceLocation,
    cx: &App,
) -> workspace::OpenOptions {
    // If reuse flag is passed, open a new workspace in an existing window.
    let requesting_window = if open_behavior == cli::OpenBehavior::Reuse {
        workspace::workspace_windows_for_location(location, cx)
            .into_iter()
            .next()
    } else {
        None
    };
    workspace::OpenOptions {
        workspace_matching: match open_behavior {
            cli::OpenBehavior::AlwaysNew | cli::OpenBehavior::Reuse => {
                workspace::WorkspaceMatching::None
            }
            cli::OpenBehavior::Add => workspace::WorkspaceMatching::MatchSubdirectory,
            _ => workspace::WorkspaceMatching::MatchExact,
        },
        add_dirs_to_sidebar: match open_behavior {
            cli::OpenBehavior::ExistingWindow => true,
            // For the default value, we consult the settings to decide
            // whether to open in a new window or existing window.
            cli::OpenBehavior::Default => {
                workspace::WorkspaceSettings::get_global(cx).cli_default_open_behavior
                    == settings::CliDefaultOpenBehavior::ExistingWindow
            }
            _ => false,
        },
        requesting_window,
        ..Default::default()
    }
}

async fn open_workspaces(
    paths: Vec<String>,
    diff_paths: Vec<[String; 2]>,
    diff_all: bool,
    open_behavior: cli::OpenBehavior,
    responses: &dyn CliResponseSink,
    wait: bool,
    dev_container: bool,
    app_state: Arc<AppState>,
    env: Option<collections::HashMap<String, String>>,
    cwd: Option<PathBuf>,
    cx: &mut AsyncApp,
) -> Result<i32> {
    if paths.is_empty() && diff_paths.is_empty() && open_behavior != cli::OpenBehavior::AlwaysNew {
        // While the server is on, an open with no paths brings up a window of the session.
        if cx.update(|cx| bongos_server::survival::keeps_running(cx)) {
            cx.update(|cx| crate::ensure_window(app_state, cx)).await?;
            return Ok(0);
        }
        restore_or_create_workspace(app_state, cx).await?;
        return Ok(0);
    }

    let grouped_locations: Vec<(SerializedWorkspaceLocation, PathList)> =
        if paths.is_empty() && diff_paths.is_empty() {
            Vec::new()
        } else {
            vec![(
                SerializedWorkspaceLocation::Local,
                PathList::new(&paths.into_iter().map(PathBuf::from).collect::<Vec<_>>()),
            )]
        };

    if grouped_locations.is_empty() {
        cx.update(|cx| {
            let open_options = OpenOptions {
                env,
                ..Default::default()
            };
            workspace::open_new(open_options, app_state, cx, |workspace, window, cx| {
                Editor::new_file(workspace, &Default::default(), window, cx)
            })
            .detach_and_log_err(cx);
        });
        return Ok(0);
    }
    // If there are paths to open, open a workspace for each grouping of paths
    let mut errored = false;
    let mut status = 0;

    for (location, workspace_paths) in grouped_locations {
        let base_open_options =
            cx.update(|cx| open_options_for_behavior(open_behavior, &location, cx));
        let open_options = workspace::OpenOptions {
            wait,
            env: env.clone(),
            open_in_dev_container: dev_container,
            ..base_open_options
        };

        match location {
            SerializedWorkspaceLocation::Local => {
                let workspace_paths = workspace_paths
                    .paths()
                    .iter()
                    .map(|path| path.to_string_lossy().into_owned())
                    .collect();

                let opened = open_local_workspace_with_status(
                    workspace_paths,
                    diff_paths.clone(),
                    diff_all,
                    open_options,
                    cwd.clone(),
                    responses,
                    &app_state,
                    cx,
                )
                .await;

                if opened.errored {
                    errored = true
                }
                status = status.max(opened.wait_status);
            }
            SerializedWorkspaceLocation::Remote(mut connection) => {
                let app_state = app_state.clone();
                if let RemoteConnectionOptions::Ssh(options) = &mut connection {
                    cx.update(|cx| {
                        RemoteSettings::get_global(cx)
                            .fill_connection_options_from_settings(options)
                    });
                }
                cx.spawn(async move |cx| {
                    open_remote_project(
                        connection,
                        workspace_paths.paths().to_vec(),
                        app_state,
                        open_options,
                        cx,
                    )
                    .await
                    .log_err();
                })
                .detach();
            }
        }
    }

    anyhow::ensure!(!errored, "failed to open a workspace");

    Ok(status)
}

/// How opening local paths went.
struct LocalOpen {
    /// Whether a path failed to open.
    errored: bool,
    /// The exit status a `--wait` client gets: 1 when a waited buffer was aborted, else 0.
    wait_status: i32,
}

#[cfg(test)]
async fn open_local_workspace(
    workspace_paths: Vec<String>,
    diff_paths: Vec<[String; 2]>,
    diff_all: bool,
    open_options: workspace::OpenOptions,
    cwd: Option<PathBuf>,
    responses: &dyn CliResponseSink,
    app_state: &Arc<AppState>,
    cx: &mut AsyncApp,
) -> bool {
    open_local_workspace_with_status(
        workspace_paths,
        diff_paths,
        diff_all,
        open_options,
        cwd,
        responses,
        app_state,
        cx,
    )
    .await
    .errored
}

async fn open_local_workspace_with_status(
    mut workspace_paths: Vec<String>,
    diff_paths: Vec<[String; 2]>,
    diff_all: bool,
    open_options: workspace::OpenOptions,
    cwd: Option<PathBuf>,
    responses: &dyn CliResponseSink,
    app_state: &Arc<AppState>,
    cx: &mut AsyncApp,
) -> LocalOpen {
    let user_provided_paths = !workspace_paths.is_empty();

    // When only diff paths are provided (no regular paths), add the CLI's
    // working directory so the workspace opens with the right context.
    // Note: must use the CLI process's cwd (forwarded via `cli_cwd`), not
    // `std::env::current_dir()`, since the Zed app process's cwd is typically
    // `/` on macOS bundles or the launch dir of an already-running instance.
    if !user_provided_paths
        && !diff_paths.is_empty()
        && let Some(cwd) = cwd
    {
        workspace_paths.push(cwd.to_string_lossy().to_string());
    }

    let paths_with_position =
        derive_paths_with_position(app_state.fs.as_ref(), workspace_paths).await;

    let (workspace, items) = match open_paths_with_positions(
        &paths_with_position,
        &diff_paths,
        diff_all,
        app_state.clone(),
        open_options.clone(),
        cx,
    )
    .await
    {
        Ok(result) => result,
        Err(error) => {
            let paths = paths_with_position
                .iter()
                .map(|p| p.path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            log::error!("failed to open workspace [{paths}]: {error:#}");
            responses
                .send(CliResponse::Stderr {
                    message: format!("error opening [{paths}]: {error:#}"),
                })
                .log_err();
            return LocalOpen {
                errored: true,
                wait_status: 0,
            };
        }
    };

    // With the server on, a wait is on the opened file buffers, which the user finishes or
    // aborts; directories are not waited on.
    let session_wait = open_options.wait
        && cx.update(|cx| {
            bongos_server::Session::global(cx).is_some_and(|session| session.read(cx).is_enabled())
        });
    if session_wait {
        return wait_on_buffers(items, responses, cx).await;
    }

    let mut errored = false;
    let mut item_release_futures = Vec::new();
    let mut subscriptions = Vec::new();
    // If --wait flag is used with no paths, or a directory, then wait until
    // the entire workspace is closed.
    if open_options.wait {
        let mut wait_for_window_close = paths_with_position.is_empty() && diff_paths.is_empty();
        if user_provided_paths {
            for path_with_position in &paths_with_position {
                if app_state.fs.is_dir(&path_with_position.path).await {
                    wait_for_window_close = true;
                    break;
                }
            }
        }

        if wait_for_window_close {
            let (release_tx, release_rx) = oneshot::channel();
            item_release_futures.push(release_rx);
            subscriptions.push(workspace.update(cx, |_, _, cx| {
                cx.on_release(move |_, _| {
                    let _ = release_tx.send(());
                })
            }));
        }
    }

    for item in items {
        match item {
            Some(Ok(item)) => {
                if open_options.wait {
                    let (release_tx, release_rx) = oneshot::channel();
                    item_release_futures.push(release_rx);
                    subscriptions.push(Ok(cx.update(|cx| {
                        item.on_release(
                            cx,
                            Box::new(move |_| {
                                release_tx.send(()).ok();
                            }),
                        )
                    })));
                }
            }
            Some(Err(err)) => {
                log::error!("{err:#}");
                responses
                    .send(CliResponse::Stderr {
                        message: format!("{err:#}"),
                    })
                    .log_err();
                errored = true;
            }
            None => {}
        }
    }

    if open_options.wait {
        let wait = async move {
            let _subscriptions = subscriptions;
            let _ = future::try_join_all(item_release_futures).await;
        }
        .fuse();
        futures::pin_mut!(wait);

        let background = cx.background_executor().clone();
        loop {
            // Repeatedly check if CLI is still open to avoid wasting resources
            // waiting for files or workspaces to close.
            let mut timer = background.timer(Duration::from_secs(1)).fuse();
            futures::select_biased! {
                _ = wait => break,
                _ = timer => {
                    if responses.send(CliResponse::Ping).is_err() {
                        break;
                    }
                }
            }
        }
    }

    LocalOpen {
        errored,
        wait_status: 0,
    }
}

/// Waits, with the server on, until the user finishes, aborts or closes every opened file buffer
/// (an opened item that is not an editor of one buffer is waited on until it closes). Nothing
/// opened, or only directories: returns at once. A client that stops answering pings is let go
/// and its buffers stay open.
async fn wait_on_buffers(
    items: Vec<Option<Result<Box<dyn ItemHandle>>>>,
    responses: &dyn CliResponseSink,
    cx: &mut AsyncApp,
) -> LocalOpen {
    let mut errored = false;
    let mut buffers = Vec::new();
    let mut item_release_futures = Vec::new();
    let mut subscriptions = Vec::new();
    for item in items {
        match item {
            Some(Ok(item)) => {
                let buffer = cx.update(|cx| {
                    item.act_as::<Editor>(cx)
                        .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
                });
                match buffer {
                    Some(buffer) => buffers.push(buffer),
                    None => {
                        let (release_tx, release_rx) = oneshot::channel();
                        item_release_futures.push(release_rx);
                        subscriptions.push(cx.update(|cx| {
                            item.on_release(
                                cx,
                                Box::new(move |_| {
                                    release_tx.send(()).ok();
                                }),
                            )
                        }));
                    }
                }
            }
            Some(Err(err)) => {
                log::error!("{err:#}");
                responses
                    .send(CliResponse::Stderr {
                        message: format!("{err:#}"),
                    })
                    .log_err();
                errored = true;
            }
            None => {}
        }
    }

    if buffers.is_empty() && item_release_futures.is_empty() {
        return LocalOpen {
            errored,
            wait_status: 0,
        };
    }

    let (waiter, outcome) = cx.update(|cx| bongos_server::WaitRegistry::register(buffers, cx));
    let wait = async move {
        let _subscriptions = subscriptions;
        let outcome = outcome.await;
        let _ = future::try_join_all(item_release_futures).await;
        outcome
    }
    .fuse();
    futures::pin_mut!(wait);

    let background = cx.background_executor().clone();
    let outcome = loop {
        let mut timer = background.timer(Duration::from_secs(1)).fuse();
        futures::select_biased! {
            outcome = wait => break outcome.ok(),
            _ = timer => {
                if responses.send(CliResponse::Ping).is_err() {
                    break None;
                }
            }
        }
    };
    let wait_status = match outcome {
        Some(outcome) => outcome.exit_code(),
        None => {
            // The client is gone (or the waiter was dropped): nobody to answer.
            cx.update(|cx| bongos_server::WaitRegistry::drop_waiter(waiter, cx));
            1
        }
    };
    LocalOpen {
        errored,
        wait_status,
    }
}

pub async fn derive_paths_with_position(
    fs: &dyn Fs,
    path_strings: impl IntoIterator<Item = impl AsRef<str>>,
) -> Vec<PathWithPosition> {
    let path_strings: Vec<_> = path_strings.into_iter().collect();
    let mut result = Vec::with_capacity(path_strings.len());
    for path_str in path_strings {
        let original_path = Path::new(path_str.as_ref());
        let mut parsed = PathWithPosition::parse_str(path_str.as_ref());

        // If the unparsed path string actually points to an existing file or directory, use it
        // instead of parsing out the line/col number. This matters for paths whose final
        // component looks like a position suffix, e.g. a folder named `Test (3)` would
        // otherwise be parsed as `Test ` at row 3.
        // Colon : is not valid in NTFS file names, so skip this logic if colon on windows.
        let has_colon = original_path
            .file_name()
            .and_then(|name| name.to_str())
            .is_none_or(|name| name.contains(':'));

        if (!has_colon || !cfg!(windows))
            && parsed.row.is_some()
            && parsed.path != original_path
            && (fs.is_file(original_path).await || fs.is_dir(original_path).await)
        {
            parsed = PathWithPosition::from_path(original_path.to_path_buf());
        }

        if let Ok(canonicalized) = fs.canonicalize(&parsed.path).await {
            parsed.path = canonicalized;
        }

        result.push(parsed);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zed::{open_listener::open_local_workspace, tests::init_test};
    use cli::CliResponse;
    use editor::Editor;
    use futures::poll;
    use gpui::{AppContext as _, BorrowAppContext as _, TestAppContext};
    use language::LineEnding;
    use remote::SshConnectionOptions;
    use rope::Rope;
    use serde_json::json;
    use std::{sync::Arc, task::Poll};
    use util::path;
    use workspace::{AppState, MultiWorkspace};

    struct DiscardResponseSink;

    impl CliResponseSink for DiscardResponseSink {
        fn send(&self, _response: CliResponse) -> anyhow::Result<()> {
            Ok(())
        }
    }

    struct SyncResponseSender(std::sync::mpsc::Sender<CliResponse>);

    impl CliResponseSink for SyncResponseSender {
        fn send(&self, response: CliResponse) -> anyhow::Result<()> {
            self.0
                .send(response)
                .map_err(|error| anyhow::anyhow!("{error}"))
        }
    }

    fn assert_ssh_parse(
        cx: &mut TestAppContext,
        input: &str,
        expected_url: Option<&str>,
        host: &str,
        username: Option<&str>,
        port: Option<u16>,
        path: &str,
    ) {
        if let Some(expected_url) = expected_url {
            assert_eq!(parse_ssh_url(input).unwrap().as_str(), expected_url);
        }

        let request = cx.update(|cx| {
            let rq = RawOpenRequest {
                urls: vec![input.into()],
                ..Default::default()
            };
            OpenRequest::parse(rq, cx).unwrap()
        });
        assert_eq!(
            request.remote_connection.unwrap(),
            RemoteConnectionOptions::Ssh(SshConnectionOptions {
                host: host.into(),
                username: username.map(str::to_string),
                port,
                ..Default::default()
            })
        );
        assert_eq!(request.open_paths, vec![path]);
    }

    #[gpui::test]
    fn test_parse_ssh_urls(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);
        let cases = [
            ("ssh://me@host:/", None, "host", Some("me"), None, "/"),
            (
                "ssh://me@host:~/code",
                None,
                "host",
                Some("me"),
                None,
                "/~/code",
            ),
            (
                "ssh://me@host:22/tmp",
                None,
                "host",
                Some("me"),
                Some(22),
                "/tmp",
            ),
            (
                "ssh://user@domain.tld@host:22/tmp",
                None,
                "host",
                Some("user@domain.tld"),
                Some(22),
                "/tmp",
            ),
            (
                "ssh://domain\\user@host/dir",
                Some("ssh://domain%5Cuser@host/dir"),
                "host",
                Some("domain\\user"),
                None,
                "/dir",
            ),
            (
                r"ssh://domain\\user@localhost/project",
                Some("ssh://domain%5C%5Cuser@localhost/project"),
                "localhost",
                Some(r"domain\\user"),
                None,
                "/project",
            ),
        ];

        for (input, expected_url, host, username, port, path) in cases {
            assert_ssh_parse(cx, input, expected_url, host, username, port, path);
        }
    }

    #[gpui::test]
    async fn test_derive_paths_with_position_directory_with_position_like_name(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        let fs = app_state.fs.as_fake();

        // A folder whose name ends in `(N)` or `(row,col)` would otherwise be parsed as a
        // path with a row/column suffix (e.g. the MSVC-style `file.c(22)`), truncating the name.
        fs.insert_tree(
            path!("/root"),
            json!({
                "TEST (1)": {},
                "Project (2,3)": {},
                "test 123": {},
            }),
        )
        .await;

        let inputs = vec![
            path!("/root/TEST (1)").to_string(),
            path!("/root/Project (2,3)").to_string(),
            path!("/root/test 123").to_string(),
        ];
        let result = derive_paths_with_position(fs.as_ref(), inputs).await;

        let paths: Vec<_> = result
            .iter()
            .map(|p| (p.path.to_string_lossy().to_string(), p.row, p.column))
            .collect();
        assert_eq!(
            paths,
            vec![
                (path!("/root/TEST (1)").to_string(), None, None),
                (path!("/root/Project (2,3)").to_string(), None, None),
                (path!("/root/test 123").to_string(), None, None),
            ]
        );
    }

    // Test file with colon (`:`) in the name on non-Windows platforms,
    // as it is valid for file names on Unix-like systems.
    #[cfg(not(target_os = "windows"))]
    #[gpui::test]
    async fn test_derive_paths_with_position_colon_in_name_reverts_on_unix(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        let fs = app_state.fs.as_fake();

        fs.insert_tree(path!("/root"), json!({ "test.txt:10": "" }))
            .await;

        let result =
            derive_paths_with_position(fs.as_ref(), vec![path!("/root/test.txt:10").to_string()])
                .await;

        let paths: Vec<_> = result
            .iter()
            .map(|p| (p.path.to_string_lossy().to_string(), p.row, p.column))
            .collect();
        assert_eq!(
            paths,
            vec![(path!("/root/test.txt:10").to_string(), None, None)]
        );
    }

    // On Windows `:` is used to delimit NTFS alternate data streams,
    // `notes.txt:10` should be parsed as `notes.txt` at row 10
    #[cfg(target_os = "windows")]
    #[gpui::test]
    async fn test_derive_paths_with_position_colon_in_name_parsed_as_position_on_windows(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        let fs = app_state.fs.as_fake();

        fs.insert_tree(path!("/root"), json!({ "test.txt": "" }))
            .await;

        let result =
            derive_paths_with_position(fs.as_ref(), vec![path!("/root/test.txt:10").to_string()])
                .await;

        let paths: Vec<_> = result
            .iter()
            .map(|p| (p.path.to_string_lossy().to_string(), p.row, p.column))
            .collect();
        assert_eq!(
            paths,
            vec![(path!("/root/test.txt").to_string(), Some(10), None)]
        );
    }

    #[gpui::test]
    fn test_parse_ssh_url_preserves_open_behavior(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec!["ssh://me@host:/".into()],
                    open_behavior: Some(cli::OpenBehavior::AlwaysNew),
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        assert_eq!(request.open_behavior, Some(cli::OpenBehavior::AlwaysNew));
    }

    #[gpui::test]
    fn test_reject_ssh_urls(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        for input in [
            "ssh://me@localhost:code/vibes/mine-bot",
            "ssh://me@localhost:2222:~/project",
            "ssh://me@[2001:db8::1]:~/project",
        ] {
            let result = cx.update(|cx| {
                OpenRequest::parse(
                    RawOpenRequest {
                        urls: vec![input.into()],
                        ..Default::default()
                    },
                    cx,
                )
            });
            assert!(result.is_err(), "{input} should be rejected");
        }
    }

    #[gpui::test]
    fn test_open_options_for_behavior_always_new(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);
        let options = cx.update(|cx| {
            open_options_for_behavior(
                cli::OpenBehavior::AlwaysNew,
                &SerializedWorkspaceLocation::Local,
                cx,
            )
        });
        assert_eq!(
            options.workspace_matching,
            workspace::WorkspaceMatching::None
        );
        assert!(!options.add_dirs_to_sidebar);
        assert!(options.requesting_window.is_none());
    }

    #[gpui::test]
    fn test_parse_agent_url(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec!["bongos://agent".into()],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::AgentPanel {
                external_source_prompt,
            }) => {
                assert_eq!(external_source_prompt, None);
            }
            _ => panic!("Expected AgentPanel kind"),
        }
    }

    #[gpui::test]
    fn test_parse_skill_install_url(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let content =
            "---\nname: my-skill\ndescription: Does a thing.\n---\n\nDo the thing.\n".to_string();
        let link = agent_skills::encode_skill_share_link(&content);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec![link],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::InstallSkill {
                content: parsed_content,
            }) => {
                assert_eq!(parsed_content, content);
            }
            _ => panic!("Expected InstallSkill kind"),
        }
    }

    #[gpui::test]
    fn test_parse_malformed_skill_install_url_errors(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let result = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec!["bongos://skill?data=!!!notbase64".into()],
                    ..Default::default()
                },
                cx,
            )
        });

        assert!(result.is_err());
    }

    fn agent_url_with_prompt(prompt: &str) -> String {
        let mut serializer = url::form_urlencoded::Serializer::new("bongos://agent?".to_string());
        serializer.append_pair("prompt", prompt);
        serializer.finish()
    }

    #[gpui::test]
    fn test_parse_agent_url_with_prompt(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);
        let prompt = "Write me a script\nThanks";

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec![agent_url_with_prompt(prompt)],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::AgentPanel {
                external_source_prompt,
            }) => {
                assert_eq!(
                    external_source_prompt
                        .as_ref()
                        .map(ExternalSourcePrompt::as_str),
                    Some("Write me a script\nThanks")
                );
            }
            _ => panic!("Expected AgentPanel kind"),
        }
    }

    #[gpui::test]
    fn test_parse_agent_url_with_trailing_slash(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec!["bongos://agent/?prompt=hello".into()],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::AgentPanel {
                external_source_prompt,
            }) => {
                assert_eq!(
                    external_source_prompt
                        .as_ref()
                        .map(ExternalSourcePrompt::as_str),
                    Some("hello")
                );
            }
            _ => panic!("Expected AgentPanel kind"),
        }
    }

    #[gpui::test]
    fn test_parse_focus_app_url(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        for url in ["bongos://", "bongos://open", "bongos://open/"] {
            let request = cx.update(|cx| {
                OpenRequest::parse(
                    RawOpenRequest {
                        urls: vec![url.into()],
                        ..Default::default()
                    },
                    cx,
                )
                .unwrap()
            });
            assert!(
                matches!(request.kind, Some(OpenRequestKind::FocusApp)),
                "expected FocusApp for {url}, got {:?}",
                request.kind
            );
            assert!(
                request.is_focus_app_only(),
                "expected is_focus_app_only for {url}"
            );
        }
    }

    #[gpui::test]
    fn test_parse_agent_url_with_empty_prompt(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec![agent_url_with_prompt("")],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::AgentPanel {
                external_source_prompt,
            }) => {
                assert_eq!(external_source_prompt, None);
            }
            _ => panic!("Expected AgentPanel kind"),
        }
    }

    #[gpui::test]
    fn test_parse_git_commit_url(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        // Test basic git commit URL
        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec!["bongos://git/commit/abc123?repo=path/to/repo".into()],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind.unwrap() {
            OpenRequestKind::GitCommit { sha } => {
                assert_eq!(sha, "abc123");
            }
            _ => panic!("expected GitCommit variant"),
        }
        // Verify path was added to open_paths for workspace routing
        assert_eq!(request.open_paths, vec!["path/to/repo"]);

        // Test with URL encoded path
        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec!["bongos://git/commit/def456?repo=path%20with%20spaces".into()],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind.unwrap() {
            OpenRequestKind::GitCommit { sha } => {
                assert_eq!(sha, "def456");
            }
            _ => panic!("expected GitCommit variant"),
        }
        assert_eq!(request.open_paths, vec!["path with spaces"]);

        // Test with empty path
        cx.update(|cx| {
            assert!(
                OpenRequest::parse(
                    RawOpenRequest {
                        urls: vec!["bongos://git/commit/abc123?repo=".into()],
                        ..Default::default()
                    },
                    cx,
                )
                .unwrap_err()
                .to_string()
                .contains("missing repo")
            );
        });

        // Test error case: missing SHA
        let result = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec!["bongos://git/commit/abc123?foo=bar".into()],
                    ..Default::default()
                },
                cx,
            )
        });
        assert!(result.is_err());
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("missing repo query parameter")
        );
    }

    #[gpui::test]
    async fn test_open_workspace_with_directory(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/root"),
                json!({
                    "dir1": {
                        "file1.txt": "content1",
                        "file2.txt": "content2",
                    },
                }),
            )
            .await;

        assert_eq!(cx.windows().len(), 0);

        // First open the workspace directory
        open_workspace_file(path!("/root/dir1"), <_>::default(), app_state.clone(), cx).await;

        assert_eq!(cx.windows().len(), 1);
        let multi_workspace = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
        multi_workspace
            .update(cx, |multi_workspace, _, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    assert!(workspace.active_item_as::<Editor>(cx).is_none())
                });
            })
            .unwrap();

        // Now open a file inside that workspace
        open_workspace_file(
            path!("/root/dir1/file1.txt"),
            <_>::default(),
            app_state.clone(),
            cx,
        )
        .await;

        assert_eq!(cx.windows().len(), 1);
        multi_workspace
            .update(cx, |multi_workspace, _, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    assert!(workspace.active_item_as::<Editor>(cx).is_some());
                });
            })
            .unwrap();

        // Opening a file inside the existing worktree with -n creates a new window.
        open_workspace_file(
            path!("/root/dir1/file1.txt"),
            workspace::OpenOptions {
                workspace_matching: workspace::WorkspaceMatching::None,
                ..Default::default()
            },
            app_state.clone(),
            cx,
        )
        .await;

        assert_eq!(cx.windows().len(), 2);
    }

    #[gpui::test]
    async fn test_wait_with_directory_waits_for_window_close(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        // With the server on (the default) a wait on only a directory returns at once.
        set_server_enabled(false, cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/root"),
                json!({
                    "dir1": {
                        "file1.txt": "content1",
                    },
                }),
            )
            .await;

        let response_sink = DiscardResponseSink;
        let workspace_paths = vec![path!("/root/dir1").to_owned()];

        let (done_tx, mut done_rx) = futures::channel::oneshot::channel();
        cx.spawn({
            let app_state = app_state.clone();
            move |mut cx| async move {
                let errored = open_local_workspace(
                    workspace_paths,
                    vec![],
                    false,
                    workspace::OpenOptions {
                        wait: true,
                        ..Default::default()
                    },
                    None,
                    &response_sink,
                    &app_state,
                    &mut cx,
                )
                .await;
                let _ = done_tx.send(errored);
            }
        })
        .detach();

        cx.background_executor.run_until_parked();
        assert_eq!(cx.windows().len(), 1);
        assert!(matches!(poll!(&mut done_rx), Poll::Pending));

        let window = cx.windows()[0];
        cx.update_window(window, |_, window, _| window.remove_window())
            .unwrap();
        cx.background_executor.run_until_parked();

        let errored = done_rx.await.unwrap();
        assert!(!errored);
    }

    /// A client that answers everything but pings: it went away while waiting.
    struct GoneClientSink;

    impl CliResponseSink for GoneClientSink {
        fn send(&self, response: CliResponse) -> anyhow::Result<()> {
            match response {
                CliResponse::Ping => Err(anyhow::anyhow!("the client is gone")),
                _ => Ok(()),
            }
        }
    }

    fn enable_server(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.server.get_or_insert_default().enabled = Some(true);
                });
            });
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn test_server_wait_on_only_a_directory_returns_at_once(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        enable_server(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/root"),
                json!({ "dir1": { "file1.txt": "content1" } }),
            )
            .await;

        let opened = cx
            .spawn({
                let app_state = app_state.clone();
                move |mut cx| async move {
                    open_local_workspace_with_status(
                        vec![path!("/root/dir1").to_owned()],
                        vec![],
                        false,
                        workspace::OpenOptions {
                            wait: true,
                            ..Default::default()
                        },
                        None,
                        &DiscardResponseSink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        assert!(!opened.errored);
        assert_eq!(opened.wait_status, 0);
        assert_eq!(cx.windows().len(), 1, "the window stays open");
        assert_eq!(
            cx.update(|cx| bongos_server::WaitRegistry::waiter_count(cx)),
            0
        );
    }

    #[gpui::test]
    async fn test_server_wait_gone_client_drops_its_waiter_and_the_buffer_stays(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        enable_server(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/root"), json!({ "a.txt": "alpha" }))
            .await;

        let (done_tx, mut done_rx) = futures::channel::oneshot::channel();
        cx.spawn({
            let app_state = app_state.clone();
            move |mut cx| async move {
                let opened = open_local_workspace_with_status(
                    vec![path!("/root/a.txt").to_owned()],
                    vec![],
                    false,
                    workspace::OpenOptions {
                        wait: true,
                        ..Default::default()
                    },
                    None,
                    &GoneClientSink,
                    &app_state,
                    &mut cx,
                )
                .await;
                let _ = done_tx.send(opened.errored);
            }
        })
        .detach();
        cx.run_until_parked();
        assert!(matches!(poll!(&mut done_rx), Poll::Pending));
        assert_eq!(
            cx.update(|cx| bongos_server::WaitRegistry::waiter_count(cx)),
            1
        );

        let window = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
        let editor = window
            .read_with(cx, |multi_workspace, cx| {
                multi_workspace
                    .workspace()
                    .read(cx)
                    .active_item_as::<Editor>(cx)
            })
            .unwrap()
            .expect("the file opened in an editor");
        let buffer = editor
            .read_with(cx, |editor, cx| editor.buffer().read(cx).as_singleton())
            .unwrap();
        let waited = |editor: &gpui::Entity<Editor>, cx: &mut TestAppContext| {
            editor.read_with(cx, |editor, _| {
                editor.addon::<bongos_server::WaitBuffer>().is_some()
            })
        };
        assert!(waited(&editor, cx));

        // A second client waits on the same buffer.
        let (other, _other_outcome) =
            cx.update(|cx| bongos_server::WaitRegistry::register(vec![buffer.clone()], cx));

        // The next ping fails: the first client's waiter goes, the second still holds the buffer.
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let errored = done_rx.await.unwrap();
        assert!(!errored);
        assert_eq!(
            cx.update(|cx| bongos_server::WaitRegistry::waiter_count(cx)),
            1
        );
        assert!(waited(&editor, cx));

        // The second goes as well: the buffer stays open and loses the addon.
        cx.update(|cx| bongos_server::WaitRegistry::drop_waiter(other, cx));
        cx.run_until_parked();
        assert_eq!(
            cx.update(|cx| bongos_server::WaitRegistry::waiter_count(cx)),
            0
        );
        assert_eq!(
            cx.update(|cx| bongos_server::WaitRegistry::buffer_count(cx)),
            0
        );
        assert!(!waited(&editor, cx));
        let open = window
            .read_with(cx, |multi_workspace, cx| {
                multi_workspace.workspace().read(cx).items(cx).count()
            })
            .unwrap();
        assert_eq!(open, 1, "the buffer stays open");
    }

    #[gpui::test]
    async fn test_open_workspace_with_nonexistent_files(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/root"), json!({}))
            .await;

        assert_eq!(cx.windows().len(), 0);

        // Test case 1: Open a single file that does not exist yet
        open_workspace_file(
            path!("/root/file5.txt"),
            <_>::default(),
            app_state.clone(),
            cx,
        )
        .await;

        assert_eq!(cx.windows().len(), 1);
        let multi_workspace_1 = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
        multi_workspace_1
            .update(cx, |multi_workspace, _, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    assert!(workspace.active_item_as::<Editor>(cx).is_some())
                });
            })
            .unwrap();

        // Test case 2: Open a single file that does not exist yet,
        // but tell Zed to add it to the current workspace
        open_workspace_file(
            path!("/root/file6.txt"),
            workspace::OpenOptions {
                workspace_matching: workspace::WorkspaceMatching::MatchSubdirectory,
                ..Default::default()
            },
            app_state.clone(),
            cx,
        )
        .await;

        assert_eq!(cx.windows().len(), 1);
        multi_workspace_1
            .update(cx, |multi_workspace, _, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    let items = workspace.items(cx).collect::<Vec<_>>();
                    assert_eq!(items.len(), 2, "Workspace should have two items");
                });
            })
            .unwrap();

        // Test case 3: Open a single file that does not exist yet,
        // but tell Zed to NOT add it to the current workspace
        open_workspace_file(
            path!("/root/file7.txt"),
            workspace::OpenOptions {
                workspace_matching: workspace::WorkspaceMatching::None,
                ..Default::default()
            },
            app_state.clone(),
            cx,
        )
        .await;

        assert_eq!(cx.windows().len(), 2);
        let multi_workspace_2 = cx.windows()[1].downcast::<MultiWorkspace>().unwrap();
        multi_workspace_2
            .update(cx, |multi_workspace, _, cx| {
                multi_workspace.workspace().update(cx, |workspace, cx| {
                    let items = workspace.items(cx).collect::<Vec<_>>();
                    assert_eq!(items.len(), 1, "Workspace should have two items");
                });
            })
            .unwrap();
    }

    async fn open_workspace_file(
        path: &str,
        open_options: workspace::OpenOptions,
        app_state: Arc<AppState>,
        cx: &TestAppContext,
    ) {
        let response_sink = DiscardResponseSink;

        let workspace_paths = vec![path.to_owned()];

        let errored = cx
            .spawn(|mut cx| async move {
                open_local_workspace(
                    workspace_paths,
                    vec![],
                    false,
                    open_options,
                    None,
                    &response_sink,
                    &app_state,
                    &mut cx,
                )
                .await
            })
            .await;

        assert!(!errored);
    }

    #[gpui::test]
    async fn test_reuse_flag_functionality(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        let root_dir = if cfg!(windows) { "C:\\root" } else { "/root" };
        let file1_path = if cfg!(windows) {
            "C:\\root\\file1.txt"
        } else {
            "/root/file1.txt"
        };
        let file2_path = if cfg!(windows) {
            "C:\\root\\file2.txt"
        } else {
            "/root/file2.txt"
        };

        app_state.fs.create_dir(Path::new(root_dir)).await.unwrap();
        app_state
            .fs
            .create_file(Path::new(file1_path), Default::default())
            .await
            .unwrap();
        app_state
            .fs
            .save(
                Path::new(file1_path),
                &Rope::from("content1"),
                LineEnding::Unix,
            )
            .await
            .unwrap();
        app_state
            .fs
            .create_file(Path::new(file2_path), Default::default())
            .await
            .unwrap();
        app_state
            .fs
            .save(
                Path::new(file2_path),
                &Rope::from("content2"),
                LineEnding::Unix,
            )
            .await
            .unwrap();

        // First, open a workspace normally
        let response_sink = DiscardResponseSink;
        let workspace_paths = vec![file1_path.to_string()];

        let _errored = cx
            .spawn({
                let app_state = app_state.clone();
                |mut cx| async move {
                    open_local_workspace(
                        workspace_paths,
                        vec![],
                        false,
                        workspace::OpenOptions::default(),
                        None,
                        &response_sink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        // Now test the reuse functionality - should replace the existing workspace
        let workspace_paths_reuse = vec![file1_path.to_string()];
        let paths: Vec<PathBuf> = workspace_paths_reuse.iter().map(PathBuf::from).collect();
        let window_to_replace = workspace::find_existing_workspace(
            &paths,
            &workspace::OpenOptions::default(),
            &workspace::SerializedWorkspaceLocation::Local,
            &mut cx.to_async(),
        )
        .await
        .0
        .unwrap()
        .0;

        let errored_reuse = cx
            .spawn({
                let app_state = app_state.clone();
                |mut cx| async move {
                    let response_sink = DiscardResponseSink;
                    open_local_workspace(
                        workspace_paths_reuse,
                        vec![],
                        false,
                        workspace::OpenOptions {
                            requesting_window: Some(window_to_replace),
                            ..Default::default()
                        },
                        None,
                        &response_sink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        assert!(!errored_reuse);
    }

    #[gpui::test]
    fn test_parse_git_clone_url(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec![
                        "bongos://git/clone/?repo=https://github.com/zed-industries/zed.git".into(),
                    ],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::GitClone { repo_url }) => {
                assert_eq!(repo_url, "https://github.com/zed-industries/zed.git");
            }
            _ => panic!("Expected GitClone kind"),
        }
    }

    #[gpui::test]
    fn test_parse_git_clone_url_without_slash(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec![
                        "bongos://git/clone?repo=https://github.com/zed-industries/zed.git".into(),
                    ],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::GitClone { repo_url }) => {
                assert_eq!(repo_url, "https://github.com/zed-industries/zed.git");
            }
            _ => panic!("Expected GitClone kind"),
        }
    }

    #[gpui::test]
    fn test_parse_git_clone_url_with_encoding(cx: &mut TestAppContext) {
        let _app_state = init_test(cx);

        let request = cx.update(|cx| {
            OpenRequest::parse(
                RawOpenRequest {
                    urls: vec![
                        "bongos://git/clone/?repo=https%3A%2F%2Fgithub.com%2Fzed-industries%2Fzed.git"
                            .into(),
                    ],
                    ..Default::default()
                },
                cx,
            )
            .unwrap()
        });

        match request.kind {
            Some(OpenRequestKind::GitClone { repo_url }) => {
                assert_eq!(repo_url, "https://github.com/zed-industries/zed.git");
            }
            _ => panic!("Expected GitClone kind"),
        }
    }

    #[gpui::test]
    async fn test_add_flag_prefers_focused_window(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        let root_dir = if cfg!(windows) { "C:\\root" } else { "/root" };
        let file1_path = if cfg!(windows) {
            "C:\\root\\file1.txt"
        } else {
            "/root/file1.txt"
        };
        let file2_path = if cfg!(windows) {
            "C:\\root\\file2.txt"
        } else {
            "/root/file2.txt"
        };

        app_state.fs.create_dir(Path::new(root_dir)).await.unwrap();
        app_state
            .fs
            .create_file(Path::new(file1_path), Default::default())
            .await
            .unwrap();
        app_state
            .fs
            .save(
                Path::new(file1_path),
                &Rope::from("content1"),
                LineEnding::Unix,
            )
            .await
            .unwrap();
        app_state
            .fs
            .create_file(Path::new(file2_path), Default::default())
            .await
            .unwrap();
        app_state
            .fs
            .save(
                Path::new(file2_path),
                &Rope::from("content2"),
                LineEnding::Unix,
            )
            .await
            .unwrap();

        // Open first workspace
        let workspace_paths_1 = vec![file1_path.to_string()];
        let _errored = cx
            .spawn({
                let app_state = app_state.clone();
                |mut cx| async move {
                    let response_sink = DiscardResponseSink;
                    open_local_workspace(
                        workspace_paths_1,
                        Vec::new(),
                        false,
                        workspace::OpenOptions::default(),
                        None,
                        &response_sink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        assert_eq!(cx.windows().len(), 1);
        let multi_workspace_1 = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();

        // Open second workspace in a new window
        let workspace_paths_2 = vec![file2_path.to_string()];
        let _errored = cx
            .spawn({
                let app_state = app_state.clone();
                |mut cx| async move {
                    let response_sink = DiscardResponseSink;
                    open_local_workspace(
                        workspace_paths_2,
                        Vec::new(),
                        false,
                        workspace::OpenOptions {
                            workspace_matching: workspace::WorkspaceMatching::None, // Force new window
                            ..Default::default()
                        },
                        None,
                        &response_sink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        assert_eq!(cx.windows().len(), 2);
        let multi_workspace_2 = cx.windows()[1].downcast::<MultiWorkspace>().unwrap();

        // Focus window2
        multi_workspace_2
            .update(cx, |_, window, _| {
                window.activate_window();
            })
            .unwrap();

        // Now use --add flag (open_behavior = OpenBehavior::Add) to add a new file
        // It should open in the focused window (window2), not an arbitrary window
        let new_file_path = if cfg!(windows) {
            "C:\\root\\new_file.txt"
        } else {
            "/root/new_file.txt"
        };
        app_state
            .fs
            .create_file(Path::new(new_file_path), Default::default())
            .await
            .unwrap();

        let workspace_paths_add = vec![new_file_path.to_string()];
        let _errored = cx
            .spawn({
                let app_state = app_state.clone();
                |mut cx| async move {
                    let response_sink = DiscardResponseSink;
                    open_local_workspace(
                        workspace_paths_add,
                        Vec::new(),
                        false,
                        workspace::OpenOptions {
                            workspace_matching: workspace::WorkspaceMatching::MatchSubdirectory, // --add flag
                            ..Default::default()
                        },
                        None,
                        &response_sink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        // Should still have 2 windows (file added to existing focused window)
        assert_eq!(cx.windows().len(), 2);

        // Verify the file was added to window2 (the focused one)
        multi_workspace_2
            .update(cx, |workspace, _, cx| {
                let items = workspace.workspace().read(cx).items(cx).collect::<Vec<_>>();
                // Should have 2 items now (file2.txt and new_file.txt)
                assert_eq!(items.len(), 2, "Focused window should have 2 items");
            })
            .unwrap();

        // Verify window1 still has only 1 item
        multi_workspace_1
            .update(cx, |workspace, _, cx| {
                let items = workspace.workspace().read(cx).items(cx).collect::<Vec<_>>();
                assert_eq!(items.len(), 1, "Other window should still have 1 item");
            })
            .unwrap();
    }

    #[gpui::test]
    async fn test_dev_container_flag_opens_modal(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        cx.update(|cx| recent_projects::init(cx));

        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/project"),
                json!({
                    ".devcontainer": {
                        "devcontainer.json": "{}"
                    },
                    "src": {
                        "main.rs": "fn main() {}"
                    }
                }),
            )
            .await;

        let errored = cx
            .spawn({
                let app_state = app_state.clone();
                |mut cx| async move {
                    let response_sink = DiscardResponseSink;
                    open_local_workspace(
                        vec![path!("/project").to_owned()],
                        vec![],
                        false,
                        workspace::OpenOptions {
                            open_in_dev_container: true,
                            ..Default::default()
                        },
                        None,
                        &response_sink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        assert!(!errored);
        cx.run_until_parked();

        let multi_workspace = cx.update(|cx| cx.windows()[0].downcast::<MultiWorkspace>().unwrap());
        multi_workspace
            .update(cx, |multi_workspace, _, cx| {
                let flag = multi_workspace.workspace().read(cx).open_in_dev_container();
                assert!(
                    !flag,
                    "open_in_dev_container flag should be consumed by suggest_on_worktree_updated"
                );
            })
            .unwrap();
    }

    #[gpui::test]
    async fn test_dev_container_flag_cleared_without_config(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        cx.update(|cx| recent_projects::init(cx));

        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/project"),
                json!({
                    "src": {
                        "main.rs": "fn main() {}"
                    }
                }),
            )
            .await;

        let errored = cx
            .spawn({
                let app_state = app_state.clone();
                |mut cx| async move {
                    let response_sink = DiscardResponseSink;
                    open_local_workspace(
                        vec![path!("/project").to_owned()],
                        vec![],
                        false,
                        workspace::OpenOptions {
                            open_in_dev_container: true,
                            ..Default::default()
                        },
                        None,
                        &response_sink,
                        &app_state,
                        &mut cx,
                    )
                    .await
                }
            })
            .await;

        assert!(!errored);

        // Let any pending worktree scan events and updates settle.
        cx.run_until_parked();

        // With no .devcontainer config, the flag should be cleared once the
        // worktree scan completes, rather than persisting on the workspace.
        let multi_workspace = cx.update(|cx| cx.windows()[0].downcast::<MultiWorkspace>().unwrap());
        multi_workspace
            .update(cx, |multi_workspace, _, cx| {
                let flag = multi_workspace
                    .workspace()
                    .read(cx)
                    .open_in_dev_container();
                assert!(
                    !flag,
                    "open_in_dev_container flag should be cleared when no devcontainer config exists"
                );
            })
            .unwrap();
    }

    fn make_cli_open_request(paths: Vec<String>, open_behavior: cli::OpenBehavior) -> CliRequest {
        CliRequest::Open {
            paths,
            urls: vec![],
            diff_paths: vec![],
            diff_all: false,
            wsl: None,
            wait: false,
            open_behavior,
            env: None,
            user_data_dir: None,
            dev_container: false,
            cwd: None,
            new_window: false,
        }
    }

    fn make_cli_url_open_request(
        urls: Vec<String>,
        open_behavior: cli::OpenBehavior,
    ) -> CliRequest {
        CliRequest::Open {
            paths: vec![],
            urls,
            diff_paths: vec![],
            diff_all: false,
            wsl: None,
            wait: false,
            open_behavior,
            env: None,
            user_data_dir: None,
            dev_container: false,
            cwd: None,
            new_window: false,
        }
    }

    /// Runs the real [`cli::run_cli_response_loop`] on an OS thread against
    /// the Zed-side `handle_cli_connection` on the GPUI foreground executor,
    /// using `allow_parking` so the test scheduler tolerates cross-thread
    /// wakeups.
    ///
    /// Returns `(exit_status, prompt_was_shown)`.
    fn run_cli_with_zed_handler(
        cx: &mut TestAppContext,
        app_state: Arc<AppState>,
        open_request: CliRequest,
        prompt_response: Option<cli::CliBehaviorSetting>,
    ) -> (i32, bool) {
        cx.executor().allow_parking();

        let (request_tx, request_rx) = mpsc::unbounded::<CliRequest>();
        let (response_tx, response_rx) = std::sync::mpsc::channel::<CliResponse>();
        let response_sink: Box<dyn CliResponseSink> = Box::new(SyncResponseSender(response_tx));

        cx.spawn(|mut cx| async move {
            handle_cli_connection((request_rx, response_sink), app_state, &mut cx).await;
        })
        .detach();

        let prompt_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let prompt_called_for_thread = prompt_called.clone();

        let cli_thread = std::thread::spawn(move || -> anyhow::Result<i32> {
            request_tx
                .unbounded_send(open_request)
                .map_err(|error| anyhow::anyhow!("{error}"))?;

            while let Ok(response) = response_rx.recv() {
                match response {
                    CliResponse::Ping => {}
                    CliResponse::Stdout { .. }
                    | CliResponse::Stderr { .. }
                    | CliResponse::Status { .. }
                    | CliResponse::QuitBlockers(_) => {}
                    CliResponse::Exit { status } => return Ok(status),
                    CliResponse::PromptOpenBehavior => {
                        prompt_called_for_thread.store(true, std::sync::atomic::Ordering::SeqCst);
                        let behavior =
                            prompt_response.unwrap_or(cli::CliBehaviorSetting::ExistingWindow);
                        request_tx
                            .unbounded_send(CliRequest::SetOpenBehavior { behavior })
                            .map_err(|error| anyhow::anyhow!("{error}"))?;
                    }
                }
            }

            anyhow::bail!("CLI response channel closed without Exit")
        });

        while !cli_thread.is_finished() {
            cx.run_until_parked();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }

        let exit_status = cli_thread.join().unwrap().expect("CLI loop failed");
        let prompt_shown = prompt_called.load(std::sync::atomic::Ordering::SeqCst);

        // Flush any remaining async work (e.g. settings file writes).
        cx.run_until_parked();

        (exit_status, prompt_shown)
    }

    #[gpui::test]
    async fn test_e2e_no_flags_no_windows_no_prompt(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project"), json!({ "file.txt": "content" }))
            .await;

        assert_eq!(cx.windows().len(), 0);

        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state,
            make_cli_open_request(
                vec![path!("/project/file.txt").to_string()],
                cli::OpenBehavior::Default,
            ),
            None,
        );

        assert_eq!(status, 0);
        assert!(
            !prompt_shown,
            "no prompt should be shown when no windows exist"
        );
        assert_eq!(cx.windows().len(), 1);
    }

    #[gpui::test]
    async fn test_e2e_prompt_user_picks_existing_window(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project_a"), json!({ "file.txt": "content" }))
            .await;
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project_b"), json!({ "file.txt": "content" }))
            .await;

        // Create an existing window so the prompt triggers
        open_workspace_file(
            path!("/project_a"),
            Default::default(),
            app_state.clone(),
            cx,
        )
        .await;
        assert_eq!(cx.windows().len(), 1);

        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state.clone(),
            make_cli_open_request(
                vec![path!("/project_b").to_string()],
                cli::OpenBehavior::Default,
            ),
            Some(cli::CliBehaviorSetting::ExistingWindow),
        );

        assert_eq!(status, 0);
        assert!(prompt_shown, "prompt should be shown");
        assert_eq!(cx.windows().len(), 1);

        let settings_text = app_state
            .fs
            .load(paths::settings_file())
            .await
            .unwrap_or_default();
        assert!(
            settings_text.contains("existing_window"),
            "settings should contain 'existing_window', got: {settings_text}"
        );
    }

    #[gpui::test]
    async fn test_e2e_prompt_user_picks_new_window(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project_a"), json!({ "file.txt": "content" }))
            .await;
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project_b"), json!({ "file.txt": "content" }))
            .await;

        // Create an existing window with project_a
        open_workspace_file(
            path!("/project_a"),
            Default::default(),
            app_state.clone(),
            cx,
        )
        .await;
        assert_eq!(cx.windows().len(), 1);

        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state.clone(),
            make_cli_open_request(
                vec![path!("/project_b").to_string()],
                cli::OpenBehavior::Default,
            ),
            Some(cli::CliBehaviorSetting::NewWindow),
        );

        assert_eq!(status, 0);
        assert!(prompt_shown, "prompt should be shown");
        assert_eq!(cx.windows().len(), 2);

        let settings_text = app_state
            .fs
            .load(paths::settings_file())
            .await
            .unwrap_or_default();
        assert!(
            settings_text.contains("new_window"),
            "settings should contain 'new_window', got: {settings_text}"
        );
    }

    #[gpui::test]
    async fn test_e2e_setting_already_configured_no_prompt(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project"), json!({ "file.txt": "content" }))
            .await;

        // Pre-configure the setting in settings.json
        app_state
            .fs
            .as_fake()
            .insert_tree(
                paths::config_dir(),
                json!({
                    "settings.json": r#"{"cli_default_open_behavior": "existing_window"}"#
                }),
            )
            .await;

        // Create an existing window
        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        assert_eq!(cx.windows().len(), 1);

        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state,
            make_cli_open_request(
                vec![path!("/project/file.txt").to_string()],
                cli::OpenBehavior::Default,
            ),
            None,
        );

        assert_eq!(status, 0);
        assert!(
            !prompt_shown,
            "no prompt should be shown when setting already configured"
        );
    }

    #[gpui::test]
    async fn test_e2e_explicit_existing_flag_no_prompt(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project"), json!({ "file.txt": "content" }))
            .await;

        // Create an existing window
        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        assert_eq!(cx.windows().len(), 1);

        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state,
            make_cli_open_request(
                vec![path!("/project/file.txt").to_string()],
                cli::OpenBehavior::ExistingWindow, // -e flag: force existing window
            ),
            None,
        );

        assert_eq!(status, 0);
        assert!(!prompt_shown, "no prompt should be shown with -e flag");
        assert_eq!(cx.windows().len(), 1);
    }

    #[gpui::test]
    async fn test_e2e_explicit_new_flag_no_prompt(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project_a"), json!({ "file.txt": "content" }))
            .await;
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project_b"), json!({ "file.txt": "content" }))
            .await;

        // Create an existing window
        open_workspace_file(
            path!("/project_a"),
            Default::default(),
            app_state.clone(),
            cx,
        )
        .await;
        assert_eq!(cx.windows().len(), 1);

        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state,
            make_cli_open_request(
                vec![path!("/project_b/file.txt").to_string()],
                cli::OpenBehavior::AlwaysNew, // -n flag: force new window
            ),
            None,
        );

        assert_eq!(status, 0);
        assert!(!prompt_shown, "no prompt should be shown with -n flag");
        assert_eq!(cx.windows().len(), 2);
    }

    #[gpui::test]
    async fn test_e2e_explicit_new_flag_with_file_url_opens_new_window(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project"), json!({ "file.txt": "content" }))
            .await;

        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        assert_eq!(cx.windows().len(), 1);

        let file_url = format!(
            "file://{}",
            urlencoding::encode(path!("/project/file.txt")).into_owned()
        );
        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state,
            make_cli_url_open_request(vec![file_url], cli::OpenBehavior::AlwaysNew),
            None,
        );

        assert_eq!(status, 0);
        assert!(!prompt_shown, "no prompt should be shown with -n flag");
        assert_eq!(cx.windows().len(), 2);
    }

    #[gpui::test]
    async fn test_e2e_paths_in_existing_workspace_no_prompt(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/project"),
                json!({
                    "src": {
                        "main.rs": "fn main() {}",
                    }
                }),
            )
            .await;

        // Open the project directory as a workspace
        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        assert_eq!(cx.windows().len(), 1);

        // Opening a file inside the already-open workspace should not prompt
        let (status, prompt_shown) = run_cli_with_zed_handler(
            cx,
            app_state,
            make_cli_open_request(
                vec![path!("/project/src/main.rs").to_string()],
                cli::OpenBehavior::Default,
            ),
            None,
        );

        assert_eq!(status, 0);
        assert!(
            !prompt_shown,
            "no prompt should be shown when paths are in an existing workspace"
        );
        // File opened in existing window
        assert_eq!(cx.windows().len(), 1);
    }

    /// Runs `handle_cli_connection` on the foreground executor for one request and returns what it
    /// answered, up to and including the `Exit`.
    fn run_cli_collecting(
        cx: &mut TestAppContext,
        app_state: Arc<AppState>,
        request: CliRequest,
    ) -> Vec<CliResponse> {
        let (request_tx, request_rx) = mpsc::unbounded::<CliRequest>();
        let (response_tx, response_rx) = std::sync::mpsc::channel::<CliResponse>();
        let response_sink: Box<dyn CliResponseSink> = Box::new(SyncResponseSender(response_tx));

        cx.spawn(|mut cx| async move {
            handle_cli_connection((request_rx, response_sink), app_state, &mut cx).await;
        })
        .detach();
        request_tx.unbounded_send(request).unwrap();
        cx.run_until_parked();

        let mut responses = Vec::new();
        while let Ok(response) = response_rx.try_recv() {
            responses.push(response);
        }
        responses
    }

    #[gpui::test]
    async fn test_status_reports_the_window_count(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project"), json!({ "file.txt": "content" }))
            .await;

        let responses = run_cli_collecting(cx, app_state.clone(), CliRequest::Status);
        assert_eq!(
            responses,
            vec![
                CliResponse::Status {
                    pid: std::process::id(),
                    windows: 0,
                },
                CliResponse::Exit { status: 0 },
            ]
        );

        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        let responses = run_cli_collecting(cx, app_state, CliRequest::Status);
        assert_eq!(
            responses,
            vec![
                CliResponse::Status {
                    pid: std::process::id(),
                    windows: 1,
                },
                CliResponse::Exit { status: 0 },
            ]
        );
    }

    #[gpui::test]
    async fn test_daemon_opens_no_window_and_exits_zero(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        let responses = run_cli_collecting(cx, app_state, CliRequest::Daemon);
        assert_eq!(responses, vec![CliResponse::Exit { status: 0 }]);
        assert_eq!(cx.windows().len(), 0);
    }

    #[gpui::test]
    async fn test_second_daemon_exits_zero(cx: &mut TestAppContext) {
        let app_state = init_test(cx);

        for _ in 0..2 {
            let responses = run_cli_collecting(cx, app_state.clone(), CliRequest::Daemon);
            assert_eq!(responses, vec![CliResponse::Exit { status: 0 }]);
        }
        assert_eq!(cx.windows().len(), 0);
    }

    fn set_server_enabled(enabled: bool, cx: &mut TestAppContext) {
        use gpui::UpdateGlobal as _;
        cx.update(|cx| {
            settings::SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.server.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        cx.run_until_parked();
    }

    fn workspace_windows(cx: &mut TestAppContext) -> Vec<gpui::WindowHandle<MultiWorkspace>> {
        cx.update(|cx| {
            cx.windows()
                .into_iter()
                .filter_map(|window| window.downcast::<MultiWorkspace>())
                .collect()
        })
    }

    /// Closes every window as the `CloseWindow` action does, leaving the process with none.
    fn close_every_window(cx: &mut TestAppContext) {
        for window in workspace_windows(cx) {
            window
                .update(cx, |multi_workspace, window, cx| {
                    multi_workspace.close_window(&workspace::CloseWindow, window, cx)
                })
                .unwrap();
            cx.run_until_parked();
        }
        assert_eq!(cx.windows().len(), 0);
    }

    fn active_item_path(
        window: gpui::WindowHandle<MultiWorkspace>,
        cx: &mut TestAppContext,
    ) -> Option<PathBuf> {
        window
            .read_with(cx, |multi_workspace, cx| {
                let workspace = multi_workspace.workspace().read(cx);
                let item = workspace.active_item(cx)?;
                let project_path = item.project_path(cx)?;
                workspace
                    .project()
                    .read(cx)
                    .absolute_path(&project_path, cx)
            })
            .unwrap()
    }

    #[gpui::test]
    async fn test_cli_open_at_zero_windows_creates_a_window_with_the_file(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project"), json!({ "file.txt": "content" }))
            .await;
        set_server_enabled(true, cx);
        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        close_every_window(cx);

        let responses = run_cli_collecting(
            cx,
            app_state,
            make_cli_open_request(
                vec![path!("/project/file.txt").to_string()],
                cli::OpenBehavior::Default,
            ),
        );
        assert_eq!(responses.last(), Some(&CliResponse::Exit { status: 0 }));
        let windows = workspace_windows(cx);
        assert_eq!(windows.len(), 1);
        assert_eq!(
            active_item_path(windows[0], cx),
            Some(PathBuf::from(path!("/project/file.txt")))
        );
    }

    #[gpui::test]
    async fn test_cli_open_with_no_paths_at_zero_windows_reopens_the_last_window(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(path!("/project"), json!({ "file.txt": "content" }))
            .await;
        set_server_enabled(true, cx);
        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        close_every_window(cx);

        let responses = run_cli_collecting(
            cx,
            app_state,
            make_cli_open_request(Vec::new(), cli::OpenBehavior::Default),
        );
        assert_eq!(responses.last(), Some(&CliResponse::Exit { status: 0 }));
        let windows = workspace_windows(cx);
        assert_eq!(windows.len(), 1);
        let roots = windows[0]
            .read_with(cx, |multi_workspace, cx| {
                multi_workspace
                    .workspace()
                    .read(cx)
                    .root_paths(cx)
                    .iter()
                    .map(|path| path.to_path_buf())
                    .collect::<Vec<_>>()
            })
            .unwrap();
        assert_eq!(roots, vec![PathBuf::from(path!("/project"))]);
    }

    #[gpui::test]
    async fn test_cli_open_with_no_paths_and_no_saved_layout_opens_a_window(
        cx: &mut TestAppContext,
    ) {
        let app_state = init_test(cx);
        set_server_enabled(true, cx);
        assert_eq!(cx.windows().len(), 0);

        let responses = run_cli_collecting(
            cx,
            app_state,
            make_cli_open_request(Vec::new(), cli::OpenBehavior::Default),
        );
        assert_eq!(responses.last(), Some(&CliResponse::Exit { status: 0 }));
        assert_eq!(workspace_windows(cx).len(), 1);
    }

    #[gpui::test]
    async fn test_cli_new_window_opens_the_paths_in_a_new_window(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        app_state
            .fs
            .as_fake()
            .insert_tree(
                path!("/project"),
                json!({ "a.txt": "alpha", "b.txt": "beta" }),
            )
            .await;
        set_server_enabled(true, cx);
        open_workspace_file(path!("/project"), Default::default(), app_state.clone(), cx).await;
        let first = workspace_windows(cx);
        assert_eq!(first.len(), 1);
        let project_of = |window: gpui::WindowHandle<MultiWorkspace>, cx: &mut TestAppContext| {
            window
                .read_with(cx, |multi_workspace, cx| {
                    multi_workspace.workspace().read(cx).project().clone()
                })
                .unwrap()
        };

        let mut request = make_cli_open_request(
            vec![path!("/project/b.txt").to_string()],
            cli::OpenBehavior::Default,
        );
        if let CliRequest::Open { new_window, .. } = &mut request {
            *new_window = true;
        }
        let responses = run_cli_collecting(cx, app_state, request);
        assert_eq!(responses.last(), Some(&CliResponse::Exit { status: 0 }));

        let windows = workspace_windows(cx);
        assert_eq!(windows.len(), 2, "a new window");
        let opened = windows
            .into_iter()
            .find(|window| !first.contains(window))
            .unwrap();
        assert_eq!(
            active_item_path(opened, cx),
            Some(PathBuf::from(path!("/project/b.txt")))
        );
        assert_eq!(
            project_of(opened, cx),
            project_of(first[0], cx),
            "the new window is on the same project"
        );
        assert_eq!(
            active_item_path(first[0], cx),
            None,
            "the first window is as it was"
        );
    }

    mod perf_tests {
        use super::*;
        use std::time::{Duration, Instant};

        /// How long an open from the command line may take to answer.
        const BUDGET: Duration = Duration::from_millis(300);

        fn timed_open(
            file: &str,
            app_state: Arc<AppState>,
            cx: &mut TestAppContext,
        ) -> (Duration, Vec<CliResponse>) {
            let start = Instant::now();
            let responses = run_cli_collecting(
                cx,
                app_state,
                make_cli_open_request(vec![file.to_string()], cli::OpenBehavior::Default),
            );
            (start.elapsed(), responses)
        }

        #[gpui::test]
        async fn test_cli_open_answers_within_300_ms_with_one_window_and_with_none(
            cx: &mut TestAppContext,
        ) {
            let app_state = init_test(cx);
            app_state
                .fs
                .as_fake()
                .insert_tree(
                    path!("/project"),
                    json!({ "a.txt": "alpha", "b.txt": "beta" }),
                )
                .await;
            set_server_enabled(true, cx);
            assert_eq!(cx.windows().len(), 0);

            let (none, responses) = timed_open(path!("/project/a.txt"), app_state.clone(), cx);
            assert_eq!(responses.last(), Some(&CliResponse::Exit { status: 0 }));
            assert_eq!(workspace_windows(cx).len(), 1);

            let (one, responses) = timed_open(path!("/project/b.txt"), app_state, cx);
            assert_eq!(responses.last(), Some(&CliResponse::Exit { status: 0 }));

            assert!(none < BUDGET, "with no window the open took {none:?}");
            assert!(one < BUDGET, "with one window the open took {one:?}");
        }
    }
}
