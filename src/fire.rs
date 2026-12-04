//! Fire reflex — house law **S1 bis** (17/10/2026), the bridge's own copy of S1.
//!
//! S1: a confirmed fire opens the seven shutters, without condition. Home
//! Assistant already does it (`automation.volets_incendie_ouverture_evacuation`).
//! This module does it **a second time, without Home Assistant**: the bridge runs
//! as a Home Assistant OS add-on, independent of HA Core, so if HA Core is down, updating or
//! broken by a bad config, the shutters still open. Opening a shutter that is
//! already open does nothing, so both executors can act together.
//!
//! The rule is the same as `binary_sensor.incendie_reel` — keep them identical:
//! - **input**: the smoke detectors, read straight from zigbee2mqtt
//!   (`<base>/<name>`, JSON field `smoke`), not through HA;
//! - **confirmed** when two detectors report smoke at the same time (immediate),
//!   or one keeps reporting it for 30 s;
//! - **action**: every cover to position 100 now, then every 30 s for 5 min, and
//!   for as long as the fire stays confirmed;
//! - **guard**: while *any* detector reports smoke, every command that would
//!   close a cover (`DOWN`, or a position below 100) is refused, wherever it
//!   comes from (see `command_router`);
//! - **never**: lock, arm or disarm. The reflex only opens.
//!
//! A detector that stopped reporting (dead battery) simply never says `smoke:
//! true`: it does not count, exactly as for HA. Configuration (environment, set
//! by the add-on options): `FIRE_REFLEX` (default on), `FIRE_SMOKE_DETECTORS`
//! (comma-separated zigbee2mqtt names; empty = reflex inactive) and
//! `FIRE_Z2M_BASE` (default `zigbee2mqtt`).

use crate::bridge::Bridge;
use crate::mqtt::{MqttDevice, MqttPublisher};
use crate::tydom::TydomApi;
use log::{error, info, warn};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One detector alone must report smoke this long to confirm a fire.
pub const SINGLE_DETECTOR_HOLD: Duration = Duration::from_secs(30);
/// Covers are re-opened this often during a fire (one may be stuck mid-course,
/// and the Tydom closes them by itself when the alarm arms).
pub const REOPEN_EVERY: Duration = Duration::from_secs(30);
/// Minimum length of the re-opening phase after a confirmation.
pub const REOPEN_FOR_AT_LEAST: Duration = Duration::from_secs(300);

/// Configuration of the reflex, read once from the environment.
#[derive(Debug, Clone)]
pub struct FireConfig {
    pub enabled: bool,
    pub z2m_base: String,
    pub detectors: Vec<String>,
}

impl FireConfig {
    pub fn from_env() -> Self {
        Self::from_values(
            std::env::var("FIRE_REFLEX").ok().as_deref(),
            std::env::var("FIRE_Z2M_BASE").ok().as_deref(),
            std::env::var("FIRE_SMOKE_DETECTORS").ok().as_deref(),
        )
    }

    fn from_values(enabled: Option<&str>, base: Option<&str>, detectors: Option<&str>) -> Self {
        let enabled = enabled
            .map(|s| s != "0" && !s.eq_ignore_ascii_case("false"))
            .unwrap_or(true);
        let z2m_base = base.filter(|s| !s.is_empty()).unwrap_or("zigbee2mqtt").to_string();
        let detectors = detectors
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        Self { enabled, z2m_base, detectors }
    }

    /// True when the reflex can act: switched on, with at least one detector.
    pub fn active(&self) -> bool {
        self.enabled && !self.detectors.is_empty()
    }

    /// The MQTT topics to subscribe to (one per detector).
    pub fn topics(&self) -> Vec<String> {
        if !self.active() {
            return Vec::new();
        }
        self.detectors.iter().map(|d| format!("{}/{}", self.z2m_base, d)).collect()
    }

    /// Detector name for a topic, if it is one of ours.
    fn detector_for(&self, topic: &str) -> Option<&str> {
        let rest = topic.strip_prefix(&self.z2m_base)?.strip_prefix('/')?;
        self.detectors.iter().map(String::as_str).find(|d| *d == rest)
    }
}

/// Which detectors report smoke, and since when. Pure: time is passed in.
#[derive(Debug, Default)]
pub struct SmokeState {
    since: HashMap<String, Instant>,
}

impl SmokeState {
    /// Record a detector's report. `smoke = false` clears it.
    pub fn update(&mut self, detector: &str, smoke: bool, now: Instant) {
        if smoke {
            self.since.entry(detector.to_string()).or_insert(now);
        } else {
            self.since.remove(detector);
        }
    }

    /// At least one detector reports smoke (the closing guard).
    pub fn any_smoke(&self) -> bool {
        !self.since.is_empty()
    }

    /// Fire confirmed: two detectors at once, or one held for 30 s.
    pub fn confirmed(&self, now: Instant) -> bool {
        self.since.len() >= 2
            || self.since.values().any(|t| now.duration_since(*t) >= SINGLE_DETECTOR_HOLD)
    }

    /// Detectors currently reporting smoke, sorted (for messages).
    pub fn detectors(&self) -> Vec<String> {
        let mut v: Vec<String> = self.since.keys().cloned().collect();
        v.sort();
        v
    }
}

/// Read the `smoke` field of a zigbee2mqtt state message. `None` when the
/// message does not carry it (battery, link quality… updates).
pub fn parse_smoke(payload: &str) -> Option<bool> {
    serde_json::from_str::<serde_json::Value>(payload)
        .ok()?
        .get("smoke")?
        .as_bool()
}

/// What the timer should do at a given tick. Pure, so it can be tested.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// A fire was just confirmed: start an episode and open now.
    Start,
    /// Re-open (30 s elapsed during an episode).
    Reopen,
    /// The episode is over: fire no longer confirmed and 5 min have passed.
    End,
}

/// Decide the next step from the episode state. `episode` = (start, last opening).
pub fn next_step(confirmed: bool, episode: Option<(Instant, Instant)>, now: Instant) -> Step {
    match episode {
        None if confirmed => Step::Start,
        None => Step::Nothing,
        Some((start, last_open)) => {
            let in_window = now.duration_since(start) < REOPEN_FOR_AT_LEAST;
            if !confirmed && !in_window {
                Step::End
            } else if now.duration_since(last_open) >= REOPEN_EVERY {
                Step::Reopen
            } else {
                Step::Nothing
            }
        }
    }
}

/// True when a cover command would close it (refused while there is smoke).
pub fn is_closing_command(action: &str, payload: &str) -> bool {
    match action {
        "set_positionCmd" => payload.eq_ignore_ascii_case("DOWN"),
        "set_position" => payload.trim().parse::<u32>().map(|p| p < 100).unwrap_or(false),
        _ => false,
    }
}

/// The reflex itself: shared state plus the timer task.
pub struct FireReflex {
    pub config: FireConfig,
    state: Mutex<SmokeState>,
    /// Mirror of `state.any_smoke()`, readable without the lock by the router.
    smoke_present: AtomicBool,
    /// True during a fire episode (from confirmation to `Step::End`); what the
    /// "Réflexe incendie" sensor shows, republished on every MQTT reconnect.
    pub episode_active: AtomicBool,
}

impl FireReflex {
    pub fn new(config: FireConfig) -> Self {
        if config.active() {
            info!("Fire reflex (S1 bis): on, detectors {:?} under {}/", config.detectors, config.z2m_base);
        } else {
            info!("Fire reflex (S1 bis): off (FIRE_REFLEX=0 or no FIRE_SMOKE_DETECTORS)");
        }
        Self { config, state: Mutex::new(SmokeState::default()), smoke_present: AtomicBool::new(false), episode_active: AtomicBool::new(false) }
    }

    /// Feed an incoming MQTT message. Returns true when the topic was one of the
    /// smoke detectors (the caller then stops routing it).
    ///
    /// A **retained** `smoke: true` is ignored: it may be an old report kept by
    /// the broker, replayed on every reconnect, and must never open the house on
    /// its own. A retained `smoke: false` is accepted (it can only lower the guard
    /// for a detector that is not reporting smoke now).
    pub fn on_mqtt(&self, topic: &str, payload: &str, retained: bool) -> bool {
        let Some(detector) = self.config.detector_for(topic) else { return false };
        if let Some(smoke) = parse_smoke(payload) {
            if smoke && retained {
                warn!("Fire reflex: retained smoke=true from {} ignored (could be stale)", detector);
                return true;
            }
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let before = st.any_smoke();
            st.update(detector, smoke, Instant::now());
            let after = st.any_smoke();
            self.smoke_present.store(after, Ordering::SeqCst);
            if smoke {
                warn!("Fire reflex: SMOKE reported by {}", detector);
            } else if before && !after {
                info!("Fire reflex: no detector reports smoke any more");
            }
        }
        true
    }

    /// While any detector reports smoke, covers must not close (S1 bis guard).
    pub fn blocks_closing(&self) -> bool {
        self.smoke_present.load(Ordering::SeqCst)
    }

    /// Start the 1 s timer that opens the covers. Does nothing if inactive.
    pub fn spawn(self: Arc<Self>, tydom: Arc<TydomApi>, bridge: Arc<Bridge>, publisher: Arc<MqttPublisher>) {
        if !self.config.active() {
            return;
        }
        tokio::spawn(async move {
            let mut episode: Option<(Instant, Instant)> = None;
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            loop {
                tick.tick().await;
                let now = Instant::now();
                let (confirmed, who) = {
                    let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    (st.confirmed(now), st.detectors())
                };
                match next_step(confirmed, episode, now) {
                    Step::Nothing => {}
                    Step::Start => {
                        error!("Fire reflex: FIRE CONFIRMED ({}) — opening all covers (S1 bis)", who.join(", "));
                        bridge.alarm_audit.append("bridge", "FIRE_REFLEX",
                            &format!("Incendie confirmé ({}) : ouverture des volets par le pont (S1 bis)", who.join(", ")),
                            serde_json::json!({ "detectors": who }));
                        publisher.publish_event("fire_reflex", "bridge",
                            &format!("Incendie confirmé ({}) : le pont ouvre tous les volets", who.join(", ")),
                            serde_json::json!({ "detectors": who })).await;
                        self.episode_active.store(true, Ordering::SeqCst);
                        publisher.publish_fire_reflex_state(true).await;
                        open_all_covers(&tydom, &bridge).await;
                        episode = Some((now, now));
                    }
                    Step::Reopen => {
                        open_all_covers(&tydom, &bridge).await;
                        if let Some((start, _)) = episode {
                            episode = Some((start, now));
                        }
                    }
                    Step::End => {
                        info!("Fire reflex: episode over");
                        bridge.alarm_audit.append("bridge", "FIRE_REFLEX_END",
                            "Fin de l'épisode incendie côté pont", serde_json::json!({}));
                        self.episode_active.store(false, Ordering::SeqCst);
                        publisher.publish_fire_reflex_state(false).await;
                        episode = None;
                    }
                }
            }
        });
    }
}

/// Every cover the bridge knows, to position 100. Errors are logged and the
/// next cover is tried: one stuck shutter must not stop the others.
///
/// Each accepted order is also registered with the cover watchdog
/// (`crate::tydom::cover_watch`) — a shutter that doesn't actually open on a
/// confirmed fire is exactly the kind of silent failure that module exists
/// to catch, so fire-reflex orders count too.
async fn open_all_covers(tydom: &TydomApi, bridge: &Arc<Bridge>) {
    for dev in bridge.mqtt_store.get_all().await {
        if let MqttDevice::Cover(c) = dev {
            let known_position = c.position;
            match tydom.set_data(c.device_id, c.endpoint_id, "position", serde_json::json!(100)).await {
                Ok(_) => {
                    info!("Fire reflex: {} → 100", c.name);
                    crate::tydom::cover_watch::record_order(
                        bridge, c.device_id, c.endpoint_id, 100, known_position,
                    ).await;
                }
                Err(e) => warn!("Fire reflex: opening {} failed: {}", c.name, e),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> FireConfig {
        FireConfig::from_values(None, None, Some("smoke_kitchen, smoke_hall"))
    }

    #[test]
    fn config_defaults_and_topics() {
        let c = cfg();
        assert!(c.enabled && c.active());
        assert_eq!(c.topics(), vec!["zigbee2mqtt/smoke_kitchen", "zigbee2mqtt/smoke_hall"]);
        assert_eq!(c.detector_for("zigbee2mqtt/smoke_hall"), Some("smoke_hall"));
        assert_eq!(c.detector_for("zigbee2mqtt/smoke_hall/availability"), None);
        assert_eq!(c.detector_for("zigbee2mqtt/other"), None);
        assert!(!FireConfig::from_values(Some("0"), None, Some("a")).active());
        assert!(!FireConfig::from_values(None, None, None).active(), "no detector, no reflex");
    }

    #[test]
    fn one_detector_confirms_after_30_s_only() {
        let t0 = Instant::now();
        let mut s = SmokeState::default();
        s.update("smoke_hall", true, t0);
        assert!(s.any_smoke());
        assert!(!s.confirmed(t0 + Duration::from_secs(29)));
        assert!(s.confirmed(t0 + Duration::from_secs(30)));
    }

    #[test]
    fn two_detectors_confirm_at_once() {
        let t0 = Instant::now();
        let mut s = SmokeState::default();
        s.update("smoke_hall", true, t0);
        s.update("smoke_kitchen", true, t0);
        assert!(s.confirmed(t0));
    }

    #[test]
    fn a_repeated_report_does_not_reset_the_30_s() {
        let t0 = Instant::now();
        let mut s = SmokeState::default();
        s.update("smoke_hall", true, t0);
        s.update("smoke_hall", true, t0 + Duration::from_secs(20));
        assert!(s.confirmed(t0 + Duration::from_secs(30)));
    }

    #[test]
    fn smoke_false_clears_the_detector() {
        let t0 = Instant::now();
        let mut s = SmokeState::default();
        s.update("smoke_hall", true, t0);
        s.update("smoke_hall", false, t0 + Duration::from_secs(5));
        assert!(!s.any_smoke());
        assert!(!s.confirmed(t0 + Duration::from_secs(60)));
    }

    #[test]
    fn parse_only_the_smoke_field() {
        assert_eq!(parse_smoke(r#"{"smoke":true,"battery":90}"#), Some(true));
        assert_eq!(parse_smoke(r#"{"smoke":false}"#), Some(false));
        assert_eq!(parse_smoke(r#"{"battery":90}"#), None);
        assert_eq!(parse_smoke("online"), None);
    }

    #[test]
    fn episode_opens_now_then_every_30_s_for_at_least_5_min() {
        let t0 = Instant::now();
        assert_eq!(next_step(true, None, t0), Step::Start);
        let ep = Some((t0, t0));
        assert_eq!(next_step(true, ep, t0 + Duration::from_secs(29)), Step::Nothing);
        assert_eq!(next_step(true, ep, t0 + Duration::from_secs(30)), Step::Reopen);
        // smoke gone after 1 min: keep re-opening until 5 min
        assert_eq!(next_step(false, Some((t0, t0 + Duration::from_secs(60))), t0 + Duration::from_secs(90)), Step::Reopen);
        assert_eq!(next_step(false, Some((t0, t0 + Duration::from_secs(270))), t0 + Duration::from_secs(300)), Step::End);
        // still confirmed after 5 min: keep going
        assert_eq!(next_step(true, Some((t0, t0 + Duration::from_secs(300))), t0 + Duration::from_secs(330)), Step::Reopen);
        assert_eq!(next_step(false, None, t0), Step::Nothing);
    }

    #[test]
    fn closing_commands_are_recognised() {
        assert!(is_closing_command("set_positionCmd", "DOWN"));
        assert!(!is_closing_command("set_positionCmd", "UP"));
        assert!(!is_closing_command("set_positionCmd", "STOP"));
        assert!(is_closing_command("set_position", "0"));
        assert!(is_closing_command("set_position", "99"));
        assert!(!is_closing_command("set_position", "100"));
        assert!(!is_closing_command("set_level", "0"));
    }

    #[test]
    fn reflex_reads_its_topics_and_raises_the_guard() {
        let r = FireReflex::new(cfg());
        assert!(!r.blocks_closing());
        assert!(!r.on_mqtt("tydombridge/cover/x/set_position", "0", false), "not a detector topic");
        assert!(r.on_mqtt("zigbee2mqtt/smoke_hall", r#"{"smoke":true}"#, false));
        assert!(r.blocks_closing());
        assert!(r.on_mqtt("zigbee2mqtt/smoke_hall", r#"{"smoke":false}"#, false));
        assert!(!r.blocks_closing());
    }

    #[test]
    fn retained_smoke_true_is_ignored() {
        let r = FireReflex::new(cfg());
        assert!(r.on_mqtt("zigbee2mqtt/smoke_hall", r#"{"smoke":true}"#, true));
        assert!(!r.blocks_closing(), "a retained (possibly stale) smoke report must not count");
    }
}
