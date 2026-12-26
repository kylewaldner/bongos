//! The model of the project view: how a project is named, which view is showing, the text of the
//! empty states, the label of a checkout, the rows of the repositories list and the note groups of
//! a project. It reads the work
//! tree it is given and nothing else, with two exceptions: `git_head` and the path check of
//! `repositories` read the file system. No globals, and the time only through a [`Clock`].

pub mod checkout;
pub mod clock;
pub mod empty;
pub mod git_head;
pub mod names;
pub mod notes;
pub mod repositories;
pub mod rows;
pub mod view_kind;

pub use checkout::{CheckoutKind, CheckoutLabel, RepoRef, checkout_label};
pub use clock::{Clock, FixedClock, SystemClock};
pub use empty::{DEFAULT_ADD_TASK_KEY, no_repositories_text, no_tasks_lines};
pub use git_head::Head;
pub use names::project_name;
pub use notes::{NoteGroup, NoteOwner, NoteRow, note_groups};
pub use repositories::{
    DeclaredRepo, Problem, RepositoryRow, RowKind, declared_of, repository_rows,
};
pub use rows::{ProjectRow, freshness_text, project_rows};
pub use view_kind::ViewKind;
