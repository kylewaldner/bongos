use editor::Editor;
use extension_host::{ExtensionOperation, ExtensionStore};
use futures::StreamExt;
use gpui::{
    App, Context, Entity, EventEmitter, InteractiveElement as _, ParentElement as _, Render,
    SharedString, Styled, Window, actions,
};
use language::{
    BinaryStatus, LanguageRegistry, LanguageServerId, LanguageServerName,
    LanguageServerStatusUpdate, ServerHealth,
};
use project::{
    LanguageServerProgress, LspStoreEvent, ProgressToken, Project, ProjectEnvironmentEvent,
    git_store::{GitStoreEvent, Repository},
};
use smallvec::SmallVec;
use std::{
    cmp::Reverse,
    fmt::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use ui::{ContextMenu, PopoverMenu, PopoverMenuHandle, Tooltip, prelude::*};
use util::truncate_and_trailoff;
use workspace::{
    StatusItemView, StatusText, StatusTone, Workspace, item::ItemHandle, status_button,
};

const GIT_OPERATION_DELAY: Duration = Duration::from_millis(0);

actions!(
    activity_indicator,
    [
        /// Displays error messages from language servers in the status bar.
        ShowErrorMessage,
        /// Dismisses the formatting error message in the status bar.
        DismissMessage
    ]
);

pub enum Event {
    ShowStatus {
        server_name: LanguageServerName,
        status: SharedString,
    },
}

pub struct ActivityIndicator {
    statuses: Vec<ServerStatus>,
    project: Entity<Project>,
    context_menu_handle: PopoverMenuHandle<ContextMenu>,
    fs_jobs: Vec<fs::JobInfo>,
}

#[derive(Debug)]
struct ServerStatus {
    name: LanguageServerName,
    status: LanguageServerStatusUpdate,
}

struct PendingWork<'a> {
    language_server_id: LanguageServerId,
    progress_token: &'a ProgressToken,
    progress: &'a LanguageServerProgress,
}

/// What kind of thing a line of activity reports. It decides the tone of the words; the status
/// bar draws no spinner or icon for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ActivityKind {
    /// Work in progress: indexing, a git or file job, a debug session, an extension install.
    Busy,
    /// A download, an update check or an extension upgrade.
    Download,
    /// A plain note from a language server.
    Notice,
    /// A fallback or degraded state.
    Warning,
    /// A failure.
    Error,
}

/// The tone the words of an activity line are drawn in.
fn tone_of(kind: ActivityKind) -> StatusTone {
    match kind {
        ActivityKind::Busy | ActivityKind::Download | ActivityKind::Notice => StatusTone::Muted,
        ActivityKind::Warning => StatusTone::Warning,
        ActivityKind::Error => StatusTone::Error,
    }
}

/// The kind of line a language server health report makes.
fn kind_of_health(health: ServerHealth) -> ActivityKind {
    match health {
        ServerHealth::Ok => ActivityKind::Notice,
        ServerHealth::Warning => ActivityKind::Warning,
        ServerHealth::Error => ActivityKind::Error,
    }
}

/// The line the status bar shows for `message`: the words, cut with an ellipsis past
/// `MAX_MESSAGE_LEN`, in the tone of `kind`.
fn activity_line(kind: ActivityKind, message: &str) -> StatusText {
    let text = if message.len() > MAX_MESSAGE_LEN {
        truncate_and_trailoff(message, MAX_MESSAGE_LEN)
    } else {
        message.to_string()
    };
    StatusText::new(text, tone_of(kind))
}

struct Content {
    kind: ActivityKind,
    message: String,
    on_click:
        Option<Arc<dyn Fn(&mut ActivityIndicator, &mut Window, &mut Context<ActivityIndicator>)>>,
    tooltip_message: Option<String>,
}

impl ActivityIndicator {
    pub fn new(
        workspace: &mut Workspace,
        languages: Arc<LanguageRegistry>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<ActivityIndicator> {
        let project = workspace.project().clone();
        let this = cx.new(|cx| {
            let mut status_events = languages.language_server_binary_statuses();
            cx.spawn(async move |this, cx| {
                while let Some((name, binary_status)) = status_events.next().await {
                    this.update(cx, |this: &mut ActivityIndicator, cx| {
                        this.statuses.retain(|s| s.name != name);
                        this.statuses.push(ServerStatus {
                            name,
                            status: LanguageServerStatusUpdate::Binary(binary_status),
                        });
                        cx.notify();
                    })?;
                }
                anyhow::Ok(())
            })
            .detach();

            let fs = project.read(cx).fs().clone();
            let mut job_events = fs.subscribe_to_jobs();
            cx.spawn(async move |this, cx| {
                while let Some(job_event) = job_events.next().await {
                    this.update(cx, |this: &mut ActivityIndicator, cx| {
                        match job_event {
                            fs::JobEvent::Started { info } => {
                                this.fs_jobs.retain(|j| j.id != info.id);
                                this.fs_jobs.push(info);
                            }
                            fs::JobEvent::Completed { id } => {
                                this.fs_jobs.retain(|j| j.id != id);
                            }
                        }
                        cx.notify();
                    })?;
                }
                anyhow::Ok(())
            })
            .detach();

            cx.subscribe(
                &project.read(cx).lsp_store(),
                |activity_indicator, _, event, cx| {
                    if let LspStoreEvent::LanguageServerUpdate { name, message, .. } = event {
                        if let proto::update_language_server::Variant::StatusUpdate(status_update) =
                            message
                        {
                            let Some(name) = name.clone() else {
                                return;
                            };
                            let status = match &status_update.status {
                                Some(proto::status_update::Status::Binary(binary_status)) => {
                                    if let Some(binary_status) =
                                        proto::ServerBinaryStatus::from_i32(*binary_status)
                                    {
                                        let binary_status = match binary_status {
                                            proto::ServerBinaryStatus::None => BinaryStatus::None,
                                            proto::ServerBinaryStatus::CheckingForUpdate => {
                                                BinaryStatus::CheckingForUpdate
                                            }
                                            proto::ServerBinaryStatus::Downloading => {
                                                BinaryStatus::Downloading
                                            }
                                            proto::ServerBinaryStatus::Starting => {
                                                BinaryStatus::Starting
                                            }
                                            proto::ServerBinaryStatus::Stopping => {
                                                BinaryStatus::Stopping
                                            }
                                            proto::ServerBinaryStatus::Stopped => {
                                                BinaryStatus::Stopped
                                            }
                                            proto::ServerBinaryStatus::Failed => {
                                                let Some(error) = status_update.message.clone()
                                                else {
                                                    return;
                                                };
                                                BinaryStatus::Failed { error }
                                            }
                                        };
                                        LanguageServerStatusUpdate::Binary(binary_status)
                                    } else {
                                        return;
                                    }
                                }
                                Some(proto::status_update::Status::Health(health_status)) => {
                                    if let Some(health) =
                                        proto::ServerHealth::from_i32(*health_status)
                                    {
                                        let health = match health {
                                            proto::ServerHealth::Ok => ServerHealth::Ok,
                                            proto::ServerHealth::Warning => ServerHealth::Warning,
                                            proto::ServerHealth::Error => ServerHealth::Error,
                                        };
                                        LanguageServerStatusUpdate::Health(
                                            health,
                                            status_update.message.clone().map(SharedString::from),
                                        )
                                    } else {
                                        return;
                                    }
                                }
                                None => return,
                            };

                            activity_indicator.statuses.retain(|s| s.name != name);
                            activity_indicator
                                .statuses
                                .push(ServerStatus { name, status });
                        }
                        cx.notify()
                    }
                },
            )
            .detach();

            cx.subscribe(
                &project.read(cx).environment().clone(),
                |_, _, event, cx| match event {
                    ProjectEnvironmentEvent::ErrorsUpdated => cx.notify(),
                },
            )
            .detach();

            cx.subscribe(
                &project.read(cx).git_store().clone(),
                |_, _, event: &GitStoreEvent, cx| {
                    if let project::git_store::GitStoreEvent::JobsUpdated = event {
                        cx.notify()
                    }
                },
            )
            .detach();

            Self {
                statuses: Vec::new(),
                project: project.clone(),
                context_menu_handle: PopoverMenuHandle::default(),
                fs_jobs: Vec::new(),
            }
        });

        cx.subscribe_in(&this, window, move |_, _, event, window, cx| match event {
            Event::ShowStatus {
                server_name,
                status,
            } => {
                let create_buffer =
                    project.update(cx, |project, cx| project.create_buffer(None, false, cx));
                let status = status.clone();
                let server_name = server_name.clone();
                cx.spawn_in(window, async move |workspace, cx| {
                    let buffer = create_buffer.await?;
                    buffer.update(cx, |buffer, cx| {
                        buffer.edit(
                            [(0..0, format!("Language server {server_name}:\n\n{status}"))],
                            None,
                            cx,
                        );
                        buffer.set_capability(language::Capability::ReadOnly, cx);
                    });
                    workspace.update_in(cx, |workspace, window, cx| {
                        workspace.add_item_to_active_pane(
                            Box::new(cx.new(|cx| {
                                let mut editor = Editor::for_buffer(buffer, None, window, cx);
                                editor.set_read_only(true);
                                editor
                            })),
                            None,
                            true,
                            window,
                            cx,
                        );
                    })?;

                    anyhow::Ok(())
                })
                .detach();
            }
        })
        .detach();
        this
    }

    fn show_error_message(&mut self, _: &ShowErrorMessage, _: &mut Window, cx: &mut Context<Self>) {
        let mut status_message_shown = false;
        self.statuses.retain(|status| match &status.status {
            LanguageServerStatusUpdate::Binary(BinaryStatus::Failed { error })
                if !status_message_shown =>
            {
                cx.emit(Event::ShowStatus {
                    server_name: status.name.clone(),
                    status: SharedString::from(error),
                });
                status_message_shown = true;
                false
            }
            LanguageServerStatusUpdate::Health(
                ServerHealth::Error | ServerHealth::Warning,
                status_string,
            ) if !status_message_shown => match status_string {
                Some(error) => {
                    cx.emit(Event::ShowStatus {
                        server_name: status.name.clone(),
                        status: error.clone(),
                    });
                    status_message_shown = true;
                    false
                }
                None => false,
            },
            _ => true,
        });
    }

    fn dismiss_message(&mut self, _: &DismissMessage, _: &mut Window, cx: &mut Context<Self>) {
        self.project.update(cx, |project, cx| {
            if project.last_formatting_failure(cx).is_some() {
                project.reset_last_formatting_failure(cx);
                true
            } else {
                false
            }
        });
    }

    fn pending_language_server_work<'a>(
        &self,
        cx: &'a App,
    ) -> impl Iterator<Item = PendingWork<'a>> {
        self.project
            .read(cx)
            .language_server_statuses(cx)
            .rev()
            .flat_map(|(server_id, status)| {
                let mut pending_work = status
                    .pending_work
                    .iter()
                    .map(|(progress_token, progress)| PendingWork {
                        language_server_id: server_id,
                        progress_token,
                        progress,
                    })
                    .collect::<SmallVec<[_; 4]>>();
                pending_work.sort_by_key(|work| Reverse(work.progress.last_update_at));
                pending_work
            })
    }

    fn pending_environment_error<'a>(&'a self, cx: &'a App) -> Option<&'a String> {
        self.project.read(cx).peek_environment_error(cx)
    }

    /// Forgets the statuses that report nothing: a stopped server, a health report with no
    /// message.
    fn clear_settled_statuses(&mut self) {
        self.statuses.retain(|status| {
            !matches!(
                status.status,
                LanguageServerStatusUpdate::Binary(BinaryStatus::Stopped)
                    | LanguageServerStatusUpdate::Health(_, None)
            )
        });
    }

    /// What the indicator shows, or `None` when it shows nothing.
    fn content(&self, cx: &App) -> Option<Content> {
        // Show if any direnv calls failed
        if let Some(message) = self.pending_environment_error(cx) {
            return Some(Content {
                kind: ActivityKind::Warning,
                message: message.clone(),
                on_click: Some(Arc::new(move |this, window, cx| {
                    this.project.update(cx, |project, cx| {
                        project.pop_environment_error(cx);
                    });
                    window.dispatch_action(Box::new(workspace::OpenLog), cx);
                })),
                tooltip_message: None,
            });
        }
        // Show any language server has pending activity.
        {
            let mut pending_work = self.pending_language_server_work(cx);
            if let Some(PendingWork {
                progress_token,
                progress,
                ..
            }) = pending_work.next()
            {
                let mut message = progress.title.clone().unwrap_or(progress_token.to_string());

                if let Some(percentage) = progress.percentage {
                    write!(&mut message, " ({}%)", percentage).unwrap();
                }

                if let Some(progress_message) = progress.message.as_ref() {
                    message.push_str(": ");
                    message.push_str(progress_message);
                }

                let additional_work_count = pending_work.count();
                if additional_work_count > 0 {
                    write!(&mut message, " + {} more", additional_work_count).unwrap();
                }

                return Some(Content {
                    kind: ActivityKind::Busy,
                    message,
                    on_click: None,
                    tooltip_message: None,
                });
            }
        }

        if let Some(session) = self
            .project
            .read(cx)
            .dap_store()
            .read(cx)
            .sessions()
            .find(|s| !s.read(cx).is_started())
        {
            return Some(Content {
                kind: ActivityKind::Busy,
                message: format!("Debug: {}", session.read(cx).adapter()),
                tooltip_message: session.read(cx).label().map(|label| label.to_string()),
                on_click: None,
            });
        }

        let current_job = self
            .project
            .read(cx)
            .active_repository(cx)
            .map(|r| r.read(cx))
            .and_then(Repository::current_job);
        // Show any long-running git command
        if let Some(job_info) = current_job
            && Instant::now() - job_info.start >= GIT_OPERATION_DELAY
        {
            return Some(Content {
                kind: ActivityKind::Busy,
                message: job_info.message.into(),
                on_click: None,
                tooltip_message: None,
            });
        }

        // Show any long-running fs command
        for fs_job in &self.fs_jobs {
            if Instant::now().duration_since(fs_job.start) >= GIT_OPERATION_DELAY {
                return Some(Content {
                    kind: ActivityKind::Busy,
                    message: fs_job.message.clone().into(),
                    on_click: None,
                    tooltip_message: None,
                });
            }
        }

        // Show any language server installation info.
        let mut downloading = SmallVec::<[_; 3]>::new();
        let mut checking_for_update = SmallVec::<[_; 3]>::new();
        let mut waiting_for_shell_env = SmallVec::<[_; 3]>::new();
        let mut health_messages = SmallVec::<[_; 3]>::new();
        for status in &self.statuses {
            match &status.status {
                LanguageServerStatusUpdate::Binary(
                    BinaryStatus::Starting | BinaryStatus::Stopping,
                ) => {}
                LanguageServerStatusUpdate::Binary(BinaryStatus::Stopped) => {}
                LanguageServerStatusUpdate::Binary(BinaryStatus::WaitingForShellEnvironment) => {
                    waiting_for_shell_env.push(status.name.clone());
                }
                LanguageServerStatusUpdate::Binary(BinaryStatus::CheckingForUpdate) => {
                    checking_for_update.push(status.name.clone());
                }
                LanguageServerStatusUpdate::Binary(BinaryStatus::Downloading) => {
                    downloading.push(status.name.clone());
                }
                // A failed server is the language status line's to report, not this indicator's.
                LanguageServerStatusUpdate::Binary(BinaryStatus::Failed { .. }) => {}
                LanguageServerStatusUpdate::Binary(BinaryStatus::None) => {}
                LanguageServerStatusUpdate::Health(health, server_status) => match server_status {
                    Some(server_status) => {
                        health_messages.push((status.name.clone(), *health, server_status.clone()));
                    }
                    None => {}
                },
            }
        }
        health_messages.sort_by_key(|(_, health, _)| match health {
            ServerHealth::Error => 2,
            ServerHealth::Warning => 1,
            ServerHealth::Ok => 0,
        });

        if !downloading.is_empty() {
            return Some(Content {
                kind: ActivityKind::Download,
                message: format!(
                    "Downloading {}...",
                    downloading.iter().map(|name| name.as_ref()).fold(
                        String::new(),
                        |mut acc, s| {
                            if !acc.is_empty() {
                                acc.push_str(", ");
                            }
                            acc.push_str(s);
                            acc
                        }
                    )
                ),
                on_click: Some(Arc::new(move |this, window, cx| {
                    this.statuses
                        .retain(|status| !downloading.contains(&status.name));
                    this.dismiss_message(&DismissMessage, window, cx)
                })),
                tooltip_message: None,
            });
        }

        if !waiting_for_shell_env.is_empty() {
            return Some(Content {
                kind: ActivityKind::Download,
                message: "Waiting for the shell environment...".to_string(),
                on_click: None,
                tooltip_message: Some(
                    waiting_for_shell_env
                        .iter()
                        .map(|name| name.as_ref())
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
            });
        }

        if !checking_for_update.is_empty() {
            return Some(Content {
                kind: ActivityKind::Download,
                message: format!(
                    "Checking for updates to {}...",
                    checking_for_update.iter().map(|name| name.as_ref()).fold(
                        String::new(),
                        |mut acc, s| {
                            if !acc.is_empty() {
                                acc.push_str(", ");
                            }
                            acc.push_str(s);
                            acc
                        }
                    ),
                ),
                on_click: Some(Arc::new(move |this, window, cx| {
                    this.statuses
                        .retain(|status| !checking_for_update.contains(&status.name));
                    this.dismiss_message(&DismissMessage, window, cx)
                })),
                tooltip_message: None,
            });
        }

        // Show any formatting failure
        if let Some(failure) = self.project.read(cx).last_formatting_failure(cx) {
            return Some(Content {
                kind: ActivityKind::Error,
                message: format!("Formatting failed: {failure}. Click to see logs."),
                on_click: Some(Arc::new(|indicator, window, cx| {
                    indicator.project.update(cx, |project, cx| {
                        project.reset_last_formatting_failure(cx);
                    });
                    window.dispatch_action(Box::new(workspace::OpenLog), cx);
                })),
                tooltip_message: None,
            });
        }

        // Show any health messages for the language servers
        if let Some((server_name, health, message)) = health_messages.pop() {
            let health_str = match health {
                ServerHealth::Ok => format!("({server_name}) "),
                ServerHealth::Warning => format!("({server_name}) Warning: "),
                ServerHealth::Error => format!("({server_name}) Error: "),
            };
            let single_line_message = message
                .lines()
                .filter_map(|line| {
                    let line = line.trim();
                    if line.is_empty() { None } else { Some(line) }
                })
                .collect::<Vec<_>>()
                .join(" ");
            let mut altered_message = single_line_message != message;
            let truncated_message = truncate_and_trailoff(
                &single_line_message,
                MAX_MESSAGE_LEN.saturating_sub(health_str.len()),
            );
            altered_message |= truncated_message != single_line_message;
            let final_message = format!("{health_str}{truncated_message}");

            let tooltip_message = if altered_message {
                Some(format!("{health_str}{message}"))
            } else {
                None
            };

            return Some(Content {
                kind: kind_of_health(health),
                message: final_message,
                tooltip_message,
                on_click: Some(Arc::new(move |activity_indicator, window, cx| {
                    if altered_message {
                        activity_indicator.show_error_message(&ShowErrorMessage, window, cx)
                    } else {
                        activity_indicator
                            .statuses
                            .retain(|status| status.name != server_name);
                        cx.notify();
                    }
                })),
            });
        }

        // Show any extension installation info.
        if let Some(extension_store) =
            ExtensionStore::try_global(cx).map(|extension_store| extension_store.read(cx))
            && let Some((extension_id, operation)) =
                extension_store.outstanding_operations().iter().next()
        {
            let (message, kind) = match operation {
                ExtensionOperation::Install => (
                    format!("Installing {extension_id} extension…"),
                    ActivityKind::Busy,
                ),
                ExtensionOperation::Upgrade => (
                    format!("Updating {extension_id} extension…"),
                    ActivityKind::Download,
                ),
                ExtensionOperation::Remove => (
                    format!("Removing {extension_id} extension…"),
                    ActivityKind::Busy,
                ),
            };

            return Some(Content {
                kind,
                message,
                on_click: Some(Arc::new(|this, window, cx| {
                    this.dismiss_message(&Default::default(), window, cx)
                })),
                tooltip_message: None,
            });
        }

        None
    }
}

impl EventEmitter<Event> for ActivityIndicator {}

const MAX_MESSAGE_LEN: usize = 50;

impl Render for ActivityIndicator {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let result = h_flex()
            .id("activity-indicator")
            .on_action(cx.listener(Self::show_error_message))
            .on_action(cx.listener(Self::dismiss_message));

        self.clear_settled_statuses();
        let Some(content) = self.content(cx) else {
            return result;
        };

        let activity_indicator = cx.entity().downgrade();
        let truncate_content = content.message.len() > MAX_MESSAGE_LEN;
        let has_click_handler = content.on_click.is_some();

        result.child(
            div()
                .debug_selector(|| "activity-indicator-line".to_string())
                .child(
                    PopoverMenu::new("activity-indicator-popover")
                        .trigger(
                            status_button(
                                "activity-indicator-trigger",
                                activity_line(content.kind, &content.message),
                            )
                            .map(|button| {
                                if truncate_content {
                                    button.tooltip(Tooltip::text(content.message))
                                } else {
                                    button.when_some(
                                        content.tooltip_message,
                                        |this, tooltip_message| {
                                            this.tooltip(Tooltip::text(tooltip_message))
                                        },
                                    )
                                }
                            })
                            .when_some(
                                content.on_click,
                                |this, handler| {
                                    this.on_click(cx.listener(move |this, _, window, cx| {
                                        handler(this, window, cx);
                                    }))
                                },
                            ),
                        )
                        .anchor(gpui::Anchor::BottomLeft)
                        .when(!has_click_handler, |this| {
                            this.menu(move |window, cx| {
                                let strong_this = activity_indicator.upgrade()?;
                                let mut has_cancellable_work = false;
                                let menu = ContextMenu::build(window, cx, |mut menu, _, cx| {
                                    for work in
                                        strong_this.read(cx).pending_language_server_work(cx)
                                    {
                                        let activity_indicator = activity_indicator.clone();
                                        let mut title = work
                                            .progress
                                            .title
                                            .clone()
                                            .unwrap_or(work.progress_token.to_string());

                                        if work.progress.is_cancellable {
                                            has_cancellable_work = true;
                                            let language_server_id = work.language_server_id;
                                            let token = work.progress_token.clone();
                                            let title =
                                                SharedString::from(format!("Cancel {title}"));
                                            menu = menu.custom_entry(
                                                move |_, _| {
                                                    h_flex()
                                                        .w_full()
                                                        .gap_1()
                                                        .child(
                                                            Icon::new(IconName::Close)
                                                                .color(Color::Muted)
                                                                .size(IconSize::Small),
                                                        )
                                                        .child(Label::new(title.clone()))
                                                        .into_any_element()
                                                },
                                                move |_, cx| {
                                                    let token = token.clone();
                                                    activity_indicator
                                                        .update(cx, |activity_indicator, cx| {
                                                            activity_indicator.project.update(
                                                        cx,
                                                        |project, cx| {
                                                            project.cancel_language_server_work(
                                                                language_server_id,
                                                                Some(token),
                                                                cx,
                                                            );
                                                        },
                                                    );
                                                            activity_indicator
                                                                .context_menu_handle
                                                                .hide(cx);
                                                            cx.notify();
                                                        })
                                                        .ok();
                                                },
                                            );
                                        } else {
                                            if let Some(progress_message) =
                                                work.progress.message.as_ref()
                                            {
                                                title.push_str(": ");
                                                title.push_str(progress_message);
                                            }

                                            menu = menu.label(title);
                                        }
                                    }
                                    menu
                                });
                                has_cancellable_work.then_some(menu)
                            })
                        }),
                ),
        )
    }
}

impl StatusItemView for ActivityIndicator {
    fn set_active_pane_item(
        &mut self,
        _: Option<&dyn ItemHandle>,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) {
    }

    fn hide_setting(&self, _: &App) -> Option<workspace::HideStatusItem> {
        // Activity indicator auto-hides when there's no work to display.
        None
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.content(cx).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use workspace::{AppState, MultiWorkspace};

    #[test]
    fn each_kind_has_its_tone() {
        assert_eq!(tone_of(ActivityKind::Busy), StatusTone::Muted);
        assert_eq!(tone_of(ActivityKind::Download), StatusTone::Muted);
        assert_eq!(tone_of(ActivityKind::Notice), StatusTone::Muted);
        assert_eq!(tone_of(ActivityKind::Warning), StatusTone::Warning);
        assert_eq!(tone_of(ActivityKind::Error), StatusTone::Error);
    }

    #[test]
    fn a_health_report_is_toned_by_its_health() {
        assert_eq!(kind_of_health(ServerHealth::Ok), ActivityKind::Notice);
        assert_eq!(kind_of_health(ServerHealth::Warning), ActivityKind::Warning);
        assert_eq!(kind_of_health(ServerHealth::Error), ActivityKind::Error);
    }

    #[test]
    fn the_line_is_the_words_in_one_tone() {
        let line = activity_line(ActivityKind::Download, "Downloading kotlin-lsp...");
        assert_eq!(line.text(), "Downloading kotlin-lsp...");
        assert_eq!(
            line.segments(),
            [("Downloading kotlin-lsp...".into(), StatusTone::Muted)]
        );

        let line = activity_line(ActivityKind::Error, "Formatting failed: no formatter");
        assert_eq!(line.text(), "Formatting failed: no formatter");
        assert_eq!(line.segments()[0].1, StatusTone::Error);

        let line = activity_line(ActivityKind::Warning, "(kotlin-lsp) Warning: fallback");
        assert_eq!(line.segments()[0].1, StatusTone::Warning);
    }

    #[test]
    fn a_long_line_ends_with_an_ellipsis_and_keeps_its_tone() {
        let message = "x".repeat(MAX_MESSAGE_LEN + 20);
        let line = activity_line(ActivityKind::Warning, &message);
        assert!(line.text().len() < message.len(), "{}", line.text());
        assert!(line.text().ends_with('…'), "{}", line.text());
        assert_eq!(line.segments().len(), 1);
        assert_eq!(line.segments()[0].1, StatusTone::Warning);

        let short = "y".repeat(MAX_MESSAGE_LEN);
        assert_eq!(activity_line(ActivityKind::Busy, &short).text(), short);
    }

    #[gpui::test]
    async fn is_shown_matches_what_is_drawn(cx: &mut TestAppContext) {
        cx.update(|cx| {
            AppState::test(cx);
            editor::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let registry = project.read_with(cx, |project, _| project.languages().clone());
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        let indicator = workspace.update_in(cx, |workspace, window, cx| {
            let indicator = ActivityIndicator::new(workspace, registry.clone(), window, cx);
            workspace.status_bar().update(cx, |bar, cx| {
                bar.add_left_item(indicator.clone(), window, cx);
            });
            indicator
        });
        let check = |cx: &mut gpui::VisualTestContext, shown: bool| {
            cx.run_until_parked();
            assert_eq!(indicator.read_with(cx, |it, cx| it.is_shown(cx)), shown);
            assert_eq!(
                cx.debug_bounds("activity-indicator-line").is_some(),
                shown,
                "is_shown is true exactly when the indicator draws"
            );
        };

        check(cx, false);

        registry.update_lsp_binary_status(
            LanguageServerName::new_static("some-server"),
            BinaryStatus::Downloading,
        );
        check(cx, true);
        indicator.read_with(cx, |indicator, cx| {
            let content = indicator.content(cx).expect("a download shows");
            assert_eq!(content.kind, ActivityKind::Download);
            assert_eq!(
                activity_line(content.kind, &content.message).text(),
                "Downloading some-server..."
            );
        });

        registry.update_lsp_binary_status(
            LanguageServerName::new_static("some-server"),
            BinaryStatus::Stopped,
        );
        check(cx, false);

        // A failed server is not this indicator's to report.
        registry.update_lsp_binary_status(
            LanguageServerName::new_static("broken-server"),
            BinaryStatus::Failed {
                error: "could not install".into(),
            },
        );
        check(cx, false);
    }

    #[gpui::test]
    async fn test_a_failed_server_is_not_reported(cx: &mut TestAppContext) {
        cx.update(|cx| {
            AppState::test(cx);
            editor::init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let registry = project.read_with(cx, |project, _| project.languages().clone());
        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());
        let indicator = workspace.update_in(cx, |workspace, window, cx| {
            ActivityIndicator::new(workspace, registry.clone(), window, cx)
        });

        registry.update_lsp_binary_status(
            LanguageServerName::new_static("broken-server"),
            BinaryStatus::Failed {
                error: "could not install".into(),
            },
        );
        cx.run_until_parked();
        indicator.update(cx, |indicator, cx| {
            assert_eq!(indicator.statuses.len(), 1);
            assert!(
                indicator.content(cx).is_none(),
                "a failure has one line, the language status line"
            );
        });

        // Other progress still shows.
        registry.update_lsp_binary_status(
            LanguageServerName::new_static("other-server"),
            BinaryStatus::Downloading,
        );
        cx.run_until_parked();
        indicator.update(cx, |indicator, cx| {
            let content = indicator.content(cx).expect("a download shows");
            assert!(
                content.message.starts_with("Downloading"),
                "{}",
                content.message
            );
        });
    }
}
