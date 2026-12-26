//! `project profile: install` and its confirmation view (D12).
//!
//! The action pins master's verified commit, offers the profiles of that commit in a picker
//! (the one matching this host first), then shows [`ProfileInstallView`]: a read-only buffer with
//! the machine check, every plan line in order with its marks, the exact paths, schedules and
//! command text, every variable and secret name (never a value), the timers that cannot be
//! installed here, and the entries the profile folder left out (links, files over 4 MB).
//!
//! - Keys (context `ProjectProfileInstall`): `enter` opens the script or template named on the
//!   cursor's line, read-only, with the bytes shown; `y` confirms and installs; `A` installs
//!   although the machine check failed (refused otherwise); `q` closes and runs nothing. The line
//!   choices act on the plan line under the cursor: `r` toggles "replace" on a line that
//!   replaces a different file or link, `b` toggles "bongos created this" on a line whose items
//!   already exist, and `l` unticks the logged-out line of a timer, so its install runs no
//!   `enable` command. On any other line they change nothing.
//! - Installing a profile while another profile of the project is installed here is a
//!   replacement: the other one's uninstall list, then this install's list, shown together
//!   and confirmed once. Under one install lock the uninstall runs first (each line recorded in
//!   its manifest as it runs); a failing line stops the replacement, nothing is rolled back, and
//!   installing again plans again. A replacement always shows the view.
//! - The view cannot be skipped for a profile never confirmed here, one whose files differ from
//!   the confirmed copy (the diff of every changed file comes first, and `y` is refused until
//!   the view has been drawn with it), a failed machine check, a line that replaces something, a
//!   timer that cannot be installed, or a folder with entries left out. Only an unchanged
//!   confirmed profile installs without it, and only with `project_profile.confirm_unchanged`
//!   off; that path writes no confirmation.
//! - On `y`, off the main thread: the install lock is taken (a running install is named by
//!   pid), master must still be at the pinned commit, the plan made again under the lock must
//!   equal the plan shown, no timer line may be refused here, the confirmation is written from
//!   the bytes shown, the copy read back must hold exactly those bytes, and only then does the
//!   plan run; verify follows, and the result line with its partial report is shown and stored
//!   beside the profile's manifest. The commit is pinned when the view opens: once master moves
//!   the view says so and refuses `y`.
//! - The install and its verify run detached from the view: closing the tab cancels neither, and
//!   the install lock is held until the install ends.
//! - Confirming takes a [`PersonAtKeyboard`], which only a window action makes, and writing a
//!   confirmation takes it by value: nothing outside this view can write a confirmation.
//! - A prefix argument opens the view in show-only form, with no `y`.
//! - The same view shows an uninstall (D13, see [`crate::uninstall`]): every line of its plan with
//!   what is removed, kept and not reversed, and it always asks. `y` runs it detached, under the
//!   install lock, against the lines shown; with no install record it only says so.

use bongos_project_profile::install_review::*;
use bongos_project_profile::lane_source::ProfileLaneSource;
use bongos_project_profile::profiles::ProfileEvent;
use bongos_project_profile::timers::TimerSetup;
use bongos_project_profile::uninstall::NO_MANIFEST;
use bongos_project_profile_model::confirmation::Comparison;
use bongos_project_repo::RepoEvent;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use editor::{Editor, SelectionEffects};
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Task, WeakEntity, Window, div,
};
use language::{Buffer, Capability, Point};
use workspace::Workspace;
use workspace::item::{Item, ItemEvent};

pub mod project_profile_install {
    use gpui::actions;

    actions!(
        project_profile_install,
        [
            /// Opens the script or template named on the cursor's line, read-only.
            OpenFile,
            /// Confirms the project profile shown and installs it.
            Confirm,
            /// Installs the project profile shown although the machine check failed.
            InstallAnyway,
            /// Closes the view; nothing is installed.
            Cancel,
            /// On a line that replaces a different file or link: toggles replacing it (its
            /// original is kept first).
            ToggleReplace,
            /// On a line whose items already exist: toggles recording them as made by bongos.
            ToggleCreated,
            /// On a timer that runs while logged out: unticks (or ticks again) turning on
            /// running while logged out.
            ToggleLoggedOut,
            /// In the list of installed project profiles: uninstalls the one on the cursor's
            /// line, after its review.
            UninstallRow,
        ]
    );
}

/// Where the view stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Review,
    Installing,
    Finished,
}

/// What the view tells the workspace.
pub enum InstallViewEvent {
    Close,
}

/// What the view is about: an install to confirm, or an uninstall.
enum Kind {
    Install(Box<Installing>),
    Uninstall(Box<UninstallTarget>),
}

/// The install the view shows.
struct Installing {
    target: Target,
    review: Review,
    options: Options,
}

/// The confirmation view of one profile at one commit, or of an uninstall.
pub struct ProfileInstallView {
    kind: Kind,
    /// The text of the review, under which the status lines go.
    body: String,
    workspace: WeakEntity<Workspace>,
    buffer: Entity<Buffer>,
    editor: Entity<Editor>,
    status: Vec<String>,
    phase: Phase,
    /// Master moved past the pinned commit.
    moved: bool,
    /// The view was drawn with the review. This refuses only a `y` that comes before the first
    /// draw; that the person sees the diff of changed files first is guaranteed by its place in
    /// the buffer: right under the title, above the machine check, the plan and the keys, where
    /// the view opens with the cursor at its start.
    presented: bool,
    /// Whether `q` closed it.
    closed: bool,
    _watch: Task<()>,
}

impl EventEmitter<InstallViewEvent> for ProfileInstallView {}

impl ProfileInstallView {
    pub(crate) fn new(
        target: Target,
        review: Review,
        options: Options,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = review.text.clone();
        let watch = Self::watch_master(&target, cx);
        let kind = Kind::Install(Box::new(Installing {
            target,
            review,
            options,
        }));
        Self::with_kind(kind, text, watch, workspace, window, cx)
    }

    /// The view of an uninstall: it always asks before anything is removed.
    pub(crate) fn new_uninstall(
        target: UninstallTarget,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = target.text.clone();
        let kind = Kind::Uninstall(Box::new(target));
        Self::with_kind(kind, text, Task::ready(()), workspace, window, cx)
    }

    fn with_kind(
        kind: Kind,
        text: String,
        watch: Task<()>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(text.clone(), cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_read_only(true);
            editor
        });
        Self {
            kind,
            body: text,
            workspace,
            buffer,
            editor,
            status: Vec::new(),
            phase: Phase::Review,
            moved: false,
            presented: false,
            closed: false,
            _watch: watch,
        }
    }

    /// Marks the view stale once master's verified commit moves past the pinned one.
    fn watch_master(target: &Target, cx: &mut Context<Self>) -> Task<()> {
        let Some(mut events) = target.source.repos().repo_events(&target.project) else {
            return Task::ready(());
        };
        let pinned = target.commit.clone();
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let RepoEvent::VerifiedCommitChanged { commit } = event else {
                    continue;
                };
                if commit == pinned {
                    continue;
                }
                let updated = this.update(cx, |this, cx| {
                    if !this.moved {
                        this.moved = true;
                        this.show_status(
                            vec![format!("{MASTER_MOVED} (master is at {commit})")],
                            cx,
                        );
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
        })
    }

    /// The text of the view now.
    pub fn text(&self, cx: &App) -> String {
        self.buffer.read(cx).text()
    }

    /// Whether `q` closed the view.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    fn show_status(&mut self, lines: Vec<String>, cx: &mut Context<Self>) {
        self.status = lines;
        let mut text = self.body.clone();
        if !self.status.is_empty() {
            text.push('\n');
            for line in &self.status {
                text.push_str(line);
                text.push('\n');
            }
        }
        self.buffer
            .update(cx, |buffer, cx| buffer.set_text(text, cx));
        cx.notify();
    }

    /// Why `y` (or `A` when `anyway`) is refused now; `None` when it may go on.
    fn refusal(&self, anyway: bool) -> Option<String> {
        let Kind::Install(installing) = &self.kind else {
            return None;
        };
        let Installing { target, review, .. } = &**installing;
        if target.show_only {
            return Some(SHOW_ONLY.to_string());
        }
        match self.phase {
            Phase::Review => {}
            Phase::Installing => return Some("the install is running".to_string()),
            Phase::Finished => {
                return Some(
                    "this install has run; run project profile: install again to review"
                        .to_string(),
                );
            }
        }
        if self.moved {
            return Some(MASTER_MOVED.to_string());
        }
        if matches!(review.comparison, Comparison::Differs { .. }) && !self.presented {
            return Some(DIFF_FIRST.to_string());
        }
        let failed = !review.plan.machine_check.is_empty();
        if failed && !anyway {
            return Some(NEEDS_ANYWAY.to_string());
        }
        if anyway && !failed {
            return Some(ANYWAY_NOT_OFFERED.to_string());
        }
        if let Some(refusal) = review.refusals.first() {
            return Some(format!(
                "cannot install: step {} ({}): {}",
                refusal.step, refusal.action_id, refusal.message
            ));
        }
        if let Some(problem) = &review.replace_problem {
            return Some(format!("cannot install: {problem}"));
        }
        None
    }

    /// The row of the cursor.
    fn cursor_row(&self, cx: &mut Context<Self>) -> u32 {
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        })
    }

    /// `r`, `b` and `l`: toggles `choice` on the plan line on `row` and shows the plan again
    /// with it. On a line without that choice, in the show-only form, or once the install
    /// started, nothing changes and the view says why.
    pub(crate) fn choose(&mut self, choice: LineChoice, row: u32, cx: &mut Context<Self>) {
        let Kind::Install(installing) = &mut self.kind else {
            self.show_status(vec![format!("{NO_CHOICES}.")], cx);
            return;
        };
        if installing.target.show_only || self.phase != Phase::Review {
            self.show_status(vec![format!("{NO_CHOICES}.")], cx);
            return;
        }
        let Installing { target, review, .. } = &mut **installing;
        let toggled = match review.line_rows.get(&row) {
            Some(index) => review.toggle(choice, *index),
            None => Err(no_choice(choice)),
        };
        match toggled {
            Ok(said) => {
                review.render(
                    &target.project,
                    &target.slug,
                    &target.commit,
                    target.show_only,
                );
                self.body = review.text.clone();
                self.show_status(vec![said], cx);
            }
            Err(why) => self.show_status(vec![format!("{why}.")], cx),
        }
    }

    /// The key of `choice`: on the cursor's line, keeping the cursor where it was.
    fn choose_here(&mut self, choice: LineChoice, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.cursor_row(cx);
        self.choose(choice, row, cx);
        self.editor.update(cx, |editor, cx| {
            editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
                selections.select_ranges([Point::new(row, 0)..Point::new(row, 0)])
            });
        });
    }

    /// `y` (`anyway` false) and `A` (`anyway` true): confirms what is shown and installs it.
    /// Only a window action makes the [`PersonAtKeyboard`] this takes.
    /// A marker built while agent input ran is refused before anything is installed or removed.
    fn confirm(&mut self, anyway: bool, person: PersonAtKeyboard, cx: &mut Context<Self>) {
        if person.is_refused() {
            let done = match &self.kind {
                Kind::Uninstall(_) => "Not removed",
                Kind::Install(_) => "Not installed",
            };
            self.show_status(vec![format!("{done}: {NOT_A_PERSON}.")], cx);
            return;
        }
        if let Kind::Uninstall(_) = &self.kind {
            if anyway {
                self.show_status(vec![format!("Not removed: {ANYWAY_NOT_OFFERED}.")], cx);
            } else {
                self.confirm_uninstall(cx);
            }
            return;
        }
        if let Some(refusal) = self.refusal(anyway) {
            self.show_status(vec![format!("Not installed: {refusal}.")], cx);
            return;
        }
        let mut person = WorkContext::at_keyboard(person);
        let by = person.by.clone();
        let Some(person) = person.take_attestation() else {
            return;
        };
        let Kind::Install(installing) = &self.kind else {
            return;
        };
        let Installing {
            target,
            review,
            options,
        } = &**installing;
        let job = Job::new(target, review, *options, anyway);
        let target = target.clone();
        self.phase = Phase::Installing;
        self.show_status(vec!["Installing...".to_string()], cx);
        let installing = cx.background_spawn(install(job, Confirming::Person { by, person }));
        // Detached, not held by the view: closing the tab must not cancel an install midway
        // (which would release the install lock while a command still runs and leave its lines
        // started) nor the verify after it. The view hears the result while it is still open.
        cx.spawn(async move |this, cx| {
            let installed = installing.await;
            let ran = match installed {
                Ok(ran) => ran,
                Err(message) => {
                    this.update(cx, |this, cx| {
                        this.phase = Phase::Review;
                        if message == MASTER_MOVED {
                            this.moved = true;
                        }
                        this.show_status(vec![format!("Not installed: {message}.")], cx);
                    })
                    .ok();
                    return;
                }
            };
            if let Some(outcome) = &ran.outcome {
                let status = format!("{} Verifying...", outcome.report());
                this.update(cx, |this, cx| this.show_status(vec![status], cx))
                    .ok();
            }
            let lines = finish(&target, &ran, cx).await;
            this.update(cx, |this, cx| {
                this.phase = Phase::Finished;
                this.show_status(lines, cx);
            })
            .ok();
        })
        .detach();
    }

    /// `y` on an uninstall: runs it detached, under the install lock, against the lines shown;
    /// the view hears the result while it is still open.
    fn confirm_uninstall(&mut self, cx: &mut Context<Self>) {
        let Kind::Uninstall(target) = &self.kind else {
            return;
        };
        match self.phase {
            Phase::Review => {}
            Phase::Installing => {
                self.show_status(vec!["The uninstall is running.".to_string()], cx);
                return;
            }
            Phase::Finished => {
                self.show_status(
                    vec![
                        "This uninstall has run; run project profile: uninstall again to review"
                            .to_string(),
                    ],
                    cx,
                );
                return;
            }
        }
        let Some(lines) = target.lines.clone() else {
            self.show_status(vec![format!("{NO_MANIFEST}.")], cx);
            return;
        };
        let context = target.context.clone();
        let profiles = target.profiles.clone();
        self.phase = Phase::Installing;
        self.show_status(vec!["Uninstalling...".to_string()], cx);
        let running = cx.background_spawn(async move {
            bongos_project_profile::uninstall::run(&context, Some(&lines))
                .await
                .map(|outcome| (outcome, context))
        });
        // Detached, as an install is: closing the tab must not stop an uninstall midway.
        cx.spawn(async move |this, cx| {
            let (lines, finished) = match running.await {
                Ok((outcome, context)) => {
                    profiles.emit(ProfileEvent::Uninstalled {
                        project: context.project.clone(),
                        slug: context.slug.clone(),
                        report: outcome.report(),
                        removed: outcome.manifest_removed,
                    });
                    (outcome.report_lines(), true)
                }
                Err(message) => (vec![format!("Not removed: {message}.")], false),
            };
            this.update(cx, |this, cx| {
                this.phase = if finished {
                    Phase::Finished
                } else {
                    Phase::Review
                };
                this.show_status(lines, cx);
            })
            .ok();
        })
        .detach();
    }

    /// `q`: closes the view; nothing runs. Refused while the install runs.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Installing {
            let what = match self.kind {
                Kind::Install(_) => "install",
                Kind::Uninstall(_) => "uninstall",
            };
            self.show_status(
                vec![format!(
                    "The {what} is running; the view closes once it ends."
                )],
                cx,
            );
            return;
        }
        self.closed = true;
        cx.emit(InstallViewEvent::Close);
    }

    /// The script or template named on `row`.
    fn file_on_row(&self, row: u32) -> Option<&String> {
        match &self.kind {
            Kind::Install(installing) => installing.review.file_rows.get(&row),
            Kind::Uninstall(_) => None,
        }
    }

    /// `enter`: opens the script or template named on the cursor's line, read-only, with the
    /// bytes shown.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.cursor_row(cx);
        let Some(path) = self.file_on_row(row).cloned() else {
            let mut lines = self.status.clone();
            lines.push("No script or template is named on this line.".to_string());
            self.show_status(lines, cx);
            return;
        };
        let Kind::Install(installing) = &self.kind else {
            return;
        };
        let bytes = installing
            .review
            .files
            .get(&path)
            .cloned()
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let title = format!(
            "profiles/{}/{path} at {}",
            installing.target.slug,
            short(&installing.target.commit)
        );
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    bongos_lanes_ui::open_text_buffer(title, text, workspace, window, cx)
                })
                .ok();
        });
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

impl Render for ProfileInstallView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drawn: the diff, which `Shown::text` puts at the top of the buffer, is on screen.
        self.presented = true;
        div()
            .key_context(KEY_CONTEXT)
            .on_action(
                cx.listener(|this, _: &project_profile_install::Confirm, window, cx| {
                    this.confirm(false, PersonAtKeyboard::from_action(window, cx), cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &project_profile_install::InstallAnyway, window, cx| {
                    this.confirm(true, PersonAtKeyboard::from_action(window, cx), cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &project_profile_install::Cancel, _, cx| this.cancel(cx)),
            )
            .on_action(
                cx.listener(|this, _: &project_profile_install::OpenFile, window, cx| {
                    this.open_file(window, cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &project_profile_install::ToggleReplace, window, cx| {
                    this.choose_here(LineChoice::Replace, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &project_profile_install::ToggleCreated, window, cx| {
                    this.choose_here(LineChoice::Created, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &project_profile_install::ToggleLoggedOut, window, cx| {
                    this.choose_here(LineChoice::LoggedOut, window, cx)
                },
            ))
            .size_full()
            .child(self.editor.clone())
    }
}

impl Focusable for ProfileInstallView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for ProfileInstallView {
    type Event = InstallViewEvent;

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("profile-install-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        match &self.kind {
            Kind::Install(installing) => {
                format!("Install project profile {}", installing.target.slug).into()
            }
            Kind::Uninstall(target) => {
                format!("Uninstall project profile {}", target.context.slug).into()
            }
        }
    }

    fn to_item_events(event: &InstallViewEvent, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            InstallViewEvent::Close => f(ItemEvent::CloseItem),
        }
    }
}

fn toast(workspace: &WeakEntity<Workspace>, message: String, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| {
            crate::actions::show_toast(workspace, &message, cx)
        })
        .ok();
}

/// `project profile: install` for `project`: pins master's verified commit, lets the person
/// pick a profile, then shows the view (or installs an unchanged confirmed profile, see
/// [`start`]). `show_only` opens the view with no `y`.
pub(crate) fn install_command(
    source: ProfileLaneSource,
    project: String,
    repository: Option<String>,
    show_only: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let options = Options::from_settings(cx);
    let repos = source.repos().clone();
    let scheduler = source.scheduler();
    cx.spawn_in(window, async move |workspace, cx| {
        let pinned = {
            let project = project.clone();
            cx.background_spawn(async move { repos.verified_commit(&project) })
                .await
        };
        let Some(commit) = pinned else {
            let message = "The project has no verified master commit yet".to_string();
            cx.update(|_, cx| toast(&workspace, message, cx)).ok();
            return;
        };
        let Ok(loading) = cx.update(|_, cx| source.load_commit(&project, &commit, cx)) else {
            return;
        };
        let Some(at) = loading.await else {
            let message = format!("Master commit {} cannot be read", short(&commit));
            cx.update(|_, cx| toast(&workspace, message, cx)).ok();
            return;
        };
        let facts = source.facts();
        let host = source.machine_tokens().host.clone();
        let listed = at.clone();
        let (choices, timers) = cx
            .background_spawn(async move {
                let mut timers = TimerSetup::here();
                timers.runner = scheduler;
                (profile_choices(&listed, &*facts, &host), timers)
            })
            .await;
        if choices.is_empty() {
            let message = format!("Master has no project profile at {}", short(&commit));
            cx.update(|_, cx| toast(&workspace, message, cx)).ok();
            return;
        }
        let (slugs, labels): (Vec<String>, Vec<String>) = choices.into_iter().unzip();
        workspace
            .update_in(cx, |workspace, window, cx| {
                let placeholder = if show_only {
                    "Show which project profile"
                } else {
                    "Install which project profile"
                };
                bongos_work::pick(
                    workspace,
                    placeholder,
                    labels,
                    0,
                    Box::new(move |index, _workspace, window, cx| {
                        let Some(slug) = slugs.get(index).cloned() else {
                            return;
                        };
                        let target = Target {
                            source,
                            project_name: project.clone(),
                            project,
                            repository,
                            slug,
                            commit,
                            at,
                            timers,
                            show_only,
                        };
                        open(target, options, window, cx);
                    }),
                    window,
                    cx,
                );
            })
            .ok();
    })
    .detach();
}

/// Starts the install of `target` and shows its view, or a toast with the result.
fn open(target: Target, options: Options, window: &mut Window, cx: &mut Context<Workspace>) {
    let started = start(target, options, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let started = started.await;
        workspace
            .update_in(cx, |workspace, window, cx| match started {
                Started::View(prepared) => {
                    let (target, review) = *prepared;
                    let weak = cx.entity().downgrade();
                    let view = cx.new(|cx| {
                        ProfileInstallView::new(target, review, options, weak, window, cx)
                    });
                    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
                }
                Started::Installed(result) => {
                    crate::actions::show_toast(workspace, &result, cx);
                }
                Started::Failed(message) => {
                    crate::actions::show_toast(
                        workspace,
                        &format!("Project profile not installed: {message}"),
                        cx,
                    );
                }
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
#[path = "install_view_tests.rs"]
mod tests;
