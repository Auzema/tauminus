// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The life of a tracked tmux pane as a pure function: `(state, event)` gives
//! the next state and what to do about it. Every transition runs under the
//! one tracking lock, so the reader that follows tmux's topology and the
//! attach that shows a pane never decide on a state the other has moved.
//!
//! ```text
//!            Claim              Begin             Installed
//!  Hidden ----------> Pinned ----------> Attaching ----------> Live
//!    ^   <----------    |  <------------    |                   |
//!    |   AttachFailed   |    AttachFailed   |                   |
//!    +--------------------------------------+-------------------+
//!                              Detach
//!
//!  Pinned, Attaching, Live --TopologyReplaced--> Replaced (the window got a new pane)
//!  Hidden --Evict--> removed; any other state keeps the pane
//! ```
//!
//! ```text
//! | state     | event              | next      | effects                              |
//! |-----------|--------------------|-----------|--------------------------------------|
//! | Hidden    | ReaderAdd          | Hidden    | Pause                                |
//! | Hidden    | Claim              | Pinned    |                                      |
//! | Hidden    | Evict              | Hidden    | Remove                               |
//! | Hidden    | TopologyReplaced   | Replaced  | Remove, Reattach                     |
//! | Hidden    | Detach             | Hidden    |                                      |
//! | Pinned    | Begin              | Attaching | Continue, Capture (generation + 1)   |
//! | Pinned    | AttachFailed       | Hidden    | Pause                                |
//! | Pinned    | Detach             | Hidden    | Pause (generation + 1)               |
//! | Pinned    | TopologyReplaced   | Replaced  | EndSession, Reattach                 |
//! | Attaching | Installed          | Live      |                                      |
//! | Attaching | AttachFailed       | Hidden    | Pause (generation + 1)               |
//! | Attaching | Detach             | Hidden    | Pause (generation + 1)               |
//! | Attaching | TopologyReplaced   | Replaced  | EndSession, Reattach                 |
//! | Live      | Detach             | Hidden    | Pause (generation + 1)               |
//! | Live      | TopologyReplaced   | Replaced  | EndSession, Reattach                 |
//! | Replaced  | any                | Replaced  |                                      |
//! | any other | ReaderAdd, TopologySame, Evict, Claim | same | (none) |
//! ```
//!
//! `Hidden` implies a `Pause` for the pane's current generation is queued or
//! already written: every way into `Hidden` either keeps the generation of the
//! `Pause` that put the pane there (a claim that never began) or makes a new
//! generation and queues its `Pause` in the same transition. A claim does not
//! change the generation, so the `Pause` queued for a hidden pane stays valid
//! until an attach begins; the generation changes at `Pinned -> Attaching`.
//!
//! A pane that is Pinned, Attaching or Live is never paused by the reader and
//! is never evicted. A topology event that leaves the pane as it was does
//! nothing, so the pane a tab shows is never attached again. One that gives
//! the window a new pane gives one `Reattach`, for the new pane.
//!
//! Commands that act on a pane, and the replies tmux gives to them, carry its
//! generation, which beginning an attach and every return to `Hidden` from a
//! begun attach change: a command whose generation is no
//! longer the pane's is dropped when it is written, so a `Pause` queued for a
//! pane that has since been claimed does nothing, and an attach that was
//! superseded queues nothing.

/// Where a tracked pane is in being shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Life {
    /// Tracked, paused, shown by no session and held by no attach.
    #[default]
    Hidden,
    /// An attach holds it and has not started.
    Pinned,
    /// An attach started: its output was asked for.
    Attaching,
    /// A session shows it: its sink is installed.
    Live,
    /// Its window has another pane now.
    Replaced,
}

/// What happens to a pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Event {
    /// The reader adds the pane, or tracks it again.
    ReaderAdd,
    /// An attach pins it.
    Claim,
    /// The attach asks for its output and its screen.
    Begin,
    /// The attach installed its sink.
    Installed,
    /// The attach failed before it was registered.
    AttachFailed,
    /// The session showing it closed.
    Detach,
    /// A topology event names the window with the pane it already has.
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "the reader's branch for a window with its pane is this event"
        )
    )]
    TopologySame,
    /// A topology event gives the window another pane.
    TopologyReplaced,
    /// A page needs the room.
    Evict,
}

/// What the caller does once the state moved, still under the lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Effect {
    /// Queue a `Pause` carrying the new generation.
    Pause,
    /// Queue a `Continue` carrying the generation.
    Continue,
    /// Queue a `Capture` carrying the generation.
    Capture,
    /// Remove the pane from the tracking maps.
    Remove,
    /// End the session that shows it: its pane is gone.
    EndSession,
    /// Tell the view the window has a new pane, once.
    Reattach,
}

/// The identity of an attach, and of the commands and replies that belong to
/// it. Unique for the life of the client: taken from one counter that every
/// pane shares and that never goes back, so a pane that is dropped and tracked
/// again never reuses one an earlier entry issued.
pub(super) type AttachId = u64;

/// A pane's life and the generation its commands carry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Pane {
    pub(super) life: Life,
    pub(super) generation: AttachId,
}

/// The next state and the effects, for `event` in `pane`. `fresh` is an attach
/// id never issued before, which a move that changes the generation takes. O(1).
pub(super) fn step(pane: Pane, event: Event, fresh: AttachId) -> (Pane, Vec<Effect>) {
    use Effect::{Capture, Continue, EndSession, Pause, Reattach, Remove};
    use Event::{
        AttachFailed, Begin, Claim, Detach, Evict, Installed, ReaderAdd, TopologyReplaced,
        TopologySame,
    };
    use Life::{Attaching, Hidden, Live, Pinned, Replaced};
    let Pane { life, generation } = pane;
    let next = |life, generation| Pane { life, generation };
    match (life, event) {
        (Replaced, _) => (pane, vec![]),
        (Hidden, ReaderAdd) => (pane, vec![Pause]),
        (Hidden, Claim) => (next(Pinned, generation), vec![]),
        (Hidden, Evict) => (pane, vec![Remove]),
        (Hidden, TopologyReplaced) => (next(Replaced, generation), vec![Remove, Reattach]),
        (Pinned, Begin) => (next(Attaching, fresh), vec![Continue, Capture]),
        (Pinned, AttachFailed) => (next(Hidden, generation), vec![Pause]),
        (Attaching, Installed) => (next(Live, generation), vec![]),
        (Pinned | Attaching | Live, Detach) | (Attaching, AttachFailed) => {
            (next(Hidden, fresh), vec![Pause])
        }
        (Pinned | Attaching | Live, TopologyReplaced) => {
            (next(Replaced, generation), vec![EndSession, Reattach])
        }
        // Everything else leaves the pane as it is and does nothing: a
        // reader that adds or pauses a pane an attach holds, a topology event
        // that names the pane it already has, an eviction of a pane in use,
        // a claim of a pane already claimed, an event that came out of turn.
        (Hidden, Detach | TopologySame | Begin | Installed | AttachFailed)
        | (Pinned, ReaderAdd | Claim | TopologySame | Evict | Installed)
        | (Attaching, ReaderAdd | Claim | TopologySame | Evict | Begin)
        | (Live, ReaderAdd | Claim | TopologySame | Evict | Begin | Installed | AttachFailed) => {
            (pane, vec![])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIVES: [Life; 5] = [
        Life::Hidden,
        Life::Pinned,
        Life::Attaching,
        Life::Live,
        Life::Replaced,
    ];
    const EVENTS: [Event; 9] = [
        Event::ReaderAdd,
        Event::Claim,
        Event::Begin,
        Event::Installed,
        Event::AttachFailed,
        Event::Detach,
        Event::TopologySame,
        Event::TopologyReplaced,
        Event::Evict,
    ];

    fn run(life: Life, event: Event) -> (Pane, Vec<Effect>) {
        step(
            Pane {
                life,
                generation: 7,
            },
            event,
            8,
        )
    }

    #[test]
    fn the_table_in_the_doc_comment_holds_row_by_row() {
        use Effect::{Capture, Continue, EndSession, Pause, Reattach, Remove};
        use Event::*;
        use Life::*;
        let rows: [(Life, Event, Life, u64, &[Effect]); 18] = [
            (Hidden, ReaderAdd, Hidden, 7, &[Pause]),
            (Hidden, Claim, Pinned, 7, &[]),
            (Hidden, Evict, Hidden, 7, &[Remove]),
            (Hidden, TopologyReplaced, Replaced, 7, &[Remove, Reattach]),
            (Hidden, Detach, Hidden, 7, &[]),
            (Pinned, Begin, Attaching, 8, &[Continue, Capture]),
            (Pinned, AttachFailed, Hidden, 7, &[Pause]),
            (Pinned, Detach, Hidden, 8, &[Pause]),
            (
                Pinned,
                TopologyReplaced,
                Replaced,
                7,
                &[EndSession, Reattach],
            ),
            (Attaching, Installed, Live, 7, &[]),
            (Attaching, AttachFailed, Hidden, 8, &[Pause]),
            (Attaching, Detach, Hidden, 8, &[Pause]),
            (
                Attaching,
                TopologyReplaced,
                Replaced,
                7,
                &[EndSession, Reattach],
            ),
            (Live, Detach, Hidden, 8, &[Pause]),
            (Live, TopologyReplaced, Replaced, 7, &[EndSession, Reattach]),
            (Replaced, ReaderAdd, Replaced, 7, &[]),
            (Replaced, Claim, Replaced, 7, &[]),
            (Replaced, Detach, Replaced, 7, &[]),
        ];
        for (from, event, to, generation, effects) in rows {
            let (pane, done) = run(from, event);
            assert_eq!(
                (pane.life, pane.generation),
                (to, generation),
                "{from:?} {event:?}"
            );
            assert_eq!(done, effects, "{from:?} {event:?}");
        }
    }

    #[test]
    fn a_pane_in_use_is_never_paused_by_the_reader_and_never_evicted() {
        for life in [Life::Pinned, Life::Attaching, Life::Live] {
            for event in [Event::ReaderAdd, Event::Evict, Event::TopologySame] {
                let (pane, effects) = run(life, event);
                assert_eq!(pane.life, life, "{life:?} {event:?}");
                assert_eq!(effects, [], "{life:?} {event:?}");
            }
        }
    }

    #[test]
    fn a_topology_event_that_changes_nothing_never_reattaches() {
        for life in LIVES {
            let (_, effects) = run(life, Event::TopologySame);
            assert!(!effects.contains(&Effect::Reattach), "{life:?}");
        }
    }

    #[test]
    fn a_replaced_window_reattaches_once_for_the_new_pane() {
        for life in [Life::Pinned, Life::Attaching, Life::Live, Life::Hidden] {
            let (pane, effects) = run(life, Event::TopologyReplaced);
            assert_eq!(
                effects.iter().filter(|e| **e == Effect::Reattach).count(),
                1
            );
            // The same event again, for the pane that is already replaced, is nothing.
            let (again, more) = step(pane, Event::TopologyReplaced, 9);
            assert_eq!((again.life, more), (Life::Replaced, vec![]));
        }
    }

    #[test]
    fn the_generation_only_grows_and_begin_and_detach_change_it_but_a_claim_does_not() {
        for life in LIVES {
            for event in EVENTS {
                let (pane, _) = run(life, event);
                assert!(pane.generation >= 7, "{life:?} {event:?}");
            }
        }
        assert_eq!(run(Life::Hidden, Event::Claim).0.generation, 7);
        assert_ne!(run(Life::Pinned, Event::Begin).0.generation, 7);
        assert_ne!(run(Life::Live, Event::Detach).0.generation, 7);
    }

    #[test]
    fn only_hidden_panes_leave_the_maps_on_eviction() {
        for life in LIVES {
            let (_, effects) = run(life, Event::Evict);
            assert_eq!(
                effects.contains(&Effect::Remove),
                life == Life::Hidden,
                "{life:?}"
            );
        }
    }
}

#[cfg(test)]
mod hidden_invariant {
    use super::*;

    /// Every way into `Hidden`, from every state: the pause that keeps the
    /// pane quiet is the one of the generation it ends in, or a new one.
    #[test]
    fn every_way_into_hidden_keeps_or_makes_the_pause_of_its_generation() {
        for life in [Life::Pinned, Life::Attaching, Life::Live] {
            for event in [Event::AttachFailed, Event::Detach] {
                let before = Pane {
                    life,
                    generation: 7,
                };
                let (after, effects) = step(before, event, 8);
                if after.life == Life::Hidden {
                    // A new generation queues its own pause; the same generation
                    // is one a claim never began, whose pause is still queued
                    // or written, and one more is queued with the release.
                    assert!(effects.contains(&Effect::Pause), "{life:?} {event:?}");
                }
            }
        }
    }
}
