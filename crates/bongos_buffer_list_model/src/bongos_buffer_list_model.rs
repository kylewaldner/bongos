//! Pure model for the rows of the buffer list: the text of each column,
//! window visibility labels, last-visited text and task lookup. No editor,
//! clock or file dependencies.

pub mod columns;
pub mod listing;

pub use columns::{
    Columns, Mark, ProjectInput, RowInput, TaskLabel, TaskWorktree, Windows, columns,
    last_visited_text, row_path, task_for,
};
pub use listing::{Anchor, Filters, GroupKey, Line, ListState, Listing, Shown, Sort, build};
