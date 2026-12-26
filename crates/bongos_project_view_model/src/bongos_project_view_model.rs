//! The pure model of the project view: how a project is named, which view is showing, the text of
//! the empty states, and the label of a checkout. It reads the work tree it is given and nothing
//! else: no file system, no globals, and the time only through a [`Clock`].

pub mod checkout;
pub mod clock;
pub mod empty;
pub mod names;
pub mod rows;
pub mod view_kind;

pub use checkout::{CheckoutKind, CheckoutLabel, RepoRef, checkout_label};
pub use clock::{Clock, FixedClock, SystemClock};
pub use empty::{DEFAULT_ADD_TASK_KEY, no_repositories_text, no_tasks_lines};
pub use names::project_name;
pub use rows::{ProjectRow, freshness_text, project_rows};
pub use view_kind::ViewKind;
