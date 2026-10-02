//! Watching the main program (D4, D7, D9): what to do, decided from heartbeats and what the guard
//! observes of the process. Pure logic - the caller executes the [`Action`]s - so every rule is
//! tested without starting anything.
//!
//! * A process that exits without saying goodbye crashed: it is started again with `--resume`
//!   (its task continues from the journal it keeps), at most [`MAX_RESTARTS`] times in
//!   [`RESTART_WINDOW`]; after that the guard stops and says so.
//! * No heartbeat, or a window that has not responded, for `guard.hang_seconds`: a hang. The
//!   process is ended and started again the same way.
//! * Memory above `guard.memory_soft_mb`: the program is asked to free memory (at most every
//!   five minutes). Above `guard.memory_hard_mb`: it is asked to save its task and quit; if it is
//!   still there 20 s later it is ended. Either way it comes back with `--resume`.
//! * While it works on a task the computer is kept awake (`guard.prevent_sleep`).

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use oa_core::settings::GuardSettings;
use oa_ipc::{Heartbeat, IpcRequest};

/// Restarts allowed within [`RESTART_WINDOW`].
pub(crate) const MAX_RESTARTS: usize = 3;
pub(crate) const RESTART_WINDOW: Duration = Duration::from_secs(10 * 60);
/// A freshly started program has this long to send its first heartbeat.
const STARTUP_GRACE: Duration = Duration::from_secs(60);
/// Time between two "free memory" requests.
const SOFT_REPEAT: Duration = Duration::from_secs(5 * 60);
/// Time a program asked to restart has to quit on its own.
const RESTART_GRACE: Duration = Duration::from_secs(20);

/// The limits in force (from `guard.*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Limits {
    pub(crate) restart: bool,
    pub(crate) hang: Duration,
    pub(crate) soft_mb: u64,
    pub(crate) hard_mb: u64,
    pub(crate) prevent_sleep: bool,
}

impl Limits {
    #[must_use]
    pub(crate) fn from_settings(g: &GuardSettings) -> Self {
        Self {
            restart: g.restart,
            hang: Duration::from_secs(u64::from(g.hang_seconds.max(30))),
            soft_mb: u64::from(g.memory_soft_mb),
            hard_mb: u64::from(g.memory_hard_mb.max(g.memory_soft_mb + 1)),
            prevent_sleep: g.prevent_sleep,
        }
    }
}

/// Why the program is started again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reason {
    /// It exited without saying goodbye (exit code).
    Crashed(u32),
    /// It stopped responding.
    Hung,
    /// It used too much memory.
    Memory,
}

/// Something the guard tells the user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Notice {
    /// Restarted after `Reason`; its task continues.
    Restarted(Reason),
    /// Too many restarts in a row: it is left stopped.
    GaveUp(Reason),
}

/// What the caller should do now.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Action {
    /// Start the main program; `resume` continues the journaled task, `shown` shows the window.
    Launch {
        resume: bool,
        shown: bool,
    },
    /// Send a request to the main program.
    Send(IpcRequest),
    /// End the process.
    Terminate {
        pid: u32,
    },
    /// Keep the computer awake (`true`) or let it sleep again.
    KeepAwake(bool),
    /// Write a crash record (exit code when it exited on its own).
    RecordCrash {
        pid: u32,
        reason: Reason,
    },
    Notify(Notice),
}

/// What the guard observed this tick.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Observation {
    /// The watched process exited (pid, exit code).
    pub(crate) exited: Option<(u32, u32)>,
    /// Its memory in MB, when it could be read.
    pub(crate) memory_mb: Option<u64>,
}

#[derive(Debug)]
struct Watched {
    pid: u32,
    since: Instant,
    last_beat: Option<Instant>,
    beat: Heartbeat,
    said_bye: bool,
    /// Why it is being stopped by the guard, when it is.
    stopping: Option<(Reason, Instant)>,
    terminated: bool,
    soft_sent: Option<Instant>,
}

/// The decision maker. One per guard.
#[derive(Debug)]
pub(crate) struct Supervisor {
    limits: Limits,
    watched: Option<Watched>,
    restarts: VecDeque<Instant>,
    awake: bool,
}

impl Supervisor {
    #[must_use]
    pub(crate) fn new(limits: Limits) -> Self {
        Self {
            limits,
            watched: None,
            restarts: VecDeque::new(),
            awake: false,
        }
    }

    pub(crate) fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// The process being watched, if any.
    #[must_use]
    pub(crate) fn pid(&self) -> Option<u32> {
        self.watched.as_ref().map(|w| w.pid)
    }

    /// The last heartbeat of the watched process.
    #[must_use]
    pub(crate) fn beat(&self) -> Option<&Heartbeat> {
        self.watched
            .as_ref()
            .filter(|w| w.last_beat.is_some())
            .map(|w| &w.beat)
    }

    /// A process the guard started (or that started on its own and said hello).
    pub(crate) fn watch(&mut self, pid: u32, now: Instant) {
        if self.pid() != Some(pid) {
            self.watched = Some(Watched {
                pid,
                since: now,
                last_beat: None,
                beat: Heartbeat::default(),
                said_bye: false,
                stopping: None,
                terminated: false,
                soft_sent: None,
            });
        }
    }

    pub(crate) fn on_heartbeat(&mut self, beat: Heartbeat, now: Instant) {
        self.watch(beat.pid, now);
        if let Some(w) = self.watched.as_mut() {
            w.last_beat = Some(now);
            w.beat = beat;
        }
    }

    /// The computer slept (or the guard itself was held up): `Instant` kept counting while nothing
    /// ran, so the silence since the last heartbeat says nothing. The watched program gets a fresh
    /// grace period instead of being taken for hung on wake-up.
    pub(crate) fn resumed(&mut self, now: Instant) {
        if let Some(w) = self.watched.as_mut() {
            w.since = now;
            if w.last_beat.is_some() {
                w.last_beat = Some(now);
            }
            w.beat.ui_stall_ms = 0;
        }
    }

    /// The program is quitting on purpose.
    pub(crate) fn on_bye(&mut self, pid: u32) {
        if let Some(w) = self.watched.as_mut().filter(|w| w.pid == pid) {
            w.said_bye = true;
        }
    }

    fn may_restart(&mut self, now: Instant) -> bool {
        while self
            .restarts
            .front()
            .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
        {
            self.restarts.pop_front();
        }
        self.restarts.len() < MAX_RESTARTS
    }

    /// One tick (about every half second).
    pub(crate) fn tick(&mut self, obs: Observation, now: Instant) -> Vec<Action> {
        let mut out = Vec::new();
        let limits = self.limits.clone();
        if let Some(w) = self.watched.as_mut() {
            if let Some((pid, code)) = obs.exited.filter(|(pid, _)| *pid == w.pid) {
                // Gone. On purpose, or not.
                let (said_bye, stopping, shown) = (w.said_bye, w.stopping, w.beat.visible);
                self.watched = None;
                if !said_bye || stopping.is_some() {
                    let reason = stopping.map_or(Reason::Crashed(code), |(r, _)| r);
                    out.push(Action::RecordCrash { pid, reason });
                    if limits.restart && self.may_restart(now) {
                        self.restarts.push_back(now);
                        out.push(Action::Launch { resume: true, shown });
                        out.push(Action::Notify(Notice::Restarted(reason)));
                    } else if limits.restart {
                        out.push(Action::Notify(Notice::GaveUp(reason)));
                    }
                }
            } else if !w.said_bye {
                let silent_for = w
                    .last_beat
                    .map_or_else(|| now.duration_since(w.since), |t| now.duration_since(t));
                let grace = if w.last_beat.is_none() {
                    STARTUP_GRACE.max(limits.hang)
                } else {
                    limits.hang
                };
                let stalled = Duration::from_millis(w.beat.ui_stall_ms) >= limits.hang;
                match w.stopping {
                    // Asked to quit, or ended: it must be gone soon.
                    Some((_, since)) if !w.terminated && now.duration_since(since) >= RESTART_GRACE => {
                        w.terminated = true;
                        out.push(Action::Terminate { pid: w.pid });
                    }
                    Some(_) => {}
                    None if limits.restart && (silent_for >= grace || stalled) => {
                        w.stopping = Some((Reason::Hung, now));
                        w.terminated = true;
                        out.push(Action::Terminate { pid: w.pid });
                    }
                    None => match obs.memory_mb {
                        Some(mb) if limits.restart && mb >= limits.hard_mb => {
                            w.stopping = Some((Reason::Memory, now));
                            out.push(Action::Send(IpcRequest::PrepareRestart));
                        }
                        Some(mb)
                            if mb >= limits.soft_mb
                                && w.soft_sent.is_none_or(|t| now.duration_since(t) >= SOFT_REPEAT) =>
                        {
                            w.soft_sent = Some(now);
                            out.push(Action::Send(IpcRequest::ReleaseMemory));
                        }
                        _ => {}
                    },
                }
            }
        }
        let want_awake =
            limits.prevent_sleep && self.watched.as_ref().is_some_and(|w| w.beat.busy && !w.said_bye);
        if want_awake != self.awake {
            self.awake = want_awake;
            out.push(Action::KeepAwake(want_awake));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> Limits {
        Limits::from_settings(&GuardSettings::default())
    }

    fn beat(pid: u32, busy: bool) -> Heartbeat {
        Heartbeat {
            pid,
            busy,
            visible: true,
            ..Heartbeat::default()
        }
    }

    #[test]
    fn a_crash_is_recorded_and_the_task_continues_in_a_new_process() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(limits());
        s.on_heartbeat(beat(10, true), t0);
        assert_eq!(s.tick(Observation::default(), t0), vec![Action::KeepAwake(true)]);
        let acts = s.tick(
            Observation {
                exited: Some((10, 0xC000_0005)),
                ..Observation::default()
            },
            t0 + Duration::from_secs(1),
        );
        assert_eq!(
            acts,
            vec![
                Action::RecordCrash {
                    pid: 10,
                    reason: Reason::Crashed(0xC000_0005)
                },
                Action::Launch {
                    resume: true,
                    shown: true
                },
                Action::Notify(Notice::Restarted(Reason::Crashed(0xC000_0005))),
                Action::KeepAwake(false),
            ]
        );
        assert_eq!(s.pid(), None);
    }

    #[test]
    fn a_goodbye_is_not_a_crash() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(limits());
        s.on_heartbeat(beat(10, false), t0);
        s.on_bye(10);
        let acts = s.tick(
            Observation {
                exited: Some((10, 0)),
                ..Observation::default()
            },
            t0,
        );
        assert!(acts.is_empty(), "{acts:?}");
    }

    #[test]
    fn after_three_restarts_in_ten_minutes_the_guard_gives_up() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(limits());
        let mut launches = 0;
        for i in 0..4u32 {
            let now = t0 + Duration::from_secs(u64::from(i) * 60);
            s.on_heartbeat(beat(100 + i, false), now);
            let acts = s.tick(
                Observation {
                    exited: Some((100 + i, 1)),
                    ..Observation::default()
                },
                now,
            );
            launches += acts.iter().filter(|a| matches!(a, Action::Launch { .. })).count();
            if i == 3 {
                assert!(
                    acts.contains(&Action::Notify(Notice::GaveUp(Reason::Crashed(1)))),
                    "{acts:?}"
                );
            }
        }
        assert_eq!(launches, 3);
        // Ten minutes later it may try again.
        let later = t0 + RESTART_WINDOW + Duration::from_secs(300);
        s.on_heartbeat(beat(200, false), later);
        let acts = s.tick(
            Observation {
                exited: Some((200, 1)),
                ..Observation::default()
            },
            later,
        );
        assert!(acts.iter().any(|a| matches!(a, Action::Launch { .. })));
    }

    #[test]
    fn a_silent_or_frozen_program_is_ended_and_restarted() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(limits());
        s.on_heartbeat(beat(7, false), t0);
        assert!(
            s.tick(Observation::default(), t0 + Duration::from_secs(30))
                .is_empty()
        );
        let acts = s.tick(Observation::default(), t0 + Duration::from_secs(91));
        assert_eq!(acts, vec![Action::Terminate { pid: 7 }]);
        // Its exit is then a restart for the hang, not a crash.
        let acts = s.tick(
            Observation {
                exited: Some((7, 1)),
                ..Observation::default()
            },
            t0 + Duration::from_secs(92),
        );
        assert!(acts.contains(&Action::RecordCrash {
            pid: 7,
            reason: Reason::Hung
        }));
        assert!(acts.contains(&Action::Notify(Notice::Restarted(Reason::Hung))));

        // A window that stopped responding, while the heartbeat thread still runs.
        let mut s = Supervisor::new(limits());
        let mut frozen = beat(8, true);
        frozen.ui_stall_ms = 95_000;
        s.on_heartbeat(frozen, t0);
        assert!(
            s.tick(Observation::default(), t0)
                .contains(&Action::Terminate { pid: 8 })
        );
    }

    #[test]
    fn waking_from_sleep_is_not_a_hang() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(limits());
        s.on_heartbeat(beat(7, true), t0);
        // An hour asleep: the first tick after waking comes before the next heartbeat.
        let wake = t0 + Duration::from_secs(3600);
        s.resumed(wake);
        assert!(
            !s.tick(Observation::default(), wake)
                .contains(&Action::Terminate { pid: 7 })
        );
        // Still silent a full hang period later: then it is a hang.
        assert!(
            s.tick(Observation::default(), wake + Duration::from_secs(91))
                .contains(&Action::Terminate { pid: 7 })
        );
    }

    #[test]
    fn a_new_process_gets_time_to_start() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(limits());
        s.watch(5, t0);
        assert!(
            s.tick(Observation::default(), t0 + Duration::from_secs(80))
                .is_empty()
        );
        assert_eq!(
            s.tick(Observation::default(), t0 + Duration::from_secs(91)),
            vec![Action::Terminate { pid: 5 }]
        );
    }

    #[test]
    fn memory_first_asks_then_restarts_and_ends_a_program_that_does_not_quit() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(limits());
        s.on_heartbeat(beat(3, false), t0);
        let mem = |mb| Observation {
            memory_mb: Some(mb),
            ..Observation::default()
        };
        assert_eq!(
            s.tick(mem(1600), t0),
            vec![Action::Send(IpcRequest::ReleaseMemory)]
        );
        assert!(
            s.tick(mem(1600), t0 + Duration::from_secs(60)).is_empty(),
            "not again so soon"
        );
        s.on_heartbeat(beat(3, false), t0 + Duration::from_secs(301));
        assert_eq!(
            s.tick(mem(1600), t0 + Duration::from_secs(301)),
            vec![Action::Send(IpcRequest::ReleaseMemory)]
        );
        s.on_heartbeat(beat(3, true), t0 + Duration::from_secs(302));
        let acts = s.tick(mem(3100), t0 + Duration::from_secs(302));
        assert!(
            acts.contains(&Action::Send(IpcRequest::PrepareRestart)),
            "{acts:?}"
        );
        assert!(
            !s.tick(mem(3100), t0 + Duration::from_secs(310))
                .contains(&Action::Terminate { pid: 3 })
        );
        assert!(
            s.tick(mem(3100), t0 + Duration::from_secs(323))
                .contains(&Action::Terminate { pid: 3 })
        );
        let acts = s.tick(
            Observation {
                exited: Some((3, 0)),
                ..Observation::default()
            },
            t0 + Duration::from_secs(324),
        );
        assert!(acts.contains(&Action::Launch {
            resume: true,
            shown: true
        }));
        assert!(acts.contains(&Action::Notify(Notice::Restarted(Reason::Memory))));
    }

    #[test]
    fn with_restarts_off_nothing_is_ended_or_started() {
        let t0 = Instant::now();
        let mut s = Supervisor::new(Limits {
            restart: false,
            ..limits()
        });
        s.on_heartbeat(beat(3, false), t0);
        assert!(
            s.tick(Observation::default(), t0 + Duration::from_secs(500))
                .is_empty()
        );
        let acts = s.tick(
            Observation {
                exited: Some((3, 1)),
                ..Observation::default()
            },
            t0 + Duration::from_secs(501),
        );
        assert_eq!(
            acts,
            vec![Action::RecordCrash {
                pid: 3,
                reason: Reason::Crashed(1)
            }]
        );
    }
}
