// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! How much may be on its way to a client whose link carries other sessions
//! too. All channels of one SSH connection share one stream, so what a busy
//! session has in flight is in front of the echo of a key in another one.

use std::time::{Duration, Instant};

use tauminus_domain::hold::MIN_WINDOW;

/// The most that this session's output may wait on the link. More than
/// nothing, or the link would run dry between two acknowledgements.
const QUEUE: Duration = Duration::from_millis(30);
/// The window until the link is known.
const START: u64 = 2 * MIN_WINDOW as u64;
/// The first piece on a link nobody has measured: small, so that the time it
/// takes is the link's and not its own.
const FIRST: usize = 1024;

#[derive(Debug)]
struct Probe {
    /// It is over once the client has this many bytes.
    until: u64,
    at: Instant,
    /// What the client had when it began.
    taken: u64,
    /// More was ready than the window let through.
    full: bool,
}

#[derive(Debug)]
pub(super) struct Pace {
    window: u64,
    /// Where the window grows to, a part of each answer at a time. All at
    /// once, the new part would stand in one heap on the link.
    goal: u64,
    most: u64,
    /// The shortest round trip so far: the link with nothing in front.
    /// It is kept for the whole connection. Under a flood without a pause
    /// every newer one has this session's own queue in it.
    least: Option<Duration>,
    sent: u64,
    taken: u64,
    probe: Option<Probe>,
}

impl Pace {
    pub(super) fn new(most: u64) -> Self {
        Self {
            window: START.min(most),
            goal: START.min(most),
            most,
            least: None,
            sent: 0,
            taken: 0,
            probe: None,
        }
    }

    pub(super) fn window(&self) -> u64 {
        self.window
    }

    /// The most to put in one frame. A client answers whole frames, so one
    /// that fills the window leaves the link idle until its answer is back.
    pub(super) fn frame(&self) -> usize {
        if self.least.is_none() && self.probe.is_none() {
            return FIRST;
        }
        usize::try_from(self.window / 4).unwrap_or(usize::MAX)
    }

    pub(super) fn sent(&mut self, bytes: usize, now: Instant) {
        if bytes == 0 {
            return;
        }
        self.sent += bytes as u64;
        let (until, taken) = (self.sent, self.taken);
        self.probe.get_or_insert(Probe {
            until,
            at: now,
            taken,
            full: false,
        });
    }

    /// Output waits for the window.
    pub(super) fn full(&mut self) {
        if let Some(probe) = &mut self.probe {
            probe.full = true;
        }
    }

    pub(super) fn taken(&mut self, bytes: u64, now: Instant) {
        self.taken += bytes;
        self.window = (self.window + bytes / 4).min(self.goal);
        let Some(probe) = self.probe.take_if(|probe| self.taken >= probe.until) else {
            return;
        };
        let trip = now.saturating_duration_since(probe.at);
        let trip = trip.max(Duration::from_micros(100));
        let least = self.least.map_or(trip, |least| least.min(trip));
        self.least = Some(least);
        if !probe.full {
            // Its speed says what the program printed, not what the link takes.
            return;
        }
        let part = (least + QUEUE).as_secs_f64() / trip.as_secs_f64();
        #[expect(
            clippy::cast_precision_loss,
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a few megabytes, and rounding is fine"
        )]
        let target = ((self.taken - probe.taken) as f64 * part) as u64;
        // A far link shows little of a larger window at once: go on trying.
        let goal = if trip < least + QUEUE / 2 {
            target.max(self.window + self.window / 4)
        } else {
            target
        };
        self.goal = goal.clamp(u64::from(MIN_WINDOW).min(self.most), self.most);
        self.window = self.window.min(self.goal);
    }

    /// The client starts over: of what it was sent, only `left` will still be
    /// answered.
    pub(super) fn restart(&mut self, left: u64) {
        self.taken = self.sent.saturating_sub(left);
        self.probe = None;
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use tauminus_domain::hold::WINDOW;

    use super::*;

    const TICK: Duration = Duration::from_micros(100);

    /// Sessions that print without a pause, on one link.
    struct Link {
        /// Bytes in a second.
        speed: f64,
        /// There and back, with nothing in front.
        trip: Duration,
        now: Instant,
        /// When the last byte that was sent has left.
        free: Instant,
        sessions: Vec<Session>,
    }

    struct Session {
        pace: Pace,
        waiting: u64,
        /// What is on its way, and when its answer is back.
        wire: VecDeque<(Instant, u64)>,
        taken: u64,
    }

    impl Link {
        fn new(speed: f64, trip: Duration, sessions: usize) -> Self {
            let now = Instant::now();
            let session = || Session {
                pace: Pace::new(u64::from(WINDOW)),
                waiting: 0,
                wire: VecDeque::new(),
                taken: 0,
            };
            Self {
                speed,
                trip,
                now,
                free: now,
                sessions: (0..sessions).map(|_| session()).collect(),
            }
        }

        /// The bytes that arrived in this time, and the longest that a key's
        /// echo would have waited behind them.
        fn run(&mut self, time: Duration) -> (u64, Duration) {
            let until = self.now + time;
            let before: u64 = self.sessions.iter().map(|one| one.taken).sum();
            let mut worst = Duration::ZERO;
            while self.now < until {
                for one in &mut self.sessions {
                    while let Some(&(at, bytes)) = one.wire.front()
                        && at <= self.now
                    {
                        one.wire.pop_front();
                        one.waiting -= bytes;
                        one.taken += bytes;
                        one.pace.taken(bytes, self.now);
                    }
                    loop {
                        let room = one.pace.window().saturating_sub(one.waiting);
                        let bytes = room.min(one.pace.frame() as u64);
                        if bytes == 0 {
                            one.pace.full();
                            break;
                        }
                        #[expect(clippy::cast_precision_loss, reason = "small")]
                        let takes = Duration::from_secs_f64(bytes as f64 / self.speed);
                        self.free = self.free.max(self.now) + takes;
                        one.wire.push_back((self.free + self.trip, bytes));
                        one.waiting += bytes;
                        one.pace.sent(usize::try_from(bytes).unwrap(), self.now);
                    }
                }
                worst = worst.max(self.free.saturating_duration_since(self.now));
                self.now += TICK;
            }
            let after: u64 = self.sessions.iter().map(|one| one.taken).sum();
            (after - before, worst)
        }
    }

    #[test]
    fn a_flood_leaves_room_for_keys_and_still_fills_the_link() {
        const MB: f64 = 1_000_000.0;
        for more in [0_u32, 1, 3] {
            let sessions = more as usize + 1;
            for speed in [MB, 3.0 * MB, 10.0 * MB, 100.0 * MB] {
                for trip in [1, 10, 40, 100, 300] {
                    let trip = Duration::from_millis(trip);
                    let mut link = Link::new(speed, trip, sessions);
                    link.run(Duration::from_secs(8));
                    let (bytes, wait) = link.run(Duration::from_secs(4));
                    let about = format!("{sessions} at {speed} B/s, {trip:?}");
                    #[expect(clippy::cast_precision_loss, reason = "small")]
                    let (got, sessions) = (bytes as f64 / 4.0, sessions as f64);
                    // No faster than the largest window lets it be.
                    let most = speed.min(sessions * f64::from(WINDOW) / trip.as_secs_f64());
                    assert!(got > most / 2.0, "{about}: {got} of {most} B/s");
                    // Those that begin together take each other's queue for
                    // the link itself, so each more of them adds a little.
                    let limit = Duration::from_millis(50) + Duration::from_millis(25) * more;
                    assert!(wait <= limit, "{about}: a key waits {wait:?}");
                }
            }
        }
    }

    #[test]
    fn a_link_that_slows_down_is_followed_at_once() {
        let mut link = Link::new(10_000_000.0, Duration::from_millis(20), 1);
        link.run(Duration::from_secs(4));
        link.speed = 1_000_000.0;
        link.run(Duration::from_secs(1));
        let (_, wait) = link.run(Duration::from_secs(2));
        assert!(wait <= Duration::from_millis(50), "{wait:?}");
        link.speed = 10_000_000.0;
        link.run(Duration::from_secs(1));
        let (bytes, _) = link.run(Duration::from_secs(2));
        assert!(bytes > 16_000_000, "{bytes}");
    }

    #[test]
    fn a_program_that_prints_little_does_not_narrow_the_window() {
        let mut link = Link::new(10_000_000.0, Duration::from_millis(20), 1);
        link.run(Duration::from_secs(4));
        let one = &mut link.sessions[0];
        let window = one.pace.window();
        one.pace.restart(0);
        let mut now = link.now;
        for _ in 0..100 {
            one.pace.sent(10, now);
            now += Duration::from_millis(500);
            one.pace.taken(10, now);
        }
        assert_eq!(one.pace.window(), window);
    }
}
