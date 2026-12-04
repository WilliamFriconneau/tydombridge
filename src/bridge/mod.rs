//! Bridge orchestrator — central hub connecting Tydom and MQTT/HA.
//!
//! The `Bridge` struct owns the `DeviceStore` (a thread-safe collection of
//! typed `BridgeDevice`s) and coordinates between the Tydom client
//! and MQTT publisher.

pub mod config;
pub mod device;
pub mod error;
pub mod mqtt_store;

pub use config::*;
pub use device::*;
pub use error::Result;
pub use mqtt_store::*;

use crate::mqtt::MqttDevice;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, Mutex};
use serde::{Serialize, Deserialize};

fn now_ts() -> u64 {
    crate::activity_log::now_u64()
}

/// Activity log entry for the admin panel.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityLog {
    pub timestamp: u64,
    pub level: String,  // "info", "warn", "error"
    pub source: String, // "tydom", "hap", "mqtt", "system"
    pub message: String,
}

/// Notification sent when one or more devices have been updated.
#[derive(Debug, Clone)]
pub enum DeviceEvent {
    /// All devices have been (re)loaded from Tydom.
    FullRefresh,
    /// A single device's state has changed.
    DeviceUpdated,
}

/// Snapshot of connection counters for the status API.
#[derive(Debug, Clone, Serialize)]
pub struct ConnectionSnapshot {
    pub tydom_connected: bool,
    pub tydom_last_seen: u64,
    pub tydom_last_incoming: u64,
    pub tydom_last_outgoing: u64,
    pub tydom_mac: String,
    pub tydom_mode: String,
    pub alarm_mode: String,
    pub mqtt_last_publish: u64,
}

/// The bridge core.  Created once at startup and shared across tasks.
pub struct Bridge {
    pub mqtt_store: MqttStore,
    /// MQTT publisher subscribes to this for real-time device updates.
    pub events_tx: broadcast::Sender<DeviceEvent>,
    pub alarm_config: AlarmConfig,
    pub watchdog_config: WatchdogConfig,
    pub alarm_mode: Arc<Mutex<AlarmBridgeMode>>,
    /// True when the last Tydom poll/push succeeded.
    pub tydom_connected: Arc<AtomicBool>,
    /// Unix timestamp (seconds) of the last successful Tydom communication.
    pub tydom_last_seen: Arc<AtomicU64>,
    /// Unix timestamp (seconds) of the last message received from Tydom.
    pub tydom_last_incoming: Arc<AtomicU64>,
    /// Unix timestamp (seconds) when the current Tydom connection was established.
    /// Used as silence reference before any push has been received on this connection.
    pub tydom_connected_at: Arc<AtomicU64>,
    /// Bumped each time a Tydom session has finished its initial load (config,
    /// refresh/all, devices): only then is an order sent on it heard by the panel.
    pub tydom_sessions_ready: Arc<AtomicU64>,
    /// Unix timestamp (seconds) of the last message sent to Tydom.
    pub tydom_last_outgoing: Arc<AtomicU64>,
    /// Unix timestamp (seconds) of the last MQTT publish.
    pub mqtt_last_publish: Arc<AtomicU64>,
    /// Activity log for admin panel (circular buffer, last 100 entries)
    pub activity_logs: Arc<Mutex<Vec<ActivityLog>>>,
    /// Trigger for Tydom reconnection
    pub tydom_reconnect_tx: Arc<tokio::sync::Notify>,
    /// Trigger for MQTT reconnection
    pub mqtt_reconnect_tx: Arc<tokio::sync::Notify>,
    /// Trigger for application restart
    pub restart_tx: Arc<tokio::sync::Notify>,
    /// Trigger for an on-demand refresh_all (re-push device state from Tydom)
    pub refresh_devices_tx: Arc<tokio::sync::Notify>,

    // ── Watchdog tracking ──────────────────────────────────────────────────
    /// Unix timestamp when Tydom went offline, or process start if never connected.
    /// 0 = currently connected.
    pub tydom_disconnected_at: Arc<AtomicU64>,
    /// Total number of successful Tydom (re)connections since process start.
    pub tydom_reconnect_count: Arc<AtomicU64>,
    /// True when MQTT broker is reachable (ConnAck received).
    pub mqtt_connected: Arc<AtomicBool>,
    /// Unix timestamp when MQTT went offline, or process start if never connected.
    /// 0 = currently connected.
    pub mqtt_disconnected_at: Arc<AtomicU64>,
    /// Total number of successful MQTT (re)connections since process start.
    pub mqtt_reconnect_count: Arc<AtomicU64>,
    /// Unix timestamp of the last *genuine* push activity from Tydom — only
    /// updated by `record_tydom_incoming()` (push callback). Survives connection
    /// flapping. The silence watchdog uses this to detect zombie connections
    /// regardless of how many times `tydom_connected` flipped.
    pub tydom_last_meaningful_activity_at: Arc<AtomicU64>,
    /// Persistent alarm audit log — append-only file for forensics.
    pub alarm_audit: crate::alarm::AlarmAuditLog,
    /// Unix timestamp of the main watchdog loop's last completed tick.
    /// Touched ONLY via a plain atomic store (never behind a Mutex) so the
    /// independent deadman-switch task (see `watchdog::spawn_watchdog_tasks`)
    /// can detect a hung watchdog loop without risking a deadlock of its own.
    pub watchdog_heartbeat: Arc<AtomicU64>,
    /// True while a Phase-7 soft-reconnect-then-verify fallback task is already
    /// in flight for the "Tydom disconnected too long" watchdog check — prevents
    /// spawning a new one on every 10s tick while still disconnected (see
    /// `watchdog.rs`'s check #1). Cleared when that task ends (recovered or exited).
    pub tydom_forced_reconnect_fallback_pending: Arc<AtomicBool>,
    /// Fire reflex, law S1 bis (see `crate::fire`): reads the smoke detectors
    /// from zigbee2mqtt and guards cover commands.
    pub fire: Arc<crate::fire::FireReflex>,
    /// Counts position orders Tydom accepts but never executes — forces a
    /// reconnect, then exits the process, if the pattern repeats (see
    /// `crate::tydom::cover_watch`).
    pub cover_watch: crate::tydom::cover_watch::CoverWatch,
    /// What the gateway declares for each endpoint (`/devices/meta` and
    /// `/devices/cmeta`), reloaded on each Tydom session (see `crate::meta`).
    pub meta: Arc<std::sync::RwLock<Vec<crate::meta::EndpointMeta>>>,
    /// True while an arm transition runs (alarm/transition.rs): a transient
    /// "disarmed" from the panel is then not published (see MqttPublisher).
    pub alarm_arming: Arc<AtomicBool>,
}

impl Bridge {
    pub fn new(alarm_config: AlarmConfig, watchdog_config: WatchdogConfig) -> Self {
        // Buffer size 64
        let (events_tx, _) = broadcast::channel(64);

        // Initialise disconnected timestamps to process start time.
        // This ensures the watchdog can detect "never connected" after the grace period,
        // even if the process never successfully reached Tydom or MQTT.
        let startup_ts = now_ts();

        let bridge = Self {
            mqtt_store: MqttStore::new(),
            events_tx: events_tx.clone(),
            alarm_config: alarm_config.clone(),
            watchdog_config,
            alarm_mode: Arc::new(Mutex::new(alarm_config.bridge_mode.clone())),
            tydom_connected: Arc::new(AtomicBool::new(false)),
            tydom_last_seen: Arc::new(AtomicU64::new(0)),
            tydom_last_incoming: Arc::new(AtomicU64::new(0)),
            tydom_connected_at: Arc::new(AtomicU64::new(0)),
            tydom_sessions_ready: Arc::new(AtomicU64::new(0)),
            tydom_last_outgoing: Arc::new(AtomicU64::new(0)),
            mqtt_last_publish: Arc::new(AtomicU64::new(0)),
            activity_logs: Arc::new(Mutex::new(Vec::with_capacity(100))),
            tydom_reconnect_tx: Arc::new(tokio::sync::Notify::new()),
            mqtt_reconnect_tx: Arc::new(tokio::sync::Notify::new()),
            restart_tx: Arc::new(tokio::sync::Notify::new()),
            refresh_devices_tx: Arc::new(tokio::sync::Notify::new()),
            // Set to startup time so "never connected" is detected by watchdog after grace period.
            tydom_disconnected_at: Arc::new(AtomicU64::new(startup_ts)),
            tydom_reconnect_count: Arc::new(AtomicU64::new(0)),
            mqtt_connected: Arc::new(AtomicBool::new(false)),
            mqtt_disconnected_at: Arc::new(AtomicU64::new(startup_ts)),
            mqtt_reconnect_count: Arc::new(AtomicU64::new(0)),
            tydom_last_meaningful_activity_at: Arc::new(AtomicU64::new(0)),
            alarm_audit: crate::alarm::AlarmAuditLog::new(
                crate::bridge::config::data_dir().join("alarm_events.log")
            ),
            watchdog_heartbeat: Arc::new(AtomicU64::new(startup_ts)),
            tydom_forced_reconnect_fallback_pending: Arc::new(AtomicBool::new(false)),
            fire: Arc::new(crate::fire::FireReflex::new(crate::fire::FireConfig::from_env())),
            cover_watch: crate::tydom::cover_watch::CoverWatch::new(),
            meta: Arc::new(std::sync::RwLock::new(Vec::new())),
            alarm_arming: Arc::new(AtomicBool::new(false)),
        };

        // Wire MqttStore to send events through the same channel
        let mqtt_store = bridge.mqtt_store.clone();
        tokio::spawn(async move {
            mqtt_store.set_events_tx(events_tx).await;
        });

        bridge
    }

    /// Result is a snapshot of all devices in MqttDevice format
    pub async fn snapshot(&self) -> Vec<MqttDevice> {
        self.mqtt_store.get_all().await
    }

    /// Get all alarms
    pub async fn get_alarms(&self) -> Vec<MqttDevice> {
        self.mqtt_store.get_alarms().await
    }

    /// Log an activity event. Keeps only the last 100 entries.
    pub async fn log_activity(&self, level: &str, source: &str, message: &str) {
        let entry = ActivityLog {
            timestamp: now_ts(),
            level: level.to_string(),
            source: source.to_string(),
            message: message.to_string(),
        };

        let mut logs = self.activity_logs.lock().await;
        logs.push(entry);
        if logs.len() > 100 {
            let excess = logs.len() - 100;
            logs.drain(0..excess);
        }
    }

    /// Mark Tydom as connected/disconnected and record timestamps for watchdog.
    ///
    /// Memory ordering: ancillary fields are written before the boolean flips
    /// (Release on the store), and readers use Acquire on the boolean to see
    /// a coherent snapshot of the dependent fields. We rely on the fact that
    /// each caller path is single-threaded (TydomClient task for Tydom side,
    /// MQTT eventloop for MQTT side) so concurrent calls to the SAME setter
    /// don't happen — only the cross-side reader is a concern.
    pub async fn set_tydom_connected(&self, connected: bool) {
        let was_connected = self.tydom_connected.load(Ordering::Relaxed);
        if connected {
            let ts = now_ts();
            self.tydom_last_seen.store(ts, Ordering::Relaxed);
            self.tydom_connected_at.store(ts, Ordering::Relaxed);
            // Reset incoming timestamp so silence is measured from this connection start,
            // not from a push received in a previous (now dead) connection.
            self.tydom_last_incoming.store(0, Ordering::Relaxed);
            self.tydom_disconnected_at.store(0, Ordering::Relaxed);
            // Release: makes the writes above visible to any reader doing
            // an Acquire load on tydom_connected.
            self.tydom_connected.store(true, Ordering::Release);
            if !was_connected {
                self.tydom_reconnect_count.fetch_add(1, Ordering::Relaxed);
                self.log_activity("info", "tydom", "Connexion rétablie").await;
            }
        } else {
            let stamp_now = was_connected
                || self.tydom_disconnected_at.load(Ordering::Relaxed) == 0;
            if stamp_now {
                self.tydom_disconnected_at.store(now_ts(), Ordering::Relaxed);
            }
            self.tydom_connected_at.store(0, Ordering::Relaxed);
            self.tydom_connected.store(false, Ordering::Release);
            if was_connected {
                self.log_activity("warn", "tydom", "Connexion perdue").await;
            }
        }
    }

    /// Mark MQTT broker as connected/disconnected.
    /// See `set_tydom_connected` for the memory-ordering rationale.
    pub async fn set_mqtt_connected(&self, connected: bool) {
        let was_connected = self.mqtt_connected.load(Ordering::Relaxed);
        if connected {
            self.mqtt_disconnected_at.store(0, Ordering::Relaxed);
            self.mqtt_connected.store(true, Ordering::Release);
            if !was_connected {
                self.mqtt_reconnect_count.fetch_add(1, Ordering::Relaxed);
                self.log_activity("info", "mqtt", "MQTT broker connecté").await;
            }
        } else {
            let stamp_now = was_connected
                || self.mqtt_disconnected_at.load(Ordering::Relaxed) == 0;
            if stamp_now {
                self.mqtt_disconnected_at.store(now_ts(), Ordering::Relaxed);
            }
            self.mqtt_connected.store(false, Ordering::Release);
            if was_connected {
                self.log_activity("warn", "mqtt", "MQTT broker déconnecté").await;
            }
        }
    }

    /// Seconds since Tydom went offline. Returns 0 if currently connected.
    pub fn tydom_disconnected_secs(&self) -> u64 {
        let at = self.tydom_disconnected_at.load(Ordering::Relaxed);
        if at == 0 { return 0; }
        now_ts().saturating_sub(at)
    }

    /// Seconds since MQTT went offline. Returns 0 if currently connected.
    pub fn mqtt_disconnected_secs(&self) -> u64 {
        let at = self.mqtt_disconnected_at.load(Ordering::Relaxed);
        if at == 0 { return 0; }
        now_ts().saturating_sub(at)
    }

    /// Seconds since the last push message received from Tydom.
    ///
    /// If no push received yet on this connection, measures from connection start
    /// (`tydom_connected_at`) so zombie connections are detected even before the
    /// first push. Returns 0 when Tydom is not connected.
    pub fn tydom_last_incoming_age_secs(&self) -> u64 {
        if !self.tydom_connected.load(Ordering::Relaxed) {
            return 0; // not connected — disconnect watchdog handles it, not silence watchdog
        }
        let last_push = self.tydom_last_incoming.load(Ordering::Relaxed);
        let connected_at = self.tydom_connected_at.load(Ordering::Relaxed);
        // Use whichever is more recent: last real push or connection establishment.
        // This catches the case where the connection appears alive but Tydom never
        // sends any device updates (zombie connection or silent Tydom-side failure).
        let reference = last_push.max(connected_at);
        if reference == 0 { return 0; }
        now_ts().saturating_sub(reference)
    }

    /// Get a copy of the activity logs for the API.
    pub async fn get_activity_logs(&self) -> Vec<ActivityLog> {
        let logs = self.activity_logs.lock().await;
        logs.clone()
    }

    /// Returns true if Tydom is currently connected.
    /// Acquire ordering so reads of dependent timestamps see a coherent snapshot.
    pub fn is_tydom_connected(&self) -> bool {
        self.tydom_connected.load(Ordering::Acquire)
    }

    /// Record an incoming push message from Tydom.
    /// Also updates `tydom_last_meaningful_activity_at` — the canonical signal
    /// the silence watchdog uses to detect zombie connections.
    pub fn record_tydom_incoming(&self) {
        let ts = now_ts();
        self.tydom_last_incoming.store(ts, Ordering::Relaxed);
        self.tydom_last_seen.store(ts, Ordering::Relaxed);
        self.tydom_last_meaningful_activity_at.store(ts, Ordering::Relaxed);
    }

    /// Seconds since the last genuine push activity (zombie-connection detector).
    /// Returns 0 if no push has ever been received (startup grace period —
    /// the disconnect watchdog covers the "never connected" case).
    pub fn tydom_meaningful_silence_secs(&self) -> u64 {
        let at = self.tydom_last_meaningful_activity_at.load(Ordering::Relaxed);
        if at == 0 { return 0; }
        now_ts().saturating_sub(at)
    }

    /// Seconds elapsed since the last successful Tydom communication (incoming or outgoing keepalive).
    /// Used to decide whether to publish health=offline on connection loss.
    pub fn secs_since_last_tydom_activity(&self) -> u64 {
        let last = self.tydom_last_seen.load(Ordering::Relaxed);
        if last == 0 { return u64::MAX; }
        now_ts().saturating_sub(last)
    }

    /// Record an outgoing message to Tydom.
    pub fn record_tydom_outgoing(&self) {
        self.tydom_last_outgoing.store(now_ts(), Ordering::Relaxed);
    }

    /// Record an MQTT publish.
    pub fn record_mqtt_publish(&self) {
        self.mqtt_last_publish.store(now_ts(), Ordering::Relaxed);
    }

    /// Returns a snapshot of live connection counters for the status API.
    pub async fn connection_snapshot(&self, tydom_mac: String, tydom_mode: String) -> ConnectionSnapshot {
        ConnectionSnapshot {
            tydom_connected: self.tydom_connected.load(Ordering::Relaxed),
            tydom_last_seen: self.tydom_last_seen.load(Ordering::Relaxed),
            tydom_last_incoming: self.tydom_last_incoming.load(Ordering::Relaxed),
            tydom_last_outgoing: self.tydom_last_outgoing.load(Ordering::Relaxed),
            tydom_mac,
            tydom_mode,
            alarm_mode: format!("{:?}", self.alarm_mode.lock().await).to_lowercase(),
            mqtt_last_publish: self.mqtt_last_publish.load(Ordering::Relaxed),
        }
    }
}
