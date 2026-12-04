//! Cover watchdog: counts position orders accepted by Tydom (HTTP 200) that
//! are never followed by a real effect.
//!
//! Today a `set_position`/`set_positionCmd` order that Tydom accepts but the
//! motor never executes (stuck shutter, wedged relay) is invisible: only a
//! transport-level failure (HTTP error) triggers a reconnect. This module
//! closes that gap by waiting, after every accepted order, for a Tydom push
//! that confirms the shutter actually reached its target.
//!
//! An order is confirmed when, within [`CONFIRM_TIMEOUT`], a Tydom push
//! reports a position that either is within [`POSITION_TOLERANCE`] of the
//! target, or differs from the position known when the order was sent. Any
//! movement proves the order went through: this watchdog is about a wedged
//! Tydom link, not about a shutter stopped by hand or by an obstacle (a
//! restart would not fix those).
//!
//! An order whose target is already reached (known position within
//! tolerance) arms no wait, and is NOT taken as proof that the link is
//! healthy: Home Assistant often re-sends a position a shutter already has,
//! and that must not hide a real failure streak.
//!
//! Unconfirmed orders are counted in a sliding window
//! ([`FAILURE_WINDOW`]), across all shutters:
//! - [`RECONNECT_THRESHOLD`] unconfirmed orders → forced Tydom reconnect.
//! - After that reconnect, [`EXIT_THRESHOLD`] further unconfirmed orders
//!   within the same kind of window → the process exits (the supervisor —
//!   the add-on's run.sh loop — relaunches it in a few seconds).
//! - Any confirmed order (observed movement) resets the counter and the
//!   post-reconnect stage — it is evidence the link is healthy again.
//! - A new order on the same shutter replaces its pending wait: the old one
//!   is never counted as a failure (no double counting).
//!
//! The decision logic ([`CoverWatchCore`]) is pure — it takes `Instant`s as
//! input and returns a [`Decision`] — so it is fully unit-tested without
//! any async runtime. [`CoverWatch`] is the thin, lock-protected wrapper the
//! rest of the bridge drives; [`record_order`] and [`record_push`] are the
//! two call sites: after an order is sent (`command_router`, `fire.rs`) and
//! when a position push arrives (`push_router`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use log::warn;

use crate::bridge::Bridge;

/// How long an accepted order waits for a confirming position push.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);

/// A reported position within this many percent of the target counts as
/// having reached it.
pub const POSITION_TOLERANCE: u32 = 3;

/// Sliding window used to count unconfirmed orders (all shutters combined).
pub const FAILURE_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Unconfirmed orders within [`FAILURE_WINDOW`] that trigger a forced
/// reconnect.
pub const RECONNECT_THRESHOLD: usize = 3;

/// Unconfirmed orders within [`FAILURE_WINDOW`] *after* the forced
/// reconnect that trigger a process exit.
pub const EXIT_THRESHOLD: usize = 2;

/// What the caller must do after an order times out unconfirmed.
/// Returned by the pure core so the async wiring (log, notify, exit) stays
/// outside the testable logic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Nothing to do — below threshold.
    None,
    /// Force a Tydom reconnect (`bridge.tydom_reconnect_tx.notify_one()`).
    Reconnect,
    /// Exit the process (`std::process::exit(0)`); the supervisor relaunches it.
    Exit,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    target: u32,
    /// Position known when the order was sent (`None` if unknown): a push
    /// with a different position is a movement, hence a confirmation.
    start: Option<u32>,
    /// Generation of this wait. Incremented on every new order for the same
    /// shutter, so a stale timer (for a wait that was replaced or already
    /// confirmed) can recognise itself as obsolete and no-op.
    gen: u64,
}

fn within_tolerance(position: u32, target: u32) -> bool {
    position.abs_diff(target) <= POSITION_TOLERANCE
}

/// Pure decision core: no I/O, no async, no wall-clock reads — every method
/// takes the current time explicitly. Kept separate from [`CoverWatch`] so
/// the logic can be unit-tested directly.
#[derive(Default)]
pub struct CoverWatchCore {
    pending: HashMap<(u64, u64), Pending>,
    /// Timestamps of unconfirmed orders in the current counting stage.
    failures: Vec<Instant>,
    /// True once [`RECONNECT_THRESHOLD`] has fired — we are now counting
    /// toward [`EXIT_THRESHOLD`] instead.
    post_reconnect: bool,
    next_gen: u64,
}

impl CoverWatchCore {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record an order accepted by Tydom for shutter `id` toward `target`.
    ///
    /// Returns `Some(generation)` when the caller must arm a confirmation
    /// timer: after [`CONFIRM_TIMEOUT`] it must call [`Self::on_timeout`]
    /// with this same `id` and `generation`. Returns `None` when the order
    /// is already satisfied (the known position is within tolerance of the
    /// target) — there is nothing to wait for. Such an order is not proof
    /// of a healthy link: the failure streak is left untouched.
    ///
    /// Replaces any previous wait for the same `id`: the old generation is
    /// simply overwritten, so its eventual timeout check becomes a no-op
    /// (see [`Self::on_timeout`]) — no double counting.
    pub fn order_sent(
        &mut self,
        id: (u64, u64),
        target: u32,
        known_position: Option<u32>,
        _now: Instant,
    ) -> Option<u64> {
        if let Some(pos) = known_position {
            if within_tolerance(pos, target) {
                self.pending.remove(&id);
                return None;
            }
        }
        self.next_gen += 1;
        let gen = self.next_gen;
        self.pending.insert(id, Pending { target, start: known_position, gen });
        Some(gen)
    }

    /// A Tydom push reported a position for shutter `id`. Confirms (and
    /// clears) the pending wait if the shutter reached its target or moved
    /// away from where it was when the order was sent.
    pub fn on_push(&mut self, id: (u64, u64), position: u32, _now: Instant) {
        if let Some(p) = self.pending.get(&id) {
            let moved = match p.start {
                Some(start) => position != start,
                None => true,
            };
            if moved || within_tolerance(position, p.target) {
                self.pending.remove(&id);
                self.confirm();
            }
        }
    }

    /// The [`CONFIRM_TIMEOUT`] for wait `generation` on shutter `id` elapsed
    /// without confirmation. No-op (returns `Decision::None`) if that wait
    /// was already confirmed or replaced by a newer order in the meantime.
    pub fn on_timeout(&mut self, id: (u64, u64), generation: u64, now: Instant) -> Decision {
        match self.pending.get(&id) {
            Some(p) if p.gen == generation => {
                self.pending.remove(&id);
            }
            _ => return Decision::None, // confirmed, or replaced by a newer order
        }

        self.failures.push(now);
        self.prune(now);

        if !self.post_reconnect {
            if self.failures.len() >= RECONNECT_THRESHOLD {
                self.post_reconnect = true;
                self.failures.clear();
                return Decision::Reconnect;
            }
        } else if self.failures.len() >= EXIT_THRESHOLD {
            return Decision::Exit;
        }
        Decision::None
    }

    /// A confirmed order resets the counter to zero and leaves the
    /// post-reconnect stage — a confirmation is proof the link recovered.
    fn confirm(&mut self) {
        self.failures.clear();
        self.post_reconnect = false;
    }

    fn prune(&mut self, now: Instant) {
        self.failures.retain(|t| now.duration_since(*t) < FAILURE_WINDOW);
    }
}

/// Async, lock-protected wrapper around [`CoverWatchCore`] — the `Bridge`
/// field the rest of the code actually talks to.
#[derive(Default)]
pub struct CoverWatch {
    core: tokio::sync::Mutex<CoverWatchCore>,
}

impl CoverWatch {
    pub fn new() -> Self {
        Self { core: tokio::sync::Mutex::new(CoverWatchCore::new()) }
    }
}

/// Record a position order accepted by Tydom for `(device_id, endpoint_id)`
/// toward `target` (0-100), given the `known_position` at the time it was
/// sent. If the order is not already satisfied, arms the
/// [`CONFIRM_TIMEOUT`] watchdog: on expiry without confirmation it executes
/// whatever [`Decision`] the pure core returns (reconnect or exit).
///
/// Called from the command router (HA → Tydom covers) and from the fire
/// reflex (`src/fire.rs`) — fire-reflex orders count too, since a shutter
/// that doesn't open on a confirmed fire is exactly the failure this module
/// exists to catch.
pub async fn record_order(
    bridge: &Arc<Bridge>,
    device_id: u64,
    endpoint_id: u64,
    target: u32,
    known_position: Option<u32>,
) {
    let generation = {
        let mut core = bridge.cover_watch.core.lock().await;
        core.order_sent((device_id, endpoint_id), target, known_position, Instant::now())
    };

    let Some(generation) = generation else { return };

    let bridge = bridge.clone();
    tokio::spawn(async move {
        tokio::time::sleep(CONFIRM_TIMEOUT).await;
        let decision = {
            let mut core = bridge.cover_watch.core.lock().await;
            core.on_timeout((device_id, endpoint_id), generation, Instant::now())
        };
        match decision {
            Decision::None => {}
            Decision::Reconnect => {
                warn!(
                    "Cover watchdog: {} unconfirmed position orders in {:?} — forcing Tydom reconnect",
                    RECONNECT_THRESHOLD, FAILURE_WINDOW
                );
                bridge.log_activity(
                    "error", "watchdog",
                    "Volets : plusieurs ordres de position sans effet → reconnexion Tydom forcée",
                ).await;
                bridge.tydom_reconnect_tx.notify_one();
            }
            Decision::Exit => {
                warn!(
                    "Cover watchdog: {} more unconfirmed position orders after forced reconnect — \
                     exiting (supervisor will relaunch)",
                    EXIT_THRESHOLD
                );
                bridge.log_activity(
                    "error", "watchdog",
                    "Volets : ordres de position toujours sans effet après reconnexion → redémarrage du pont",
                ).await;
                std::process::exit(0);
            }
        }
    });
}

/// Record a position push received from Tydom for `(device_id, endpoint_id)`
/// — confirms any pending order for that shutter whose target was reached.
pub async fn record_push(bridge: &Arc<Bridge>, device_id: u64, endpoint_id: u64, position: u32) {
    let mut core = bridge.cover_watch.core.lock().await;
    core.on_push((device_id, endpoint_id), position, Instant::now());
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: (u64, u64) = (1, 0);
    const B: (u64, u64) = (2, 0);
    const C: (u64, u64) = (3, 0);

    #[test]
    fn confirmed_by_push_within_tolerance() {
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();
        let gen = core.order_sent(A, 100, Some(0), t0).expect("not already at target");
        core.on_push(A, 98, t0 + Duration::from_secs(10));
        // Confirmed before the timeout fires: the timeout check is a no-op.
        assert_eq!(core.on_timeout(A, gen, t0 + CONFIRM_TIMEOUT), Decision::None);
    }

    #[test]
    fn already_at_target_arms_no_wait() {
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();
        // Known position 98, target 100: within POSITION_TOLERANCE (3).
        assert_eq!(core.order_sent(A, 100, Some(98), t0), None);
    }

    #[test]
    fn three_unconfirmed_in_window_trigger_reconnect() {
        // Three DIFFERENT shutters, each with its own wait in flight at once —
        // using the same shutter twice while its wait is still pending would
        // replace it instead (see `a_new_order_replaces_the_pending_wait_...`).
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();
        let g1 = core.order_sent(A, 100, Some(0), t0).unwrap();
        let g2 = core.order_sent(B, 0, Some(100), t0 + Duration::from_secs(1)).unwrap();
        let g3 = core.order_sent(C, 50, Some(100), t0 + Duration::from_secs(2)).unwrap();

        assert_eq!(core.on_timeout(A, g1, t0 + Duration::from_secs(120)), Decision::None);
        assert_eq!(core.on_timeout(B, g2, t0 + Duration::from_secs(121)), Decision::None);
        assert_eq!(core.on_timeout(C, g3, t0 + Duration::from_secs(122)), Decision::Reconnect);
    }

    #[test]
    fn two_more_unconfirmed_after_reconnect_trigger_exit() {
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();

        for (i, id) in [A, B, A].iter().enumerate() {
            let gen = core.order_sent(*id, 100, Some(0), t0 + Duration::from_secs(i as u64)).unwrap();
            let decision = core.on_timeout(*id, gen, t0 + Duration::from_secs(120 + i as u64));
            if i < 2 {
                assert_eq!(decision, Decision::None);
            } else {
                assert_eq!(decision, Decision::Reconnect);
            }
        }

        // Post-reconnect: EXIT_THRESHOLD (2) more unconfirmed orders → exit.
        let t1 = t0 + Duration::from_secs(300);
        let g4 = core.order_sent(A, 100, Some(0), t1).unwrap();
        assert_eq!(core.on_timeout(A, g4, t1 + Duration::from_secs(120)), Decision::None);
        let g5 = core.order_sent(B, 100, Some(0), t1 + Duration::from_secs(1)).unwrap();
        assert_eq!(core.on_timeout(B, g5, t1 + Duration::from_secs(121)), Decision::Exit);
    }

    #[test]
    fn a_confirmed_order_resets_the_counter() {
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();

        let g1 = core.order_sent(A, 100, Some(0), t0).unwrap();
        let g2 = core.order_sent(B, 100, Some(0), t0 + Duration::from_secs(1)).unwrap();
        assert_eq!(core.on_timeout(A, g1, t0 + Duration::from_secs(120)), Decision::None);
        assert_eq!(core.on_timeout(B, g2, t0 + Duration::from_secs(121)), Decision::None);

        // A confirmed order on a third shutter resets the streak to zero.
        let t2 = t0 + Duration::from_secs(122);
        let g3 = core.order_sent(A, 100, Some(0), t2).unwrap();
        core.on_push(A, 100, t2 + Duration::from_secs(1));
        assert_eq!(core.on_timeout(A, g3, t2 + Duration::from_secs(120)), Decision::None);

        // Two more unconfirmed orders now: still below the threshold of 3.
        let t3 = t2 + Duration::from_secs(130);
        let g4 = core.order_sent(A, 100, Some(0), t3).unwrap();
        let g5 = core.order_sent(B, 100, Some(0), t3 + Duration::from_secs(1)).unwrap();
        assert_eq!(core.on_timeout(A, g4, t3 + Duration::from_secs(120)), Decision::None);
        assert_eq!(core.on_timeout(B, g5, t3 + Duration::from_secs(121)), Decision::None);
    }

    #[test]
    fn a_new_order_replaces_the_pending_wait_without_double_counting() {
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();

        let g1 = core.order_sent(A, 100, Some(0), t0).unwrap();
        // Replace before the first wait times out.
        let g2 = core.order_sent(A, 50, Some(100), t0 + Duration::from_secs(5)).unwrap();
        assert_ne!(g1, g2);

        // The stale first wait's timeout fires later: must be a no-op (replaced).
        assert_eq!(core.on_timeout(A, g1, t0 + Duration::from_secs(120)), Decision::None);

        // Only the second wait's eventual timeout counts as a failure.
        let d = core.on_timeout(A, g2, t0 + Duration::from_secs(125));
        assert_eq!(d, Decision::None);

        // Two more real failures (not three) should now trigger reconnect,
        // proving the replaced wait above was never counted.
        let g3 = core.order_sent(B, 100, Some(0), t0 + Duration::from_secs(126)).unwrap();
        let g4 = core.order_sent(A, 100, Some(0), t0 + Duration::from_secs(127)).unwrap();
        assert_eq!(core.on_timeout(B, g3, t0 + Duration::from_secs(246)), Decision::None);
        assert_eq!(core.on_timeout(A, g4, t0 + Duration::from_secs(247)), Decision::Reconnect);
    }

    #[test]
    fn failures_outside_the_sliding_window_do_not_accumulate() {
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();

        let g1 = core.order_sent(A, 100, Some(0), t0).unwrap();
        assert_eq!(core.on_timeout(A, g1, t0 + Duration::from_secs(120)), Decision::None);

        // Second failure far outside FAILURE_WINDOW (5 min) after the first.
        let t1 = t0 + Duration::from_secs(120) + FAILURE_WINDOW + Duration::from_secs(1);
        let g2 = core.order_sent(B, 100, Some(0), t1).unwrap();
        assert_eq!(core.on_timeout(B, g2, t1 + Duration::from_secs(120)), Decision::None);

        let t2 = t1 + Duration::from_secs(121);
        let g3 = core.order_sent(A, 100, Some(0), t2).unwrap();
        // Only the second failure (g2) is still within the window of this
        // third failure — total 2, still below RECONNECT_THRESHOLD (3).
        assert_eq!(core.on_timeout(A, g3, t2 + Duration::from_secs(1)), Decision::None);
    }

    #[test]
    fn movement_without_reaching_target_confirms() {
        // Stopped by hand or by an obstacle halfway: the link worked.
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();
        let gen = core.order_sent(A, 100, Some(0), t0).unwrap();
        core.on_push(A, 40, t0 + Duration::from_secs(20));
        assert_eq!(core.on_timeout(A, gen, t0 + CONFIRM_TIMEOUT), Decision::None);
    }

    #[test]
    fn unchanged_position_push_does_not_confirm() {
        // A periodic refresh repeating the old position is not a movement.
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();
        let gen = core.order_sent(A, 100, Some(0), t0).unwrap();
        core.on_push(A, 0, t0 + Duration::from_secs(30));
        assert!(core.pending.contains_key(&A));
        let _ = core.on_timeout(A, gen, t0 + CONFIRM_TIMEOUT);
        assert_eq!(core.failures.len(), 1);
    }

    #[test]
    fn already_at_target_order_does_not_reset_the_streak() {
        let mut core = CoverWatchCore::new();
        let t0 = Instant::now();
        let g1 = core.order_sent(A, 100, Some(0), t0).unwrap();
        let g2 = core.order_sent(B, 100, Some(0), t0 + Duration::from_secs(1)).unwrap();
        assert_eq!(core.on_timeout(A, g1, t0 + CONFIRM_TIMEOUT), Decision::None);
        assert_eq!(core.on_timeout(B, g2, t0 + CONFIRM_TIMEOUT), Decision::None);
        // HA re-sends a position C already has: no wait, no reset.
        assert_eq!(core.order_sent(C, 50, Some(50), t0 + Duration::from_secs(130)), None);
        let g3 = core.order_sent(A, 100, Some(0), t0 + Duration::from_secs(131)).unwrap();
        assert_eq!(
            core.on_timeout(A, g3, t0 + Duration::from_secs(131) + CONFIRM_TIMEOUT),
            Decision::Reconnect
        );
    }
}
