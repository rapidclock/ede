//! Selections to restore when a tab's edits are undone or redone.

use crate::text::Selections;
use std::collections::VecDeque;

/// The selection sets before and after each retained edit of one tab.
///
/// Undone edits stay in place after `done` until a new edit replaces them, so
/// Undo and Redo move a position instead of copying between two stacks. The
/// document retains at most `StorageLimits::undo_transactions` edits, and
/// [`Self::record`] forgets the views of the edits it prunes, so the queue's
/// capacity never passes the next power of two. That bound is part of
/// [`TAB_CHARGE`](super::TAB_CHARGE).
#[derive(Clone, Debug, Default, PartialEq)]
pub(in crate::editor) struct UndoViews {
    /// Every retained edit, oldest first: applied ones, then undone ones.
    steps: VecDeque<(Selections, Selections)>,
    /// How many of `steps` are applied, that is, can be undone.
    done: usize,
}

impl UndoViews {
    /// Record a new edit. It replaces the undone edits, and the views of the
    /// `pruned` oldest edits, which the document no longer retains, are dropped.
    pub(in crate::editor) fn record(&mut self, before: Selections, after: Selections, pruned: u64) {
        self.steps.truncate(self.done);
        self.steps.push_back((before, after));
        let pruned = usize::try_from(pruned).unwrap_or(usize::MAX);
        self.steps.drain(..pruned.min(self.steps.len()));
        self.done = self.steps.len();
    }

    /// Step back over the newest applied edit and return the selections it
    /// started from, or `None` when no view was recorded for it.
    pub(in crate::editor) fn undo(&mut self) -> Option<Selections> {
        self.done = self.done.checked_sub(1)?;
        Some(self.steps[self.done].0.clone())
    }

    /// Step forward over the oldest undone edit and return the selections it
    /// left, or `None` when no view was recorded for it.
    pub(in crate::editor) fn redo(&mut self) -> Option<Selections> {
        let (_, after) = self.steps.get(self.done)?;
        self.done += 1;
        Some(after.clone())
    }

    /// Forget every edit, as when the tab's document is replaced.
    pub(in crate::editor) fn clear(&mut self) {
        *self = Self::default();
    }

    /// Every step, and how many of them are applied, for storing them.
    pub(super) fn parts(&self) -> (&VecDeque<(Selections, Selections)>, usize) {
        (&self.steps, self.done)
    }

    /// The views that [`Self::parts`] gave, or `None` when more steps are said
    /// to be applied than there are.
    pub(super) fn from_parts(
        steps: VecDeque<(Selections, Selections)>,
        done: usize,
    ) -> Option<Self> {
        (done <= steps.len()).then_some(Self { steps, done })
    }

    /// How many edits can be undone with their selections.
    #[cfg(test)]
    pub(in crate::editor) fn undoable(&self) -> usize {
        self.done
    }

    /// Heap bytes held by the queue itself. The extra selections of
    /// multi-caret edits are separate allocations.
    #[cfg(test)]
    pub(super) fn heap_bytes(&self) -> usize {
        self.steps.capacity() * size_of::<(Selections, Selections)>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Position;

    fn at(caret: u64) -> Selections {
        Position {
            caret,
            anchor: caret,
        }
        .into()
    }

    /// Undo and Redo walk the same steps, a new edit replaces the undone
    /// ones, and pruned edits lose their views oldest first.
    #[test]
    fn steps_follow_undo_redo_and_pruning() {
        let mut views = UndoViews::default();
        assert_eq!((views.undo(), views.redo()), (None, None));
        for n in 0..3 {
            views.record(at(n), at(n + 10), 0);
        }
        assert_eq!(views.redo(), None);
        assert_eq!(views.undo(), Some(at(2)));
        assert_eq!(views.undo(), Some(at(1)));
        assert_eq!(views.redo(), Some(at(11)));
        views.record(at(7), at(17), 0);
        assert_eq!((views.undoable(), views.redo()), (3, None));
        assert_eq!(views.undo(), Some(at(7)));
        assert_eq!(views.redo(), Some(at(17)));
        views.record(at(8), at(18), 2);
        assert_eq!(views.undoable(), 2);
        assert_eq!(views.undo(), Some(at(8)));
        assert_eq!(views.undo(), Some(at(7)));
        assert_eq!(views.undo(), None);
        views.record(at(9), at(19), 1);
        assert_eq!(views.undoable(), 0);
        views.record(at(9), at(19), 0);
        views.clear();
        assert_eq!((views.undo(), views.redo()), (None, None));
    }
}
