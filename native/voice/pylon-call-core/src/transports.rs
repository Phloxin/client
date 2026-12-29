// Strict 4-transport ceiling enforced across a voice session.
//
// The committed SFU caps each voice session at 4 transports total:
//   1. Receive (all remote audio + video sinks)
//   2. Mic (microphone send)
//   3. Share (screen share video + share audio send)
//   4. Camera (webcam 2-layer simulcast send)
//
// Replacing a transport MUST close the old transport and wait for `TransportClosed` before
// creating its replacement so the session never briefly holds 5 transports.

use std::fmt;

use pylon_voice_signal::{Direction, LocalId, Ticket};

/// Maximum number of transports a single voice session may hold concurrently.
pub const MAX_TRANSPORTS: usize = 4;

/// Fixed logical slots matching the 4-transport budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransportSlot {
    Receive = 0,
    Mic = 1,
    Share = 2,
    Camera = 3,
}

impl TransportSlot {
    pub const ALL: [TransportSlot; MAX_TRANSPORTS] = [
        TransportSlot::Receive,
        TransportSlot::Mic,
        TransportSlot::Share,
        TransportSlot::Camera,
    ];

    pub fn direction(self) -> Direction {
        match self {
            TransportSlot::Receive => Direction::Receive,
            TransportSlot::Mic | TransportSlot::Share | TransportSlot::Camera => Direction::Send,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// Lifecycle state of one transport slot on the SFU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SlotState {
    #[default]
    Empty,
    /// `CreateTransport` is in flight.
    Creating(Ticket),
    /// Transport exists on the SFU (connecting or connected).
    Active(LocalId),
    /// `CloseTransport` is in flight; still counts against the SFU ceiling until `TransportClosed`.
    Closing { id: LocalId, ticket: Option<Ticket> },
}

impl SlotState {
    pub fn occupies_budget(self) -> bool {
        !matches!(self, SlotState::Empty)
    }

    pub fn local_id(self) -> Option<LocalId> {
        match self {
            SlotState::Active(id) | SlotState::Closing { id, .. } => Some(id),
            SlotState::Empty | SlotState::Creating(_) => None,
        }
    }
}

/// Errors returned when a caller violates the 4-transport ceiling or close-before-replace rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportBudgetError {
    SlotOccupied {
        slot: TransportSlot,
        state: SlotState,
    },
    CeilingReached {
        active: usize,
        limit: usize,
    },
}

impl fmt::Display for TransportBudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransportBudgetError::SlotOccupied { slot, state } => write!(
                f,
                "transport slot {slot:?} is not empty ({state:?}); close and await TransportClosed before replacing"
            ),
            TransportBudgetError::CeilingReached { active, limit } => {
                write!(f, "transport budget exhausted ({active}/{limit} active)")
            }
        }
    }
}

impl std::error::Error for TransportBudgetError {}

/// Tracks all transport slots in a single voice session and enforces `active_transports <= 4`.
#[derive(Debug, Clone, Default)]
pub struct TransportBudget {
    slots: [SlotState; MAX_TRANSPORTS],
}

impl TransportBudget {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn state(&self, slot: TransportSlot) -> SlotState {
        self.slots[slot.index()]
    }

    /// Number of transports currently occupying SFU slots (creating, active, or closing).
    pub fn active_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|state| state.occupies_budget())
            .count()
    }

    /// Reserves `slot` for an in-flight `CreateTransport` request. Fails if the slot is already
    /// occupied (including still closing) or if the 4-transport ceiling is reached.
    pub fn begin_create(
        &mut self,
        slot: TransportSlot,
        ticket: Ticket,
    ) -> Result<(), TransportBudgetError> {
        let current = self.slots[slot.index()];
        if current.occupies_budget() {
            return Err(TransportBudgetError::SlotOccupied {
                slot,
                state: current,
            });
        }
        let active = self.active_count();
        if active >= MAX_TRANSPORTS {
            return Err(TransportBudgetError::CeilingReached {
                active,
                limit: MAX_TRANSPORTS,
            });
        }
        self.slots[slot.index()] = SlotState::Creating(ticket);
        debug_assert!(self.active_count() <= MAX_TRANSPORTS);
        Ok(())
    }

    /// Marks `slot` active once the SFU answers `Transport { transport }`.
    pub fn mark_created(&mut self, slot: TransportSlot, id: LocalId) {
        self.slots[slot.index()] = SlotState::Active(id);
        debug_assert!(self.active_count() <= MAX_TRANSPORTS);
    }

    /// Releases `slot` when `CreateTransport` failed before a transport existed on the SFU.
    pub fn create_failed(&mut self, slot: TransportSlot) {
        if matches!(self.slots[slot.index()], SlotState::Creating(_)) {
            self.slots[slot.index()] = SlotState::Empty;
        }
    }

    /// Marks `slot` as closing once `CloseTransport` is sent. The slot continues counting against
    /// the budget until `mark_closed` is called on `TransportClosed`.
    pub fn begin_close(&mut self, slot: TransportSlot, ticket: Option<Ticket>) {
        if let Some(id) = self.slots[slot.index()].local_id() {
            self.slots[slot.index()] = SlotState::Closing { id, ticket };
        } else {
            self.slots[slot.index()] = SlotState::Empty;
        }
    }

    /// Marks the slot owning `id` (or `slot`) closed after `TransportClosed` arrives, freeing
    /// the slot for future creation.
    pub fn mark_closed_by_id(&mut self, id: LocalId) -> Option<TransportSlot> {
        for slot in TransportSlot::ALL {
            if self.slots[slot.index()].local_id() == Some(id) {
                self.slots[slot.index()] = SlotState::Empty;
                return Some(slot);
            }
        }
        None
    }

    /// Marks `slot` closed after `CloseTransport` settles or the session tears down.
    pub fn mark_closed(&mut self, slot: TransportSlot) {
        self.slots[slot.index()] = SlotState::Empty;
    }

    /// Clears all slots when a voice session ends completely.
    pub fn reset(&mut self) {
        self.slots = [SlotState::Empty; MAX_TRANSPORTS];
    }
}

#[cfg(test)]
mod tests {
    use pylon_voice_signal::RequestMatcher;

    use super::*;

    fn next_ticket(matcher: &mut RequestMatcher) -> Ticket {
        matcher.sync().unwrap()
    }

    #[test]
    fn enforces_four_transport_ceiling_and_close_before_replace() {
        let mut matcher = RequestMatcher::default();
        let mut budget = TransportBudget::new();
        assert_eq!(budget.active_count(), 0);

        // Allocate all 4 slots: recv + mic + share + camera.
        for (i, slot) in TransportSlot::ALL.into_iter().enumerate() {
            let t = next_ticket(&mut matcher);
            budget.begin_create(slot, t).unwrap();
            assert_eq!(budget.active_count(), i + 1);
            budget.mark_created(slot, LocalId((i + 1) as u32));
            assert!(budget.active_count() <= MAX_TRANSPORTS);
        }
        assert_eq!(budget.active_count(), 4);

        // Replacing Share without closing it first is refused.
        let dup = next_ticket(&mut matcher);
        assert!(matches!(
            budget.begin_create(TransportSlot::Share, dup),
            Err(TransportBudgetError::SlotOccupied {
                slot: TransportSlot::Share,
                state: SlotState::Active(LocalId(3)),
            })
        ));
        assert_eq!(budget.active_count(), 4);

        // Closing Share still occupies the slot until TransportClosed settles.
        let close_ticket = next_ticket(&mut matcher);
        budget.begin_close(TransportSlot::Share, Some(close_ticket));
        assert_eq!(budget.active_count(), 4);
        let early = next_ticket(&mut matcher);
        assert!(matches!(
            budget.begin_create(TransportSlot::Share, early),
            Err(TransportBudgetError::SlotOccupied {
                slot: TransportSlot::Share,
                state: SlotState::Closing { id: LocalId(3), .. },
            })
        ));

        // Once TransportClosed arrives, the slot frees and replacement succeeds within the 4 cap.
        assert_eq!(
            budget.mark_closed_by_id(LocalId(3)),
            Some(TransportSlot::Share)
        );
        assert_eq!(budget.active_count(), 3);
        let replacement = next_ticket(&mut matcher);
        budget
            .begin_create(TransportSlot::Share, replacement)
            .unwrap();
        budget.mark_created(TransportSlot::Share, LocalId(5));
        assert_eq!(budget.active_count(), 4);
    }

    #[test]
    fn failed_create_releases_slot_immediately() {
        let mut matcher = RequestMatcher::default();
        let mut budget = TransportBudget::new();
        let t1 = next_ticket(&mut matcher);
        budget.begin_create(TransportSlot::Camera, t1).unwrap();
        assert_eq!(budget.active_count(), 1);
        budget.create_failed(TransportSlot::Camera);
        assert_eq!(budget.active_count(), 0);
        let t2 = next_ticket(&mut matcher);
        budget.begin_create(TransportSlot::Camera, t2).unwrap();
        assert_eq!(budget.active_count(), 1);
    }
}
