//! The actions of the `repository` namespace.

use gpui::actions;

actions!(
    repository,
    [
        /// Lists the trees of the focused task in each of its repositories: the primary checkout,
        /// the task branch and worktree, the lane tree, the run's trees and the last merge.
        ShowTrees,
        /// Reads the trees of the task again.
        RefreshTrees,
    ]
);
