//! The read-only buffer `project profile: validate` shows: one row for each problem with its
//! file and line, and `enter` on a row opens the file at that line.

use std::path::PathBuf;

use editor::Editor;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    WeakEntity, Window, div,
};
use language::{Buffer, Capability, Point};
use workspace::Workspace;
use workspace::item::Item;

pub mod project_profile_problems {
    use gpui::actions;

    actions!(
        project_profile_problems,
        [
            /// Opens the file of the problem on the cursor's row at its line.
            OpenProblem,
        ]
    );
}

/// The key context of the view.
pub const KEY_CONTEXT: &str = "ProjectProfileProblems";

pub struct ProblemsView {
    title: SharedString,
    /// (0-based row, file, 1-based line) of each problem.
    rows: Vec<(u32, PathBuf, usize)>,
    workspace: WeakEntity<Workspace>,
    buffer: Entity<Buffer>,
    editor: Entity<Editor>,
}

impl EventEmitter<()> for ProblemsView {}

impl ProblemsView {
    pub fn new(
        title: String,
        text: String,
        rows: Vec<(u32, PathBuf, usize)>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(text, cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_read_only(true);
            editor
        });
        Self {
            title: title.into(),
            rows,
            workspace,
            buffer,
            editor,
        }
    }

    /// The text of the view.
    pub fn text(&self, cx: &App) -> String {
        self.buffer.read(cx).text()
    }

    /// The file and 1-based line the problem on `row` names.
    pub fn target_on_row(&self, row: u32) -> Option<(PathBuf, usize)> {
        self.rows
            .iter()
            .find(|(at, _, _)| *at == row)
            .map(|(_, file, line)| (file.clone(), *line))
    }

    /// The row of the cursor.
    pub fn cursor_row(&self, cx: &mut Context<Self>) -> u32 {
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        })
    }

    /// Puts the cursor on the start of `row`.
    #[cfg(test)]
    pub(crate) fn put_cursor_on_row(
        &mut self,
        row: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            editor.go_to_singleton_buffer_point(Point::new(row, 0), window, cx)
        });
    }

    /// `enter`: opens the file of the problem on the cursor's row at its line.
    pub fn jump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.cursor_row(cx);
        let Some((file, line)) = self.target_on_row(row) else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    bongos_work::open_file_at_line(
                        file,
                        line.saturating_sub(1) as u32,
                        workspace,
                        window,
                        cx,
                    )
                })
                .ok();
        });
    }
}

impl Render for ProblemsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context(KEY_CONTEXT)
            .on_action(cx.listener(
                |this, _: &project_profile_problems::OpenProblem, window, cx| this.jump(window, cx),
            ))
            .size_full()
            .child(self.editor.clone())
    }
}

impl Focusable for ProblemsView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for ProblemsView {
    type Event = ();

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("profile-problems-mode"))
    }

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        self.title.clone()
    }
}
