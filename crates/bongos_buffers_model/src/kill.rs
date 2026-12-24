use crate::id::BufferId;

/// What killing a buffer would lose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KillCheck {
    /// Nothing to lose.
    Clean,
    /// The buffer has unsaved changes.
    Modified,
    /// A live process runs in the buffer; the string says why it matters.
    Live(String),
}

/// The question to ask before killing a buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KillPrompt {
    /// Ask nothing.
    None,
    /// Offer save, discard or cancel; the default answer is cancel.
    SaveDiscardCancel,
    /// Ask a yes or no question.
    YesOrNo {
        /// The question text.
        text: String,
    },
}

impl KillCheck {
    /// The question this check calls for.
    pub fn prompt(&self) -> KillPrompt {
        match self {
            KillCheck::Clean => KillPrompt::None,
            KillCheck::Modified => KillPrompt::SaveDiscardCancel,
            KillCheck::Live(reason) => KillPrompt::YesOrNo {
                text: format!("{reason}; kill buffer anyway? "),
            },
        }
    }
}

/// An answer to a `KillPrompt`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Save first when the buffer is modified, then kill it.
    Yes,
    /// Kill without saving.
    Discard,
    /// Keep this buffer and stop the plan.
    Cancel,
}

/// Steps through killing many buffers, asking once per buffer in order.
/// Clean buffers are killed without a question. A cancel stops the plan.
#[derive(Clone, Debug)]
pub struct KillPlan {
    pending: Vec<(BufferId, KillCheck)>,
    next: usize,
    killed: Vec<BufferId>,
    to_save: Vec<BufferId>,
    cancelled: bool,
}

impl KillPlan {
    /// Builds a plan over `buffers`, in the order given.
    pub fn for_buffers(buffers: Vec<(BufferId, KillCheck)>) -> Self {
        let mut plan = Self {
            pending: buffers,
            next: 0,
            killed: Vec::new(),
            to_save: Vec::new(),
            cancelled: false,
        };
        plan.skip_clean();
        plan
    }

    fn skip_clean(&mut self) {
        while !self.cancelled {
            match self.pending.get(self.next) {
                Some((id, KillCheck::Clean)) => {
                    self.killed.push(*id);
                    self.next += 1;
                }
                _ => break,
            }
        }
    }

    /// The buffer awaiting an answer and its question, or `None` when the
    /// plan is finished or cancelled.
    pub fn next_question(&self) -> Option<(BufferId, KillPrompt)> {
        if self.cancelled {
            return None;
        }
        self.pending
            .get(self.next)
            .map(|(id, check)| (*id, check.prompt()))
    }

    /// Records the answer for the pending buffer and moves on. `Yes` and
    /// `Discard` kill it (`Yes` also marks a modified buffer to be saved
    /// first); `Cancel` stops the plan. Does nothing when no question is
    /// pending.
    pub fn answer(&mut self, answer: Answer) {
        if self.cancelled {
            return;
        }
        let Some((id, check)) = self.pending.get(self.next).cloned() else {
            return;
        };
        match answer {
            Answer::Cancel => {
                self.cancelled = true;
                return;
            }
            Answer::Yes => {
                if check == KillCheck::Modified {
                    self.to_save.push(id);
                }
                self.killed.push(id);
            }
            Answer::Discard => self.killed.push(id),
        }
        self.next += 1;
        self.skip_clean();
    }

    /// Buffers to kill so far, in order.
    pub fn killed(&self) -> &[BufferId] {
        &self.killed
    }

    /// Killed buffers that must be saved before they are killed.
    pub fn to_save(&self) -> &[BufferId] {
        &self.to_save
    }

    /// Whether the plan was stopped by a cancel.
    pub fn is_cancelled(&self) -> bool {
        self.cancelled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(n: u64) -> BufferId {
        BufferId::new(n)
    }

    #[test]
    fn each_kill_check_gives_its_prompt() {
        assert_eq!(KillCheck::Clean.prompt(), KillPrompt::None);
        assert_eq!(KillCheck::Modified.prompt(), KillPrompt::SaveDiscardCancel);
        assert_eq!(
            KillCheck::Live("gradle is running".into()).prompt(),
            KillPrompt::YesOrNo {
                text: "gradle is running; kill buffer anyway? ".into()
            }
        );
    }

    #[test]
    fn kill_many_plan_stops_at_a_cancel() {
        let mut plan = KillPlan::for_buffers(vec![
            (b(1), KillCheck::Clean),
            (b(2), KillCheck::Modified),
            (b(3), KillCheck::Live("busy".into())),
            (b(4), KillCheck::Modified),
            (b(5), KillCheck::Clean),
        ]);
        assert_eq!(plan.killed(), &[b(1)]);
        assert_eq!(
            plan.next_question(),
            Some((b(2), KillPrompt::SaveDiscardCancel))
        );
        plan.answer(Answer::Yes);
        assert_eq!(plan.to_save(), &[b(2)]);
        assert!(matches!(plan.next_question(), Some((id, _)) if id == b(3)));
        plan.answer(Answer::Yes);
        assert!(matches!(plan.next_question(), Some((id, _)) if id == b(4)));
        plan.answer(Answer::Cancel);
        assert!(plan.is_cancelled());
        assert_eq!(plan.next_question(), None);
        assert_eq!(plan.killed(), &[b(1), b(2), b(3)]);
        plan.answer(Answer::Yes);
        assert_eq!(plan.killed(), &[b(1), b(2), b(3)]);
    }

    #[test]
    fn kill_many_plan_finishes_without_cancel() {
        let mut plan =
            KillPlan::for_buffers(vec![(b(1), KillCheck::Modified), (b(2), KillCheck::Clean)]);
        plan.answer(Answer::Discard);
        assert_eq!(plan.next_question(), None);
        assert_eq!(plan.killed(), &[b(1), b(2)]);
        assert!(plan.to_save().is_empty());
    }
}
