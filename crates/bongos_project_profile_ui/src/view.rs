//! The section "Project profile" of this app: [`ProjectProfileView`], a workspace item opened
//! by `project profile: status`, and the "Project profile" section of the Lanes view.
//!
//! The view shows, for the project of the window: the active project profile and where its
//! values come from, the suggestion for this host, when it was installed and the state of each
//! action, the last verify (`v` verifies again), the effective values with the layer each comes
//! from, what a landed change left undone ("changed since install: 3 actions differ"), the
//! scripts changed since the person confirmed them, the values waiting for a lane to stop, the
//! note of a restored snapshot, the other project profiles installed here, the last refused
//! start, and any key the project profile tries to override that it may not.
//!
//! It reads only the local store, the run state and what master was read as, so a window that
//! is a client of an engine host shows it too. It never changes the machine.

use std::sync::Arc;

use bongos_lanes_ui::LanesViewSection;
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::layers::{Layer, Sources, effective};
use bongos_project_profile_model::manifest::{EntryState, Manifest};
use bongos_project_repo::OVERRIDABLE_PROJECT_KEYS;
use editor::Editor;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Task, Window, div,
};
use language::{Buffer, Capability};
use workspace::Workspace;
use workspace::item::Item;

use bongos_project_profile::changes::{Changes, PlanInputs};
use bongos_project_profile::install_review::profile_choices;
use bongos_project_profile::lane_source::{ProfileLaneSource, global_source};
use bongos_project_profile::preflight::LAST_REFUSAL_KEY;
use bongos_project_profile::profiles::Lookup;
use bongos_project_profile::report::report_text;
use bongos_project_profile::store::Store;
use bongos_project_profile::verify::{VerifyReport, VerifyScope};

pub mod project_profile_status {
    use gpui::actions;

    actions!(
        project_profile_status,
        [
            /// Verifies the active project profile and reads the view again.
            VerifyNow,
        ]
    );
}

/// The key context of the view.
pub const KEY_CONTEXT: &str = "ProjectProfileStatus";

/// The key context of the Lanes view section.
pub const SECTION_CONTEXT: &str = "ProjectProfileSection";

/// The title of the view's tab and of the Lanes view section.
pub const TITLE: &str = "Project profile";

/// The line that offers a verify; `v` runs it.
pub const VERIFY_LINE: &str = "v: verify now";

/// What the view says when no project profile is active.
pub const NO_ACTIVE: &str = "No project profile is active on this machine.";

pub fn init(cx: &mut App) {
    bongos_lanes_ui::LanesViewSections::register(Arc::new(ProfileSection), cx);
}

/// How a layer is said: "from project profile Example desktop".
pub fn layer_text(layer: &Layer) -> String {
    match layer {
        Layer::Profile { name } => format!("from project profile {name}"),
        Layer::ProjectDefault => "from the project's defaults".to_string(),
        Layer::UserSetting => "from your settings".to_string(),
        Layer::AppDefault => "from the app default".to_string(),
    }
}

/// The values `profile` gives, each with the layer it comes from (the profile is the top layer
/// over the project's defaults, your settings and the app default), and the keys it tries to
/// override that it may not.
pub fn effective_values(profile: &Profile) -> (Vec<String>, Vec<String>) {
    let name = profile.name.as_str();
    let mut lines = Vec::new();
    let mut show = |label: String, value: String| {
        let sources = Sources {
            profile: Some(value),
            ..Sources::default()
        };
        if let Some((value, layer)) = effective(Some(name), &sources) {
            lines.push(format!("  {label}: {value} ({})", layer_text(&layer)));
        }
    };
    for (kind, section) in &profile.lanes {
        if let Some(count) = section.count {
            show(format!("lane count {kind}"), count.to_string());
        }
    }
    for (pool, settings) in &profile.pools {
        if let Some(size) = settings.size {
            show(format!("pool size {pool}"), size.to_string());
        }
        for (guard, limit) in &settings.guard {
            show(format!("pool guard {pool} {guard}"), limit.to_string());
        }
    }
    for (location, place) in &profile.locations.named {
        show(format!("location {location}"), place.path.clone());
    }
    for (timer, settings) in &profile.timers {
        if !settings.at.is_empty() {
            show(format!("timer {timer} at"), settings.at.join(", "));
        }
        if let Some(every) = &settings.every {
            show(format!("timer {timer} every"), every.clone());
        }
    }
    let mut protected = Vec::new();
    for (key, value) in &profile.settings {
        if OVERRIDABLE_PROJECT_KEYS.contains(&key.as_str()) {
            show(format!("setting {key}"), value.to_string());
        } else {
            protected.push(format!(
                "project profile tries to override a protected key: {key}; it is ignored"
            ));
        }
    }
    (lines, protected)
}

/// "last start refused: drive 'fast' not mounted (04:30)" from the stored `last-refusal`; the
/// time is the time of day it was stored at, in UTC.
pub fn refusal_line(value: &toml::Value) -> Option<String> {
    let messages: Vec<&str> = value
        .get("messages")?
        .as_array()?
        .iter()
        .filter_map(|message| message.as_str())
        .collect();
    let mut line = format!("last start refused: {}", messages.join("; "));
    if let Some(at) = value
        .get("at")
        .and_then(|at| at.as_str())
        .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
    {
        line.push_str(&format!(
            " ({})",
            at.with_timezone(&chrono::Utc).format("%H:%M")
        ));
    }
    Some(line)
}

/// How an action stands, in the view.
fn state_text(state: EntryState) -> &'static str {
    match state {
        EntryState::Started => "interrupted",
        EntryState::Done => "done",
        EntryState::Failed => "failed",
        EntryState::AlreadySatisfied => "already satisfied",
        EntryState::Adopted => "adopted",
    }
}

/// What the view reads from memory on the main thread.
pub(crate) struct Inputs {
    project: String,
    store: Store,
    lookup: Lookup,
    suggestion: Option<String>,
    profile: Option<Arc<Profile>>,
    waiting: Vec<String>,
    last_verify: Option<VerifyReport>,
    refusal: Option<String>,
    restored: Option<String>,
    scripts: Option<String>,
    plan: Option<PlanInputs>,
}

impl Inputs {
    pub(crate) fn gather(source: &ProfileLaneSource, project: &str) -> Self {
        let profiles = source.profiles();
        let lookup = profiles.lookup(project);
        let master = source.master_values(project);
        let suggestion = master.as_ref().and_then(|(_, at)| {
            let host = source.machine_tokens().host.clone();
            let (_, label) = profile_choices(at, &*source.facts(), &host)
                .into_iter()
                .next()?;
            label
                .contains("(matches this host)")
                .then(|| format!("suggested for this host: {label}"))
        });
        let profile = master
            .as_ref()
            .and_then(|(active, at)| at.profiles.get(&active.slug).cloned());
        let refusal = source
            .repos()
            .state_value(project, LAST_REFUSAL_KEY)
            .as_ref()
            .and_then(refusal_line);
        let restored = source
            .repos()
            .state_value(project, bongos_project_profile::exporter::RESTORED_NOTE_KEY)
            .and_then(|value| value.as_str().map(str::to_string));
        Self {
            project: project.to_string(),
            store: profiles.store().clone(),
            lookup,
            suggestion,
            profile,
            waiting: source.all_waiting_for_stop(project),
            last_verify: profiles.last_verify(project),
            refusal,
            restored,
            scripts: source.script_status(project),
            plan: PlanInputs::of(source, project),
        }
    }

    /// Reads the store and the machine and makes the text. Blocks: runs off the main thread.
    pub(crate) fn text(mut self) -> String {
        let mut out = String::new();
        out.push_str(&format!("{TITLE} of {}\n\n", self.project));
        let Some(active) = self.lookup.active.clone() else {
            match &self.lookup.warning {
                Some(warning) => out.push_str(&format!("Warning: {warning}\n")),
                None => out.push_str(&format!("{NO_ACTIVE}\n")),
            }
            self.others(&mut out, None);
            self.tail(&mut out);
            return out;
        };
        out.push_str(&format!(
            "Active project profile: {} ({})\n",
            active.name, active.slug
        ));
        out.push_str(&format!(
            "  Values come from project profile {}, then the project's defaults, then your \
             settings, then the app default.\n",
            active.name
        ));
        if let Some(suggestion) = &self.suggestion {
            out.push_str(&format!("  {suggestion}\n"));
        }
        out.push('\n');

        let manifest = match self.store.read_manifest(&self.project, &active.slug) {
            Ok(manifest) => manifest,
            Err(error) => {
                out.push_str(&format!("The install record cannot be read: {error:#}\n"));
                None
            }
        };
        Self::installed(&mut out, manifest.as_ref());

        out.push_str("\nLast verify:\n");
        match &self.last_verify {
            Some(report) => {
                for line in report_text(&self.project, report).lines() {
                    out.push_str(&format!("  {line}\n"));
                }
            }
            None => out.push_str("  none yet\n"),
        }
        out.push_str(&format!("  {VERIFY_LINE}\n"));

        let mut protected = Vec::new();
        out.push_str("\nEffective values:\n");
        match &self.profile {
            Some(profile) => {
                let (lines, keys) = effective_values(profile);
                if lines.is_empty() {
                    out.push_str("  none set by this project profile\n");
                }
                for line in lines {
                    out.push_str(&line);
                    out.push('\n');
                }
                protected = keys;
            }
            None => out.push_str("  master is not read yet\n"),
        }

        let changes = self.plan.take().map(PlanInputs::changes);
        out.push_str("\nChanges:\n");
        match changes.as_ref().and_then(Changes::summary) {
            Some(summary) => {
                out.push_str(&format!("  {summary}\n"));
                out.push_str("  project profile: show changes lists them\n");
            }
            None => out.push_str("  nothing differs from what is installed\n"),
        }
        match &self.scripts {
            Some(status) => out.push_str(&format!("  {status}\n")),
            None => out.push_str("  scripts are as you confirmed them\n"),
        }

        if !self.waiting.is_empty() {
            out.push_str("\nWaiting for stop:\n");
            for line in &self.waiting {
                out.push_str(&format!("  {line}\n"));
            }
        }
        if !protected.is_empty() {
            out.push_str("\nProtected keys:\n");
            for line in &protected {
                out.push_str(&format!("  {line}\n"));
            }
        }
        self.others(&mut out, Some(&active.slug));
        self.tail(&mut out);
        out
    }

    fn installed(out: &mut String, manifest: Option<&Manifest>) {
        let Some(manifest) = manifest else {
            out.push_str("Not installed on this machine.\n");
            return;
        };
        out.push_str(&format!("Installed {}\n", manifest.installed_at));
        for entry in &manifest.entries {
            let mut line = format!(
                "  {}: {} {}",
                entry.id,
                entry.kind.label(),
                state_text(entry.state)
            );
            if let Some(message) = &entry.message {
                line.push_str(&format!(" ({message})"));
            }
            out.push_str(&line);
            out.push('\n');
        }
    }

    /// The other project profiles installed here.
    fn others(&self, out: &mut String, active: Option<&str>) {
        let slugs = self
            .store
            .installed_slugs(&self.project)
            .unwrap_or_default();
        let others: Vec<&String> = slugs
            .iter()
            .filter(|slug| Some(slug.as_str()) != active)
            .collect();
        if others.is_empty() {
            return;
        }
        out.push_str("\nOther installed project profiles:\n");
        for slug in others {
            out.push_str(&format!("  {slug}\n"));
        }
    }

    fn tail(&self, out: &mut String) {
        if let Some(note) = &self.restored {
            out.push_str(&format!("\n{note}\n"));
        }
        if let Some(refusal) = &self.refusal {
            out.push_str(&format!("\n{refusal}\n"));
        }
    }
}

/// The view of the status of the project profile of one project.
pub struct ProjectProfileView {
    project: String,
    source: ProfileLaneSource,
    buffer: Entity<Buffer>,
    editor: Entity<Editor>,
    refreshing: Task<()>,
    verifying: Option<Task<()>>,
}

impl EventEmitter<()> for ProjectProfileView {}

impl ProjectProfileView {
    pub fn new(
        source: ProfileLaneSource,
        project: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local("", cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_read_only(true);
            editor
        });
        let mut view = Self {
            project,
            source,
            buffer,
            editor,
            refreshing: Task::ready(()),
            verifying: None,
        };
        view.refresh(cx);
        view
    }

    /// The text of the view now.
    pub fn text(&self, cx: &App) -> String {
        self.buffer.read(cx).text()
    }

    /// Reads everything again.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        let inputs = Inputs::gather(&self.source, &self.project);
        let making = cx.background_spawn(async move { inputs.text() });
        self.refreshing = cx.spawn(async move |this, cx| {
            let text = making.await;
            this.update(cx, |this, cx| {
                this.buffer
                    .update(cx, |buffer, cx| buffer.set_text(text, cx));
                cx.notify();
            })
            .ok();
        });
    }

    /// `v`: verifies the active project profile, then reads everything again.
    pub fn verify(&mut self, cx: &mut Context<Self>) {
        let verifying = self.source.verify(&self.project, VerifyScope::Fast, cx);
        self.verifying = Some(cx.spawn(async move |this, cx| {
            verifying.await;
            this.update(cx, |this, cx| this.refresh(cx)).ok();
        }));
    }
}

impl Render for ProjectProfileView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context(KEY_CONTEXT)
            .on_action(
                cx.listener(|this, _: &project_profile_status::VerifyNow, _, cx| this.verify(cx)),
            )
            .size_full()
            .child(self.editor.clone())
    }
}

impl Focusable for ProjectProfileView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for ProjectProfileView {
    type Event = ();

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("project-profile-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        TITLE.into()
    }
}

/// `project profile: status` for `project`: opens the view in the active pane.
pub(crate) fn open(
    project: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = global_source(cx) else {
        crate::actions::show_toast(workspace, bongos_project_profile::dump::OFF_MESSAGE, cx);
        return;
    };
    let view = cx.new(|cx| ProjectProfileView::new(source, project, window, cx));
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}

/// The "Project profile" section of the Lanes view: the active project profile, the last
/// refused start and the values waiting for a lane to stop, for each open project.
struct ProfileSection;

impl LanesViewSection for ProfileSection {
    fn key_context(&self) -> &'static str {
        SECTION_CONTEXT
    }

    fn title(&self) -> String {
        TITLE.to_string()
    }

    fn shown(&self, cx: &App) -> bool {
        global_source(cx).is_some()
    }

    fn rows(&self, cx: &App) -> Vec<String> {
        let Some(source) = global_source(cx) else {
            return Vec::new();
        };
        let projects: Vec<String> = bongos_work::OpenProjectRepos::listed(cx)
            .iter()
            .map(|loaded| loaded.repo().location().id.clone())
            .collect();
        section_rows(&source, &projects)
    }
}

/// The rows of the Lanes view section for `projects`.
pub(crate) fn section_rows(source: &ProfileLaneSource, projects: &[String]) -> Vec<String> {
    let mut rows = Vec::new();
    let single = projects.len() == 1;
    for project in projects {
        let Some(active) = source.profiles().active(project) else {
            continue;
        };
        let mut line = format!("project profile {}", active.name);
        if !single {
            line.push_str(&format!(" ({project})"));
        }
        if let Some(refusal) = source
            .repos()
            .state_value(project, LAST_REFUSAL_KEY)
            .as_ref()
            .and_then(refusal_line)
        {
            line.push_str(&format!("; {refusal}"));
        }
        rows.push(line);
        rows.extend(source.all_waiting_for_stop(project));
    }
    rows
}
