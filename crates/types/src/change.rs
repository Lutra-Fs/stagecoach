//! Which durable changes occupy a slot in a reversible set.
use super::{calendar, MoveRecord, MoveState, OutboxRecord, SET_CAPACITY};

/// The typed outbox states. Stored as these strings (never `Expired`: a lapsed pending row
/// reads as expired without a write). The store validates transitions before persisting them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxState {
    /// Prepared and waiting for the person; still confirmable until `expires`.
    Pending,
    /// The claim committed and submission may be in flight. Never replayed.
    Sending,
    /// Submission accepted.
    Confirmed,
    /// Submission outcome unknown. Never replayed.
    Unverified,
    Discarded,
    Rejected,
    Saving,
    Saved,
    Deleting,
    Deleted,
}
impl OutboxState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sending => "sending",
            Self::Confirmed => "confirmed",
            Self::Unverified => "unverified",
            Self::Discarded => "discarded",
            Self::Rejected => "rejected",
            Self::Saving => "saving",
            Self::Saved => "saved",
            Self::Deleting => "deleting",
            Self::Deleted => "deleted",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "pending" => Self::Pending,
            "sending" => Self::Sending,
            "confirmed" => Self::Confirmed,
            "unverified" => Self::Unverified,
            "discarded" => Self::Discarded,
            "rejected" => Self::Rejected,
            "saving" => Self::Saving,
            "saved" => Self::Saved,
            "deleting" => Self::Deleting,
            "deleted" => Self::Deleted,
            _ => return None,
        })
    }
    /// An outcome that is not final and not merely waiting: a step whose backend answer
    /// never came, so the write may still be in flight. (`Pending` is not uncertain: it is
    /// waiting for the person, and discarding it is always safe.)
    pub fn is_uncertain(&self) -> bool {
        matches!(
            self,
            Self::Sending | Self::Saving | Self::Deleting | Self::Unverified
        )
    }
    /// Nothing more will happen to this row.
    pub fn is_final(&self) -> bool {
        matches!(
            self,
            Self::Confirmed | Self::Unverified | Self::Discarded | Self::Rejected | Self::Deleted
        )
    }
    /// A submission that went out or may have gone out; it can never be taken back.
    pub fn is_submitted(&self) -> bool {
        matches!(self, Self::Confirmed | Self::Unverified | Self::Sending)
    }
}
/// Persisted operation kind; set closure is a separate record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxKind {
    Draft,
    Send,
    Event,
}
impl OutboxKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Send => "send",
            Self::Event => "event",
        }
    }
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "draft" => Some(Self::Draft),
            "send" => Some(Self::Send),
            "event" => Some(Self::Event),
            _ => None,
        }
    }
}
/// Unified protective change view, ordered by a single durable creation sequence.
#[derive(Debug, Clone)]
#[expect(
    clippy::large_enum_variant,
    reason = "Owned receipt snapshots are passed by value; keep a single representation across persistence and undo."
)]
pub enum ChangeRecord {
    Move(MoveRecord),
    Calendar(calendar::CalendarChange),
    Outbox(OutboxRecord),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoSlot {
    Free,
    /// A pending write may still gain a reversal during reconciliation.
    Reserved,
    /// The undo walk can act on this record.
    Reversible,
    /// A completed reversal used a write in this set and cannot itself be reversed.
    Spent,
}

impl ChangeRecord {
    pub fn undo_slot(&self) -> UndoSlot {
        match self {
            Self::Move(m) => m.undo_slot(),
            Self::Calendar(c) => c.undo_slot(),
            Self::Outbox(row) => match row.state {
                OutboxState::Pending => UndoSlot::Reversible,
                OutboxState::Saved if row.kind == OutboxKind::Draft => UndoSlot::Reversible,
                OutboxState::Saving if row.kind == OutboxKind::Draft => UndoSlot::Reserved,
                _ => UndoSlot::Free,
            },
        }
    }
}

impl MoveRecord {
    pub fn undo_slot(&self) -> UndoSlot {
        if self.undone_by.is_some() {
            return UndoSlot::Free;
        }
        match self.state {
            MoveState::Executed if self.reverses.is_none() => UndoSlot::Reversible,
            MoveState::Executed => UndoSlot::Spent,
            MoveState::Intent | MoveState::Unverified => UndoSlot::Reserved,
            MoveState::Rejected => UndoSlot::Free,
        }
    }
}

impl calendar::CalendarChange {
    pub fn undo_slot(&self) -> UndoSlot {
        if self.rejected || self.undone_by.is_some() {
            return UndoSlot::Free;
        }
        let applied = matches!(
            self.mutation,
            Some(calendar::CalendarMutation::Applied { .. })
        );
        if self.reverses.is_some() && applied {
            UndoSlot::Spent
        } else if self.undo.is_some() {
            UndoSlot::Reversible
        } else if !applied
            && !self.involves_attendees()
            && self
                .proposed
                .as_ref()
                .is_some_and(|s| s.event.component == calendar::Component::Todo)
        {
            UndoSlot::Reserved
        } else {
            UndoSlot::Free
        }
    }
}

pub fn remaining_set_capacity(rows: &[ChangeRecord]) -> usize {
    SET_CAPACITY.saturating_sub(
        rows.iter()
            .filter(|r| r.undo_slot() != UndoSlot::Free)
            .count(),
    )
}
