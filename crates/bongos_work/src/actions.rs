//! The `task`, `todo`, `project`, `artifact` and `work` actions that take a task or todo chosen by name. The namespace `task` is
//! shared with Zed's task runner (`task::Spawn`, `task::Rerun`); no name collides. Each action
//! opens the pickers and prompts it needs, so none carries data.

/// Actions in the `task` namespace.
pub mod task {
    use gpui::actions;

    actions!(
        task,
        [
            /// Asks for a goal and creates a task from it. Only the goal is required.
            New,
            /// Picks a task and asks for the goal of a new task under it.
            NewChild,
            /// Picks a task and completes its current todo.
            Advance,
            /// Picks a task and completes its ships todo although the task it is stacked on is
            /// not Done, leaving a marker.
            AdvanceOverride,
            /// Picks a task and marks it done, whatever its todos, unless a done hold source
            /// refuses.
            Complete,
            /// The same as `task: complete`, kept as an alias.
            Close,
            /// Picks a task and cancels it. A group with open tasks asks first.
            #[action(name = "Drop")]
            DropTask,
            /// Picks a closed or cancelled task and opens it again.
            Reopen,
            /// Picks a task and changes its goal and kind.
            Edit,
            /// Asks for an activity and a goal and creates a one-off task under that activity.
            NewOneOff,
            /// Picks a task, a sibling and the kind of edge (after or stacked on) from the task
            /// to it.
            AddEdge,
            /// Picks a task and one of its edges and removes it.
            RemoveEdge,
            /// Picks a blocked task and shows which tasks hold it back.
            ShowBlockers,
            /// Picks a task and one of its edges and sets how far the sibling must get before
            /// the edge unblocks.
            SetUnblockPoint,
            /// Picks a leaf task and sets whether a merged PR completes its ships todo.
            SetMergeShip,
            /// Picks a stacked task and points it at another sibling, or at main.
            Retarget,
            /// Picks a stacked task that needs a rebase and marks its parent's current head as
            /// seen, so it stops being flagged until the parent's branch moves again.
            ClearRebase,
            /// Picks a leaf task and sets its result: a PR, document, link or other.
            SetResult,
            /// Picks a task with a result and clears it.
            ClearResult,
            /// Picks a leaf task and moves its work into a new child, making the task a group.
            /// Asks first.
            Split,
            /// Picks a task and a task to move it under. Asks first.
            Move,
            /// Picks a task and a project and moves it to the top level of that project. Asks
            /// first. A task of a project repository moves with every task under it to another
            /// project repository, under a task picked there, after a preview of the move.
            MoveToProject,
            /// Picks a task and an activity and files it as a one-off. Asks first. A task of a
            /// project repository moves like `task: move to project`, to the one-offs project.
            MakeOneOff,
            /// Picks an open leaf (pr-ship, pr-merge, spike, babysit or review) and creates its
            /// branch and worktree in its repository, then runs the repository's setup command
            /// there. A babysit task asks which of its PRs to check out; a review task checks out
            /// its PR.
            Start,
            /// Picks a task and switches the window to its worktree, or to its directory for a
            /// group or a leaf with no worktree. The workspace left behind stays open in the same
            /// window with its unsaved buffers, neither saved nor closed.
            Focus,
            /// Clears the focused task and goes back to the workspace that was active before the
            /// first focus, when focus left it.
            Unfocus,
            /// Picks a task with a worktree and adds the worktree as a folder of this workspace.
            OpenWorktree,
            /// Picks a task whose result is a PR and opens it in the browser.
            OpenPr,
            /// Makes the group at point own one branch for its children: asks for the branch name
            /// and how it lands. Hidden while `task_groups.branches` is off.
            OwnBranch,
            /// Asks for the branch of the group at point to be brought up to date with its base.
            /// Hidden while `task_groups.branches` is off.
            UpdateGroupBranch,
            /// Asks for the finish run of the group at point once every child is done, landed or
            /// cancelled; retakes a failed design or finish. Hidden while `task_groups.branches`
            /// is off.
            ShipGroup,
            /// Opens the pull request of the group at point, or says why it has none. Hidden while
            /// `task_groups.branches` is off.
            OpenGroupPullRequest,
            /// Picks a task and copies the path of its worktree, or of its directory when it has
            /// no worktree.
            CopyPath,
            /// Picks a task and sets the visibility its new files get: shared, or human-only
            /// (left out of what chat sessions are told).
            SetDefaultVisibility,
            /// Opens a new `untitled-<n>.md` document in the directory of the focused task, or of
            /// a task picked by name when none is focused. Starts nothing else.
            Think,
            /// Picks a task (the focused one when there is one) and a mode to work it in: chat
            /// (`chat: new`), run (`workflow: run`), manual (focuses its worktree or directory)
            /// or thinking (`task: think`). Chat and run say which feature provides them when
            /// it is not there yet.
            Mode,
            /// Shows everything about a task in a tab: goal, state, documents, todos, children,
            /// edges and the sections other features add. Acts on the task at point, else the
            /// focused task, else asks.
            ShowDetails,
            /// Debug builds only: writes the lines of the details of a task to
            /// `task-details.txt` in the logs directory.
            DumpDetails,
        ]
    );
}

/// Actions of the task details tab.
pub mod task_detail {
    use gpui::actions;

    actions!(
        task_detail,
        [
            /// Reads the task again and rebuilds the lines.
            Refresh,
            /// Shows or hides the sources behind the rows of the sections that have them.
            ToggleSources,
        ]
    );
}

/// Actions in the `todo` namespace.
pub mod todo {
    use gpui::actions;

    actions!(
        todo,
        [
            /// Picks a task and adds a todo to the end of its list.
            Add,
            /// Picks a task and a todo and removes it.
            Remove,
            /// Picks a task and an open todo and skips it.
            Skip,
            /// Picks a task and a todo that is done or skipped and opens it again.
            Reopen,
            /// Picks a task and a todo and moves it to another place in the list.
            Move,
            /// Picks a task and a todo and sets the workflow a run of it starts.
            SetWorkflow,
            /// Picks a task and a todo and sets its role: produces-branch, ships or none.
            SetRole,
            /// Picks a task and an open todo and marks it as begun.
            Start,
            /// Picks a task, a todo and a task the todo's text mentions, and records that the
            /// todo does not depend on it.
            MarkNotADependency,
        ]
    );
}

/// Actions in the `project` namespace. Zed's `projects` namespace is a different one.
pub mod project {
    use gpui::actions;

    actions!(
        project,
        [
            /// Asks for a name and creates the project.
            New,
            /// Asks the questions of `project: new` that come after the name about the focused
            /// project, or one picked, each with its current answer, and writes only the
            /// answers given. Never creates a project or touches its notes.
            SetUp,
            /// Picks a project and archives it.
            Archive,
            /// Picks an archived project and brings it back.
            Unarchive,
            /// Picks a project and opens its directory as a folder in this workspace.
            OpenFolder,
            /// Removes a project from this machine: shows what it deletes and keeps, asks, then
            /// lets this window go of the project and deletes it. Not in the command palette
            /// yet, and without a key binding.
            Remove,
            /// Picks a project and shows its view, like `project: open`.
            Focus,
            /// Asks for a name, makes a working copy of the project repository from the
            /// verified commit and opens it in a new window.
            Edit,
            /// Picks an open working copy and opens it in a new window.
            OpenWorkingCopy,
            /// Picks an open working copy and, after asking, deletes it and its branch.
            Abandon,
            /// Opens the project repository's definitions, master, in a new window.
            OpenRepository,
            /// Lands the working copy of the current buffer, or one picked: commits what is
            /// uncommitted, rebases on master, checks, queues and fast-forwards master.
            Land,
            /// Runs the landing checks on the working copy of the current buffer, or one
            /// picked, without landing it.
            Check,
            /// Approves a change waiting for a person (the working copy of the current buffer,
            /// or one picked), or the outside commit on master once its checks passed.
            Approve,
            /// Shows the project repository's changes in sections (waiting, landed,
            /// abandoned), with a key for each thing to do to the one selected: `d` its diff
            /// in terms of tasks, `D` its git diff, `o` check it out, `r` resolve a split
            /// master, `a` approve, `k` abandon, `l` land, `R` revert a landed change.
            ShowChanges,
            /// Shows the changes that landed or were abandoned, newest first, through a
            /// filter: by task, by kind of author, by date, landed or abandoned.
            ShowHistory,
            /// Picks a landed change and makes a new change that undoes it. The revert goes
            /// through the checks and lands like any change; history is never rewritten.
            Revert,
            /// Resolves a split master (master was changed outside bongos while a change was
            /// landing), keeping bongos' state.
            ResolveSplit,
            /// Shows the backup of the project's state in a read-only buffer: the last
            /// snapshot, the last push, the interval, the remote, unpushed snapshots, withheld
            /// values, orphan state and the run record copy.
            BackupStatus,
            /// Takes a snapshot of the project's state at once and pushes it to the remote.
            BackupNow,
            /// Adds a project repository that already exists: a project or repository folder
            /// on this machine, or a remote address cloned into a new project folder. Checks
            /// master, sets its verified commit, and says when a snapshot is there to restore.
            AddExisting,
            /// Rebuilds the project's live state from the newer of this machine's and the
            /// remote's snapshot, after showing what it replaces and asking. Refuses while work
            /// runs, and keeps the replaced state so a wrong restore can be undone.
            Restore,
            /// Like `project: restore`, from a snapshot or replaced state picked from a list:
            /// this machine's, the remote's, and the states earlier restores kept.
            RestoreFrom,
            /// Copies an old-format project, picked from a list, into a new project repository:
            /// shows what it will make and asks first. The old folder is only read; afterwards
            /// it is hidden from the Work view. Never runs by itself.
            Convert,
            /// Like `project: convert`, for every old-format project not converted yet (the old
            /// one-offs among them), after one preview and one question.
            ConvertAll,
            /// Shows the line naming this machine's approval key, for the person at the
            /// keyboard, and copies it, to paste into `project: trust approval key` on another
            /// machine. Makes the key the first time.
            ShowApprovalKey,
            /// Asks for the line `project: show approval key` showed on another machine, checks
            /// it, and adds that key to the trusted approvers, signed by this machine's trusted
            /// key. A key already trusted is left as it is.
            TrustApprovalKey,
            /// Makes this machine's approval key when there is none and enrolls it as the root
            /// of the trusted approvers when they have no root yet.
            EnrollApprovalKey,
            /// Accepts the trusted approvers' current root, which must be this machine's
            /// approval key, as the pinned root. The only way to change the pinned root.
            ReEnrollApprovalRoot,
            /// Asks for the id of a trusted approval key and retires it, signed by this
            /// machine's trusted key. The key stays listed.
            RetireApprovalKey,
            /// Asks for the pairing request line a machine without an approval key store
            /// showed, shows the project, change, approver and code it names, and on yes signs
            /// the approval with this machine's key (made the first time) and shows the response
            /// line to paste back there.
            ConfirmPairing,
            /// Asks what to grant (one open change, or every change by a person or by an
            /// agent), signs the grant with this machine's key, valid for a day, and sends it to
            /// the host. With no key for the person here it offers to pair. Unbound.
            GrantApproval,
            /// Lists the project's live approval grants and revokes the one picked. Unbound.
            RevokeApprovalGrant,
            /// Walks every landing of the project again in the background, with a progress
            /// line, and opens a read-only buffer with the counts, the failing approvals, then
            /// the weaker and the pre-feature ones. Keeps the result for the landing view's
            /// warning. Bound to `C-c w g V` in the emacs keymap.
            VerifyApprovals,
            /// Stops the running `project: verify approvals`; its buffer says the result is
            /// partial. Unbound.
            CancelVerifyApprovals,
            /// Writes the approvals of every landing of the project to a file in the data
            /// directory and opens it, and writes the verify buffer, the landing view and the
            /// history as text to `approvals.txt` in the logs directory. Unbound.
            DumpApprovals,
            /// Shows the project's authority in a read-only buffer: the system, the handoff
            /// number, the remote, the engines with a ledger on it and when each last wrote,
            /// and for a flip of the authority nobody confirmed, what to do about it. Hidden
            /// and refused while `project_authority.enabled` is off. Bound to `ctrl-c w g p`.
            ShowAuthority,
            /// Hands the project's authority over to another system. Hidden and refused while
            /// `project_authority.enabled` is off. Bound to `ctrl-c w g H`.
            HandOverAuthority,
            /// Reads the remote's shared state again and says what changed; under the local
            /// authority there is nothing to refresh. Hidden and refused while
            /// `project_authority.enabled` is off. Bound to `ctrl-c w g f`.
            RefreshFromRemote,
            /// Breaks a lock another engine holds on the remote. Hidden and refused while
            /// `project_authority.enabled` is off. Bound to `ctrl-c w g u`.
            BreakLock,
            /// Lists the projects in the `*Projects*` buffer.
            List,
            /// Opens a project's view, asking which when none is named.
            Open,
            /// Shows the view of the project of the active workspace, the focused task or one
            /// picked.
            View,
        ]
    );

    /// Opens a repository of the project in its own workspace, asking which when it has several;
    /// with `worktree` set, focuses the focused task's worktree instead.
    #[derive(
        Clone, Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action,
    )]
    #[action(namespace = project)]
    #[serde(deny_unknown_fields)]
    pub struct Code {
        /// Whether to open the worktree rather than the project folder.
        #[serde(default)]
        pub worktree: bool,
    }
}

/// Actions in the `work` namespace.
pub mod work {
    use gpui::actions;

    actions!(
        work,
        [
            /// Picks a folder, asks for a name and a setup command, and adds the repository to
            /// `work.repositories` in the user settings.
            AddRepository,
            /// Shows the Work view in a window on the left.
            Show,
            /// In the Work panel, goes up one level (to the group the shown tasks are in).
            Up,
            /// In the Work panel, expands the selected row to show its todos and artifacts, or
            /// folds it again.
            ToggleRow,
            /// In the Work panel, picks a todo name and shows only tasks whose current todo is
            /// that; "Any todo" clears it.
            FilterTodo,
            /// In the Work panel, picks a kind and shows only tasks of it; "Any kind" clears it.
            FilterKind,
            /// In the Work panel, opens or folds the Stale section of the top level: open items
            /// with no activity for the stale threshold.
            ShowStale,
            /// In the Work panel, opens or folds the Closed section of the top level: items that
            /// are done, cancelled or archived.
            ShowClosed,
            /// In the Work panel, draws the group shown as a graph of boxes and arrows, or lists
            /// it again. Enter on a box drills into it or focuses it.
            Graph,
        ]
    );

    /// Asks for the worktree root of a repository (picked by name unless `repository` names
    /// one) and writes it as that entry's `worktree_root` in the user settings. Empty input
    /// clears it, so the repository uses `work.default_worktree_root`.
    #[derive(
        Clone, Debug, Default, PartialEq, serde::Deserialize, schemars::JsonSchema, gpui::Action,
    )]
    #[action(namespace = work)]
    #[serde(deny_unknown_fields)]
    pub struct EditWorktreeRoot {
        /// The name of the repository, as in `work.repositories`.
        #[serde(default)]
        pub repository: Option<String>,
    }

    #[cfg(debug_assertions)]
    actions!(
        work,
        [
            /// Debug builds only: writes what a chat session on the focused task would be told
            /// to `work-session-context.json` in the logs directory.
            DumpSessionContext,
            /// Debug builds only: writes the rows of the level the Work panel shows to
            /// `work-view.txt` in the logs directory.
            DumpView,
            /// Debug builds only: writes the repository overview and the store's counters to
            /// `work-repositories.txt` in the logs directory.
            DumpRepositories,
        ]
    );
}

/// Actions in the `artifact` namespace: the files of a task and whether chat sessions are told
/// about them.
pub mod artifact {
    use gpui::actions;

    actions!(
        artifact,
        [
            /// Picks a task and one of its shared artifacts and makes it human-only: chat
            /// sessions are no longer told about it.
            Hide,
            /// Picks a task and one of its human-only artifacts and shares it.
            Share,
            /// Picks a task and makes every artifact of it human-only.
            HideAll,
            /// Picks a task and shares every artifact of it.
            ShareAll,
            /// Picks a task and asks for a URL and a title, and adds a link to that document
            /// (such as a Notion page) to the task's artifacts.
            Link,
        ]
    );
}
