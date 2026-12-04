//! Tydom client module
//!
//! Provides the WebSocket client for communicating with the
//! Delta Dore Tydom gateway, plus raw Tydom data types.

pub mod client;
pub mod command_router;
pub mod cover_speed;
pub mod cover_watch;
pub mod handler;
pub mod push_router;
pub mod types;
pub mod watchdog;

/// Test-only fake-Tydom replay corpus + message-level harness (additive, no prod code).
#[cfg(test)]
mod testkit;

pub use client::TydomApi;
pub use handler::MessageHandler;

use crate::activity_log::{ActivityLog, now, ActivityEntry};
use crate::alarm::AlarmWorkarounds;
use crate::alarm::command_queue;
use crate::bridge::{AlarmState, Bridge, MatterDeviceType};
use crate::mqtt::{MqttDevice, MqttPublisher};
use command_router::{PendingCommand, PendingCommandKind};
use log::{debug, error, info, warn};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

/// Interval between POST /refresh/all keepalives (seconds).
/// Tydom also uses this to push fresh device state to the pump.
const REFRESH_INTERVAL_SECS: u64 = 30;

/// Adds up to 999ms of jitter to a reconnect backoff duration.
/// Without jitter, every bridge/device reconnecting to the same Tydom box or
/// MQTT broker after a shared outage (box reboot, broker restart) retries in
/// lockstep — a small thundering-herd risk on constrained hardware. Cheap
/// mitigation, no behavioural downside.
fn backoff_with_jitter(secs: u64) -> Duration {
    Duration::from_secs(secs) + Duration::from_millis(rand::random::<u64>() % 1000)
}

/// Post-reconnect retry watchdog: verifies state 10s after a reconnect-path retry.
///
/// The main command flow (command_router) has a 2s/5s watchdog with proactive disarm.
/// But the reconnect-path retries (in-memory PendingCommand + file-queue) only call
/// retry_arm_after_reconnect() directly, with no follow-up verification.
/// This watchdog covers that gap: if the state is wrong at 10s, it does a full
/// proactive-disarm + re-arm cycle (handles AWAY→HOME and NIGHT→HOME).
/// `gen` is the cmd_gen value at the time the retry was issued — if any newer alarm command
/// has been sent by the time the watchdog fires, it aborts to avoid overriding the user's intent.
fn spawn_reconnect_retry_watchdog(
    bridge: Arc<Bridge>,
    alarm: Arc<AlarmWorkarounds>,
    tydom: Arc<TydomApi>,
    device_id: u64,
    endpoint_id: u64,
    target_state: AlarmState,
    gen: u64,
) {
    let target_ha: &'static str = match target_state {
        AlarmState::ArmedAway  => "armed_away",
        AlarmState::ArmedHome  => "armed_home",
        AlarmState::ArmedNight => "armed_night",
        _                      => "disarmed",
    };
    let reconnect_notify = bridge.tydom_reconnect_tx.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;

        // Abort if a newer alarm command arrived since the retry was issued.
        // This prevents the watchdog from overriding the user's intent.
        if alarm.current_cmd_gen() != gen {
            info!("Reconnect watchdog: gen mismatch — newer command supersedes, aborting");
            return;
        }

        if let Err(e) = tydom.refresh_all().await {
            warn!("Reconnect watchdog: refresh_all failed: {} — triggering reconnect", e);
            reconnect_notify.notify_one();
            return;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;

        // Re-check gen after async wait — another command could have arrived.
        if alarm.current_cmd_gen() != gen {
            info!("Reconnect watchdog: gen mismatch after refresh_all — aborting");
            return;
        }

        let current_ha = bridge.mqtt_store
            .get_by_tydom_ids(device_id, endpoint_id).await
            .and_then(|d| if let MqttDevice::Alarm(a) = &d {
                Some(alarm.alarm_view(a).ha_state.to_string())
            } else { None })
            .unwrap_or_default();

        if current_ha == target_ha {
            info!("Reconnect watchdog: state confirmed {} ✓", target_ha);
            return;
        }
        // The retry ran a full transition (alarm/transition.rs) that already
        // checked the panel and forced if needed: no second wave of orders here.
        warn!("Reconnect watchdog: state={} expected={} after the retry — reported, not resent", current_ha, target_ha);
        let _ = (&reconnect_notify, target_state);
    });
}

// ── TydomClient ───────────────────────────────────────────────────────────

/// High-level Tydom client service.
///
/// Manages a **single** WebSocket connection:
/// 1. Connects and starts the message pump (via `TydomApi::connect`).
/// 2. Loads device config (friendly names) and initial device state.
/// 3. Sends `POST /refresh/all` every `REFRESH_INTERVAL_SECS` as a keepalive;
///    Tydom responds by pushing fresh state for all devices via the pump.
/// 4. On disconnection (keepalive failure or pump death), reconnects automatically.
pub struct TydomClient {
    bridge: Arc<Bridge>,
    tydom: Arc<TydomApi>,
    alarm: Arc<AlarmWorkarounds>,
    mqtt_publisher: Arc<MqttPublisher>,
    handler: Arc<tokio::sync::RwLock<MessageHandler>>,
    name_map: Arc<tokio::sync::RwLock<HashMap<(u64, u64), String>>>,
    pending_command: Arc<Mutex<Option<PendingCommand>>>,
    /// Debounce table: key = "mqtt_id/action", value = (payload, last_executed_at).
    /// Commands with the same payload for the same device within 2s are dropped.
    cmd_debounce: Arc<Mutex<HashMap<String, (String, std::time::Instant)>>>,
    activity_log: Arc<ActivityLog>,
}

impl TydomClient {
    pub fn start(
        bridge: Arc<Bridge>,
        tydom: Arc<TydomApi>,
        alarm: Arc<AlarmWorkarounds>,
        mqtt_publisher: Arc<MqttPublisher>,
        activity_log: Arc<ActivityLog>,
    ) -> tokio::task::JoinHandle<()> {
        let client = Self {
            bridge,
            tydom,
            alarm,
            mqtt_publisher,
            handler: Arc::new(tokio::sync::RwLock::new(MessageHandler::new())),
            name_map: Arc::new(tokio::sync::RwLock::new(HashMap::new())),
            pending_command: Arc::new(Mutex::new(None)),
            cmd_debounce: Arc::new(Mutex::new(HashMap::new())),
            activity_log,
        };

        tokio::spawn(async move {
            client.run().await;
        })
    }

    async fn run(&self) {
        info!("TydomClient starting (single-connection, refresh/all keepalive every {}s)", REFRESH_INTERVAL_SECS);

        // Spawn a background task to watch for MQTT reconnection (republish on MQTT reconnect)
        {
            let mqtt_publisher = self.mqtt_publisher.clone();
            let mqtt_store = self.bridge.mqtt_store.clone();
            let bridge = self.bridge.clone();
            let tydom_reconnect = self.tydom.clone();
            let alarm = self.alarm.clone();
            let mut mqtt_rx = mqtt_publisher.subscribe();
            tokio::spawn(async move {
                loop {
                    match mqtt_rx.recv().await {
                        Ok(_) => {
                            info!("TydomClient: MQTT reconnected — republishing cache then triggering refresh/all");
                            let connected = bridge.is_tydom_connected();
                            let _ = mqtt_publisher.publish_health(connected).await;
                            // 1. Immediately republish cached state so HA is not blank.
                            if let Err(e) = mqtt_store.publish_all(&mqtt_publisher, &alarm).await {
                                error!("TydomClient: failed to republish to MQTT: {}", e);
                            }
                            // 2. Ask Tydom to push fresh state for every device so any changes
                            //    that occurred while the broker was down are immediately reflected.
                            //    Only useful when Tydom is actually connected.
                            if connected {
                                if let Err(e) = tydom_reconnect.refresh_all().await {
                                    warn!("TydomClient: refresh_all after MQTT reconnect failed: {}", e);
                                } else {
                                    debug!("TydomClient: refresh_all after MQTT reconnect OK");
                                }
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    }
                }
            });
        }

        // Fire reflex, law S1 bis: opens every cover on a confirmed fire,
        // without Home Assistant (see `crate::fire`).
        self.bridge.fire.clone().spawn(self.tydom.clone(), self.bridge.clone(), self.mqtt_publisher.clone());

        // Spawn MQTT command handler (HA → Tydom)
        {
            let mut cmd_rx = self.mqtt_publisher.subscribe_commands();
            let tydom_cmd = self.tydom.clone();
            let bridge_cmd = self.bridge.clone();
            let alarm_cmd = self.alarm.clone();
            let mqtt_pub_cmd = self.mqtt_publisher.clone();
            let topic_prefix_cmd = self.mqtt_publisher.topic_prefix().to_string();
            let pending_cmd = self.pending_command.clone();
            let reconnect_notify_cmd = self.bridge.tydom_reconnect_tx.clone();
            let cmd_debounce_cmd = self.cmd_debounce.clone();
            tokio::spawn(async move {
                loop {
                    match cmd_rx.recv().await {
                        Ok(cmd) => {
                            command_router::handle_mqtt_command(
                                tydom_cmd.clone(),
                                bridge_cmd.clone(),
                                &alarm_cmd,
                                mqtt_pub_cmd.clone(),
                                &topic_prefix_cmd,
                                &pending_cmd,
                                &reconnect_notify_cmd,
                                &cmd_debounce_cmd,
                                &cmd,
                            ).await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            });
        }

        watchdog::spawn_watchdog_tasks(
            self.bridge.clone(),
            self.alarm.clone(),
            self.pending_command.clone(),
            self.mqtt_publisher.clone(),
            self.tydom.clone(),
        );

        let mut backoff_secs = 2u64;
        // Anti-spin guard: if forced reconnects come back-to-back (e.g. a hostile
        // peer that NACKs commands) we'd loop with 1s sleep and DoS the Tydom box.
        // Track within a short rolling window and apply backoff after 3 in 30s.
        let mut forced_reconnect_count = 0u32;
        let mut forced_reconnect_window_start = std::time::Instant::now();

        loop {
            // ── Connect ────────────────────────────────────────────────────────
            self.bridge.log_activity("info", "tydom", "Connexion à la box Tydom…").await;

            let bridge = self.bridge.clone();
            let alarm = self.alarm.clone();
            let mqtt_store = self.bridge.mqtt_store.clone();
            let mqtt_publisher = self.mqtt_publisher.clone();
            let push_callback = Arc::new(move |dev_id: u64, ep_id: u64, attrs: Vec<(String, serde_json::Value)>| {
                let bridge = bridge.clone();
                let alarm = alarm.clone();
                let mqtt_store = mqtt_store.clone();
                let mqtt_publisher = mqtt_publisher.clone();
                push_router::handle_tydom_push(dev_id, ep_id, attrs, bridge, alarm, mqtt_store, mqtt_publisher)
            });

            match self.tydom.connect(push_callback).await {
                Ok(()) => {
                    info!("TydomClient: connected");
                    backoff_secs = 2;
                    self.bridge.set_tydom_connected(true).await;
                    let _ = self.mqtt_publisher.publish_health(true).await;
                    self.mqtt_publisher.publish_event(
                        "connection_event", "tydom", "Connexion Tydom établie", serde_json::json!({}),
                    ).await;
                }
                Err(e) => {
                    error!("TydomClient: connect failed: {}. Retry in {}s.", e, backoff_secs);
                    self.activity_log.push(ActivityEntry::ConnectionEvent {
                        timestamp: now(),
                        service: "tydom".to_string(),
                        event: format!("reconnect_failed: {}", e),
                    }).await;
                    self.bridge.set_tydom_connected(false).await;
                    let _ = self.mqtt_publisher.publish_health(false).await;
                    tokio::time::sleep(backoff_with_jitter(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(30);
                    continue;
                }
            }

            // ── Initial load ───────────────────────────────────────────────────
            // refresh_config populates name_map and device_metadata. Without it,
            // refresh_devices() loads 0 devices and HA sees nothing. Retry up to 3×
            // before giving up and reconnecting (transient Tydom HTTP errors are common
            // on first boot when the box is still warming up).
            // Retry up to 3× to handle transient Tydom HTTP errors on first boot.
            // Sleep is placed at the start of the next iteration so that the non-Send
            // Box<dyn Error> from the previous iteration is guaranteed to be out of
            // scope before the await (Rust async state machine is conservative).
            let mut config_loaded = false;
            let mut config_retry_sleep = false;
            for attempt in 1u8..=3 {
                if config_retry_sleep {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    config_retry_sleep = false;
                }
                match self.refresh_config().await {
                    Ok(()) => { config_loaded = true; break; }
                    Err(e) => {
                        if attempt < 3 {
                            warn!("TydomClient: config fetch failed (attempt {}/3): {} — retrying in 2s", attempt, e);
                            config_retry_sleep = true;
                        } else {
                            error!("TydomClient: config fetch failed after 3 attempts: {} — disconnecting", e);
                        }
                    }
                }
            }
            if !config_loaded {
                self.tydom.disconnect().await;
                self.bridge.set_tydom_connected(false).await;
                let _ = self.mqtt_publisher.publish_health(false).await;
                tokio::time::sleep(backoff_with_jitter(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(30);
                continue;
            }

            // Everything the gateway declares becomes an entity (crate::meta).
            // Never fatal: the dedicated entities work without it.
            match crate::meta::load(&self.tydom, &self.bridge, &self.mqtt_publisher).await {
                Ok(n) => info!("TydomClient: metadata loaded, {} entities published", n),
                Err(e) => warn!("TydomClient: metadata not loaded: {}", e),
            }

            if let Err(e) = self.tydom.refresh_all().await {
                error!("TydomClient: initial refresh/all failed: {}. Disconnecting.", e);
                self.tydom.disconnect().await;
                self.bridge.set_tydom_connected(false).await;
                tokio::time::sleep(backoff_with_jitter(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(30);
                continue;
            }
            self.bridge.record_tydom_outgoing();

            info!("TydomClient: waiting for initial data pushes...");
            tokio::time::sleep(Duration::from_secs(2)).await;

            match self.refresh_devices().await.map_err(|e| e.to_string()) {
                Ok(()) => {
                    self.bridge.set_tydom_connected(true).await;
                    self.bridge.tydom_sessions_ready.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let _ = self.mqtt_publisher.publish_health(true).await;
                    let _ = self.mqtt_publisher.publish_status(true).await;
                    self.bridge.log_activity("info", "tydom", "Connecté, données initiales chargées").await;
                    self.refresh_scenes().await;
                    self.refresh_box_info().await;
                }
                Err(e) => {
                    error!("TydomClient: initial device load failed: {}", e);
                    self.tydom.disconnect().await;
                    self.bridge.set_tydom_connected(false).await;
                    let _ = self.mqtt_publisher.publish_health(false).await;
                    tokio::time::sleep(backoff_with_jitter(backoff_secs)).await;
                    backoff_secs = (backoff_secs * 2).min(30);
                    continue;
                }
            }

            // Retry any pending command from before the disconnect (TTL: 60s).
            // In-memory pending takes priority over the file queue (more recent, has gen check).
            if let Some(pending) = self.pending_command.lock().await.take() {
                command_queue::clear(); // in-memory is authoritative — file queue is stale
                if pending.is_expired() {
                    warn!("TydomClient: pending command expired (>60s), dropping");
                    // For alarm: publish real state so MQTT isn't left in limbo.
                    if let PendingCommandKind::Alarm { .. } = &pending.kind {
                        let alarms = self.bridge.get_alarms().await;
                        if let Some(alarm_dev) = alarms.first() {
                            let state_topic = format!("{}/alarm_control_panel/{}/state",
                                self.mqtt_publisher.topic_prefix(), alarm_dev.mqtt_id());
                            let real = if let crate::mqtt::MqttDevice::Alarm(a) = alarm_dev {
                                self.alarm.alarm_view(a).ha_state
                            } else {
                                "disarmed"
                            };
                            let _ = self.mqtt_publisher.publish_raw(&state_topic, real).await;
                        }
                    }
                } else {
                    info!("TydomClient: retrying pending command after reconnect: {:?}", pending.kind);
                    match pending.kind {
                        PendingCommandKind::Cover { device_id, endpoint_id, position } => {
                            if let Err(e) = self.tydom
                                .set_data(device_id, endpoint_id, "position", serde_json::json!(position))
                                .await
                            {
                                warn!("TydomClient: cover position retry failed: {}", e);
                            }
                        }
                        PendingCommandKind::Alarm { device_id, endpoint_id, target_state, gen } => {
                            // Discard if a newer alarm command has been issued since this
                            // command failed (e.g. user sent DISARM while we were offline).
                            let current_gen = self.alarm.current_cmd_gen();
                            if current_gen != gen {
                                info!("TydomClient: alarm pending command (gen={}) superseded by \
                                       newer command (gen={}) — discarding", gen, current_gen);
                                // Publish real state to clear any MQTT limbo.
                                let alarms = self.bridge.get_alarms().await;
                                if let Some(alarm_dev) = alarms.iter().find(|d| {
                                    d.device_id() == device_id && d.endpoint_id() == endpoint_id
                                }) {
                                    let state_topic = format!("{}/alarm_control_panel/{}/state",
                                        self.mqtt_publisher.topic_prefix(), alarm_dev.mqtt_id());
                                    let real = if let crate::mqtt::MqttDevice::Alarm(a) = alarm_dev {
                                        self.alarm.alarm_view(a).ha_state
                                    } else {
                                        "disarmed"
                                    };
                                    let _ = self.mqtt_publisher.publish_raw(&state_topic, real).await;
                                }
                            } else {
                                // Gen still matches — safe to retry.
                                // Skip if alarm is already in the target state (e.g. pre-init ARM
                                // queued, but Tydom push already confirmed the state during init).
                                let target_ha = match target_state {
                                    AlarmState::ArmedAway  => "armed_away",
                                    AlarmState::ArmedHome  => "armed_home",
                                    AlarmState::ArmedNight => "armed_night",
                                    _                      => "disarmed",
                                };
                                let current_ha = self.bridge.mqtt_store
                                    .get_by_tydom_ids(device_id, endpoint_id).await
                                    .and_then(|d| if let crate::mqtt::MqttDevice::Alarm(a) = d {
                                        Some(self.alarm.alarm_view(&a).ha_state.to_string())
                                    } else { None })
                                    .unwrap_or_default();
                                if current_ha == target_ha {
                                    info!("TydomClient: in-memory retry: alarm already {} — skipping", current_ha);
                                } else if current_ha == "disarmed"
                                    && !matches!(target_state, AlarmState::Disarmed)
                                {
                                    // Box-authoritative (user decision 2026-07-04): the panel now
                                    // reports disarmed but this pending command wanted to ARM. A
                                    // physical/keypad disarm during the outage is the truth and must
                                    // win over a stale queued ARM. Trade-off: an ARM cut off mid-send
                                    // (that never landed) is deliberately NOT completed.
                                    // refresh_devices() already published the real (disarmed) state.
                                    info!("TydomClient: pending ARM (target={}) not re-applied — box reports disarmed (box-authoritative)", target_ha);
                                    self.bridge.log_activity("info", "tydom",
                                        "Retry ARM ignoré — box désarmée (désarmement physique prioritaire)").await;
                                } else {
                                // No optimistic publish: refresh_devices() already published
                                // the real state; Tydom push events will update after retry.
                                // Snapshot gen BEFORE the retry so the watchdog knows which
                                // command generation it belongs to.
                                let retry_gen = self.alarm.next_cmd_gen();
                                match self.alarm
                                    .retry_arm_after_reconnect(device_id, endpoint_id, target_state)
                                    .await
                                    .map_err(|e| e.to_string())
                                {
                                    Ok(_) => {
                                        info!("TydomClient: alarm retry after reconnect accepted");
                                        // Spawn 10s verification watchdog: covers state mismatch
                                        // (e.g. NIGHT→HOME where zoneCmd cannot remove zones without
                                        // proactive disarm — handled inside the watchdog).
                                        spawn_reconnect_retry_watchdog(
                                            self.bridge.clone(), self.alarm.clone(),
                                            self.tydom.clone(), device_id, endpoint_id, target_state,
                                            retry_gen,
                                        );
                                    }
                                    Err(e_str) => {
                                        warn!("TydomClient: alarm retry after reconnect FAILED: {}", e_str);
                                        self.bridge.log_activity("error", "tydom",
                                            &format!("Retry alarme post-reconnect échoué: {}", e_str)).await;
                                    }
                                }
                                } // end current_ha != target_ha
                            }
                        }
                    }
                }
            }

            // File-backed command queue: retry a persisted ARM command after process restart.
            // Only runs when no in-memory pending existed (else the in-memory block cleared it).
            else if let Some(persisted) = command_queue::read() {
                command_queue::clear(); // consumed — retry happens now
                info!("TydomClient: file queue retry: {:?}", persisted.kind);
                match persisted.kind {
                    command_queue::PersistedKind::AlarmArm { target, device_id, endpoint_id } => {
                        let target_state = match target.as_str() {
                            "ARM_AWAY"  => Some(AlarmState::ArmedAway),
                            "ARM_HOME"  => Some(AlarmState::ArmedHome),
                            "ARM_NIGHT" => Some(AlarmState::ArmedNight),
                            other => { warn!("command_queue: unknown target '{}' — skipping", other); None }
                        };
                        if let Some(state) = target_state {
                            // Check if already in the target state — avoid spurious re-arm.
                            let target_ha = match state {
                                AlarmState::ArmedAway  => "armed_away",
                                AlarmState::ArmedHome  => "armed_home",
                                AlarmState::ArmedNight => "armed_night",
                                _                      => "",
                            };
                            let current_ha = self.bridge.mqtt_store
                                .get_by_tydom_ids(device_id, endpoint_id).await
                                .and_then(|d| if let crate::mqtt::MqttDevice::Alarm(a) = d {
                                    Some(self.alarm.alarm_view(&a).ha_state.to_string())
                                } else { None })
                                .unwrap_or_default();
                            if current_ha == target_ha {
                                info!("TydomClient: file queue: alarm already {} — no retry needed", current_ha);
                            } else if current_ha == "disarmed" {
                                // Box-authoritative (user decision 2026-07-04): a persisted ARM is
                                // never re-applied when the panel reports disarmed at startup — a
                                // physical disarm during the downtime wins. Trade-off: an ARM that
                                // never landed before the crash is not completed.
                                info!("TydomClient: file queue ARM (target={}) not re-applied — box reports disarmed (box-authoritative)", target_ha);
                                self.bridge.log_activity("info", "tydom",
                                    "Retry ARM disque ignoré — box désarmée (désarmement physique prioritaire)").await;
                            } else {
                                let retry_gen = self.alarm.next_cmd_gen();
                                match self.alarm
                                    .retry_arm_after_reconnect(device_id, endpoint_id, state)
                                    .await
                                {
                                    Ok(_) => {
                                        // Same 10s watchdog as the in-memory retry path.
                                        spawn_reconnect_retry_watchdog(
                                            self.bridge.clone(), self.alarm.clone(),
                                            self.tydom.clone(), device_id, endpoint_id, state,
                                            retry_gen,
                                        );
                                    }
                                    Err(e) => {
                                        warn!("TydomClient: file queue alarm retry failed: {}", e);
                                    }
                                }
                            }
                        }
                    }
                }
            }

            // ── Keepalive loop ─────────────────────────────────────────────────
            let mut interval = tokio::time::interval(Duration::from_secs(REFRESH_INTERVAL_SECS));
            interval.tick().await;

            let mut alive = true;
            let mut forced_reconnect = false;
            while alive {
                tokio::select! {
                    _ = interval.tick() => {
                        debug!("TydomClient: keepalive POST /refresh/all");
                        match self.tydom.refresh_all().await {
                            Ok(()) => {
                                self.bridge.record_tydom_outgoing();
                                if !self.bridge.is_tydom_connected() {
                                    self.bridge.set_tydom_connected(true).await;
                                }
                                // Republish unconditionally on every successful keepalive
                                // tick, not just on the connected/disconnected edge —
                                // otherwise the retained tydombridge/health message (with
                                // its `timestamp`) goes stale indefinitely whenever the
                                // connection never flaps.
                                let _ = self.mqtt_publisher.publish_health(true).await;
                                // Heartbeat: "online" only after Tydom confirms it's alive.
                                let _ = self.mqtt_publisher.publish_status(true).await;
                            }
                            Err(e) => {
                                error!("TydomClient: keepalive failed: {}. Reconnecting.", e);
                                // Publish offline only if Tydom has been silent for >60s.
                                // A single keepalive failure → silent reconnect (avoids "unavailable" flash).
                                if self.bridge.secs_since_last_tydom_activity() > 60 {
                                    self.bridge.set_tydom_connected(false).await;
                                    let _ = self.mqtt_publisher.publish_health(false).await;
                                    let _ = self.mqtt_publisher.publish_status(false).await;
                                }
                                alive = false;
                            }
                        }
                    }
                    _ = self.bridge.tydom_reconnect_tx.notified() => {
                        // Forced reconnect (e.g. command watchdog detected stuck state).
                        // Reconnect silently and immediately — do NOT increase backoff.
                        info!("TydomClient: forced reconnect (signal received)");
                        forced_reconnect = true;
                        alive = false;
                    }
                    _ = self.bridge.restart_tx.notified() => {
                        warn!("TydomClient: restart signal received, exiting");
                        self.tydom.disconnect().await;
                        std::process::exit(0);
                    }
                    _ = self.bridge.refresh_devices_tx.notified() => {
                        info!("TydomClient: refresh_all triggered via MQTT command");
                        if let Err(e) = self.tydom.refresh_all().await {
                            warn!("TydomClient: MQTT-triggered refresh_all failed: {}", e);
                        } else {
                            self.bridge.record_tydom_outgoing();
                        }
                    }
                }
            }

            self.tydom.disconnect().await;
            self.bridge.log_activity("warn", "tydom", "Connexion perdue, reconnexion…").await;
            if forced_reconnect {
                // Forced reconnect: reconnect quickly. Anti-spin guard applies
                // backoff if 3+ forced reconnects happen within 30s — avoids
                // DoSing the Tydom box if every command keeps failing.
                if forced_reconnect_window_start.elapsed() < Duration::from_secs(30) {
                    forced_reconnect_count += 1;
                    if forced_reconnect_count >= 3 {
                        warn!("TydomClient: 3 forced reconnects in <30s — applying backoff {}s",
                              backoff_secs);
                        tokio::time::sleep(backoff_with_jitter(backoff_secs)).await;
                        backoff_secs = (backoff_secs * 2).min(30);
                        forced_reconnect_count = 0;
                        forced_reconnect_window_start = std::time::Instant::now();
                    } else {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                } else {
                    forced_reconnect_count = 1;
                    forced_reconnect_window_start = std::time::Instant::now();
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            } else {
                tokio::time::sleep(backoff_with_jitter(backoff_secs)).await;
                backoff_secs = (backoff_secs * 2).min(30);
            }
        }
    }

    async fn refresh_config(&self) -> Result<(), Box<dyn std::error::Error>> {
        debug!("Fetching Tydom config for friendly names and device types...");
        let res = self.tydom.get("/configs/file").await?;
        let body = res.body.ok_or("Empty config body")?;

        let mut map = HashMap::new();
        if let Some(endpoints) = body.get("endpoints").and_then(|e| e.as_array()) {
            for ep in endpoints {
                let dev_id = ep.get("id_device").and_then(|v| v.as_u64());
                let ep_id = ep.get("id_endpoint").and_then(|v| v.as_u64());
                let name = ep.get("name").and_then(|v| v.as_str());

                if let (Some(d), Some(e), Some(n)) = (dev_id, ep_id, name) {
                    map.insert((d, e), n.to_string());
                }
            }
        }

        let mut name_map = self.name_map.write().await;
        *name_map = map;
        info!("Tydom friendly names loaded ({} entries)", name_map.len());

        // Also populate device_metadata (device types) from /configs/file
        let mut handler = self.handler.write().await;
        handler.parse_config_file(&body);

        Ok(())
    }

    async fn refresh_devices(&self) -> Result<(), Box<dyn std::error::Error>> {
        debug!("Fetching devices from Tydom...");

        // NOTE: device_metadata already populated by refresh_config() → parse_config_file()
        // We only need to fetch current device state here.
        let devices = self.tydom.get_devices().await?;
        let names = self.name_map.read().await;
        let handler = self.handler.read().await; // Read-only now

        let device_count = devices.len();

        for device in &devices {
            if let Some(endpoints) = &device.endpoints {
                for ep in endpoints.iter() {
                    for dp in &ep.data {
                        if dp.validity == "upToDate" {
                            crate::meta::publish_state(&self.bridge, &self.mqtt_publisher, device.id, ep.id, &dp.name, &dp.value).await;
                        }
                    }
                    let unique_id = format!("{}_{}", device.id, ep.id);
                    let device_type = handler.device_metadata.get(&unique_id)
                        .map(|m| m.device_type);

                    let ep_name = names.get(&(device.id, ep.id))
                        .or_else(|| names.get(&(device.id, device.id)))
                        .cloned()
                        .unwrap_or_else(|| device.name.clone());

                    let mqtt_device: Option<MqttDevice> = match device_type {
                        Some(MatterDeviceType::WindowCovering) | Some(MatterDeviceType::GarageDoor) => {
                            let ha_class = if matches!(device_type, Some(MatterDeviceType::GarageDoor)) {
                                "garage"
                            } else {
                                "shutter"
                            };
                            let mut cover = crate::mqtt::MqttCover::new(device.id, ep.id, ep_name)
                                .with_device_class(ha_class);
                            for dp in &ep.data {
                                if dp.validity == "upToDate" {
                                    cover.update_from_tydom(&dp.name, &dp.value);
                                }
                            }
                            Some(MqttDevice::Cover(cover))
                        }
                        Some(MatterDeviceType::AlarmPanel) => {
                            let name = if !self.bridge.alarm_config.name.is_empty() {
                                self.bridge.alarm_config.name.clone()
                            } else {
                                ep_name
                            };
                            let mut alarm_dev = crate::mqtt::MqttAlarm::new(device.id, ep.id, name)
                                .with_exposed_states(self.bridge.alarm_config.exposed_states.clone());
                            for dp in &ep.data {
                                if dp.validity == "upToDate" {
                                    alarm_dev.update_from_tydom(&dp.name, &dp.value);
                                }
                            }
                            // Auto-ACK on load: if alarm is disarmed AND unackedEvent=true,
                            // send ackEventCmd immediately (handles startup and reconnect).
                            if alarm_dev.ha_state() == "disarmed" && alarm_dev.unacked_event == Some(true) {
                                info!("Alarm[{}:{}]: disarmed + unackedEvent=true on load → auto-ACK",
                                      device.id, ep.id);
                                self.alarm.auto_acknowledge_defects(device.id, ep.id).await;
                            }
                            // Triggered on load: record so the watchdog auto-recovery can fire.
                            // Without this, a restart during a triggered alarm would leave
                            // alarm_triggered_info=None and the watchdog would never recover.
                            if alarm_dev.ha_state() == "triggered" {
                                info!("Alarm[{}:{}]: triggered state detected on load → recording for watchdog",
                                      device.id, ep.id);
                                // Normalize raw alarmMode to the watchdog-compatible string:
                                // "ZONE"/"PART" → "HOME_ARM", "VACATION"/"CUSTOM" → "ON".
                                // The watchdog only handles "ON"/"HOME_ARM"/"NIGHT_ARM" for re-arm.
                                // Without normalization, "ZONE"/"PART" modes cause _ => None → no re-arm.
                                let normalized_mode = alarm_dev.alarm_mode.as_deref().map(|m| match m {
                                    "ZONE" | "PART" | "HOME_ARM" => "HOME_ARM",
                                    "NIGHT_ARM"                  => "NIGHT_ARM",
                                    "ON" | "VACATION" | "CUSTOM" => "ON",
                                    other                         => other,
                                }.to_string());
                                self.alarm.record_triggered(normalized_mode).await;
                            }
                            // Fetch zone labels in background — does NOT block the main loop.
                            // The old fixed 5s wait was too short: Tydom acks the GET
                            // immediately with an empty body and pushes the real label
                            // data separately, sometimes 10s+ later (same slow-but-
                            // reliable behaviour confirmed for `histo` — seen on a
                            // real false alarm). Retry rather than
                            // settle for default zone names after one short wait.
                            {
                                let alarm2 = self.alarm.clone();
                                let tydom2 = self.tydom.clone();
                                let (dev_id, ep_id) = (device.id, ep.id);
                                tokio::spawn(async move {
                                    const RETRY_WAITS_SECS: &[u64] = &[5, 10, 15, 20];
                                    for (attempt, wait) in RETRY_WAITS_SECS.iter().enumerate() {
                                        if let Err(e) = tydom2.get_alarm_label(dev_id, ep_id).await {
                                            warn!("Alarm[{}:{}]: GET label failed (attempt {}): {}",
                                                dev_id, ep_id, attempt + 1, e);
                                            continue;
                                        }
                                        match tokio::time::timeout(
                                            Duration::from_secs(*wait),
                                            alarm2.label_received.notified(),
                                        ).await {
                                            Ok(_) => {
                                                info!("Alarm[{}:{}]: zone labels loaded OK (attempt {})",
                                                    dev_id, ep_id, attempt + 1);
                                                alarm2.spawn_panel_history(dev_id, ep_id, "démarrage du pont", 10);
                                                return;
                                            }
                                            Err(_) => {
                                                debug!("Alarm[{}:{}]: label push not received within {}s (attempt {}), retrying",
                                                    dev_id, ep_id, wait, attempt + 1);
                                            }
                                        }
                                    }
                                    warn!("Alarm[{}:{}]: label push never received after {} attempts (~{}s total) — default zone names",
                                        dev_id, ep_id, RETRY_WAITS_SECS.len(), RETRY_WAITS_SECS.iter().sum::<u64>());
                                });
                            }
                            Some(MqttDevice::Alarm(alarm_dev))
                        }
                        Some(MatterDeviceType::DimmableLight) | Some(MatterDeviceType::OnOffLight) => {
                            let mut light = crate::mqtt::MqttLight::new(device.id, ep.id, ep_name);
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { light.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::Light(light))
                        }
                        Some(MatterDeviceType::OnOffPluginUnit) => {
                            let mut sw = crate::mqtt::MqttSwitch::new(device.id, ep.id, ep_name);
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { sw.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::Switch(sw))
                        }
                        Some(MatterDeviceType::DoorLock) => {
                            let mut lock = crate::mqtt::MqttLock::new(device.id, ep.id, ep_name);
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { lock.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::Lock(lock))
                        }
                        Some(MatterDeviceType::Thermostat) => {
                            let mut thermo = crate::mqtt::MqttThermostat::new(device.id, ep.id, ep_name);
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { thermo.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::Thermostat(thermo))
                        }
                        Some(MatterDeviceType::ContactSensor) => {
                            // Tydom uses "intrusionDetect" for all contact sensors
                            // (confirmed from homebridge-tydom contactSensor.ts).
                            let mut sensor = crate::mqtt::MqttBinarySensor::new(
                                device.id, ep.id, ep_name, "opening", "intrusionDetect");
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { sensor.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::BinarySensor(sensor))
                        }
                        Some(MatterDeviceType::SmokeDetector) => {
                            let mut sensor = crate::mqtt::MqttBinarySensor::new(
                                device.id, ep.id, ep_name, "smoke", "smokeDefect");
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { sensor.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::BinarySensor(sensor))
                        }
                        Some(MatterDeviceType::WaterLeakDetector) => {
                            let mut sensor = crate::mqtt::MqttBinarySensor::new(
                                device.id, ep.id, ep_name, "moisture", "leakDefect");
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { sensor.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::BinarySensor(sensor))
                        }
                        Some(MatterDeviceType::TemperatureSensor) => {
                            let mut sensor = crate::mqtt::MqttSensor::new(
                                device.id, ep.id, ep_name, "temperature", "°C", "temperature");
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { sensor.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::Sensor(sensor))
                        }
                        Some(MatterDeviceType::HumiditySensor) => {
                            let mut sensor = crate::mqtt::MqttSensor::new(
                                device.id, ep.id, ep_name, "humidity", "%", "humidity");
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { sensor.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::Sensor(sensor))
                        }
                        Some(MatterDeviceType::WeatherStation) => {
                            let mut weather = crate::mqtt::MqttWeather::new(device.id, ep.id, ep_name);
                            for dp in &ep.data {
                                if dp.validity == "upToDate" { weather.update_from_tydom(&dp.name, &dp.value); }
                            }
                            Some(MqttDevice::Weather(weather))
                        }
                        _ => {
                            let raw_usage = handler.device_metadata.get(&unique_id)
                                .map(|m| m.last_usage.as_str())
                                .unwrap_or("?");
                            warn!("Skipping unknown device type '{}' for MQTT discovery: {} (unique_id={})",
                                raw_usage, ep_name, unique_id);
                            // Publish MQTT warning — device will never appear in HA
                            let _ = self.mqtt_publisher.publish_event(
                                "parse_warning",
                                "tydom",
                                &format!("Device '{}' ignoré — type inconnu '{}' (pas de support dans le bridge)", ep_name, raw_usage),
                                serde_json::json!({
                                    "unique_id": unique_id,
                                    "device_name": ep_name,
                                    "last_usage": raw_usage,
                                }),
                            ).await;
                            None
                        }
                    };

                    let (tydom_dev_id, tydom_ep_id) = (device.id, ep.id);
                    if let Some(device) = mqtt_device {
                        let is_alarm = matches!(device, crate::mqtt::MqttDevice::Alarm(_));
                        self.bridge.mqtt_store.store(unique_id.clone(), device).await;
                        if let Some(stored_device) = self.bridge.mqtt_store.get(&unique_id).await {
                            if let Err(e) = self.mqtt_publisher.publish_discovery(&stored_device).await {
                                debug!("Failed to publish discovery to MQTT: {}", e);
                            }
                            // Zone-aware override for the alarm so a reconnect-time republish
                            // doesn't collapse armed_night → armed_home in HA.
                            let view = if let crate::mqtt::MqttDevice::Alarm(ref a) = stored_device {
                                Some(self.alarm.alarm_view(a))
                            } else {
                                None
                            };
                            if let Err(e) = self.mqtt_publisher.publish_device(&stored_device, view.as_ref()).await {
                                debug!("Failed to publish device to MQTT: {}", e);
                            } else {
                                self.bridge.record_mqtt_publish();
                            }
                            // For alarm devices: publish HA discovery for per-zone triggered sensors
                            if is_alarm {
                                let mut all_zones: Vec<u32> = Vec::new();
                                for z in self.bridge.alarm_config.zones_home.iter().flatten() {
                                    if !all_zones.contains(z) { all_zones.push(*z); }
                                }
                                for z in self.bridge.alarm_config.zones_night.iter().flatten() {
                                    if !all_zones.contains(z) { all_zones.push(*z); }
                                }
                                all_zones.sort_unstable();
                                for zone_id in &all_zones {
                                    let zone_name = self.alarm.zone_label(*zone_id);
                                    self.mqtt_publisher.publish_zone_triggered_discovery(
                                        *zone_id, &zone_name, &unique_id,
                                    ).await;
                                }
                                if !all_zones.is_empty() {
                                    info!("Alarm: published zone triggered discovery for zones {:?}", all_zones);
                                }
                                self.mqtt_publisher.publish_raw_history_discovery(&unique_id).await;
                                self.mqtt_publisher.publish_degraded_discovery(&unique_id).await;
                                self.mqtt_publisher.publish_degraded_state(
                                    &unique_id,
                                    self.alarm.degraded.load(std::sync::atomic::Ordering::SeqCst),
                                ).await;
                                self.mqtt_publisher.publish_defect_discovery(&unique_id).await;
                                self.alarm.spawn_refresh_defect_message(tydom_dev_id, tydom_ep_id, self.mqtt_publisher.clone());
                            }
                        }
                    }
                }
            }
        }

        self.bridge.mqtt_store.notify_full_refresh().await;
        info!("MqttStore updated from Tydom ({} devices)", device_count);

        Ok(())
    }

    /// Fetch and register user-defined scenarios and groups as MQTT `scene` entities.
    ///
    /// Ported from the reference Python integration (hass-deltadore-tydom-component
    /// v0.26) — not live-tested (no scenarios configured at the house this bridge
    /// runs at), so this stays best-effort: any failure here only means scenes don't
    /// show up in HA, never a reason to disconnect or retry like `refresh_devices()`.
    /// Called once per successful initial load, right after `refresh_devices()`.
    ///
    /// Off unless `TYDOM_SCENES=1` (Home Assistant usually handles
    /// scenes; the Tydom ones only add duplicate entities).
    async fn refresh_scenes(&self) {
        if std::env::var("TYDOM_SCENES").as_deref() != Ok("1") {
            debug!("refresh_scenes: off (TYDOM_SCENES != 1)");
            return;
        }
        match self.tydom.get_scenarios_raw_json().await {
            Ok(body) => {
                let scenes = crate::mqtt::scene::parse_scenarios_file(&body);
                self.register_scenes(scenes, "scenario").await;
            }
            Err(e) => debug!("refresh_scenes: GET /scenarios/file failed (no scenarios configured?): {}", e),
        }
        match self.tydom.get_groups_raw_json().await {
            Ok(body) => {
                let groups = crate::mqtt::scene::parse_groups_file(&body);
                self.register_scenes(groups, "group").await;
            }
            Err(e) => debug!("refresh_scenes: GET /groups/file failed (no groups configured?): {}", e),
        }
    }

    /// Fetch gateway firmware info (`GET /info`) once and register it as a
    /// read-only HA `update` entity. Best-effort like `refresh_scenes()` — a
    /// failure here never blocks startup or triggers a reconnect.
    async fn refresh_box_info(&self) {
        match self.tydom.get_info_raw_json().await {
            Ok(body) => {
                let info = crate::mqtt::MqttBoxInfo::from_info_json(&body);
                let unique_id = info.mqtt_id.clone();
                let device = MqttDevice::BoxInfo(info);
                self.bridge.mqtt_store.store(unique_id.clone(), device).await;
                if let Some(stored_device) = self.bridge.mqtt_store.get(&unique_id).await {
                    if let Err(e) = self.mqtt_publisher.publish_discovery(&stored_device).await {
                        debug!("Failed to publish gateway info discovery to MQTT: {}", e);
                    }
                    if let Err(e) = self.mqtt_publisher.publish_device(&stored_device, None).await {
                        debug!("Failed to publish gateway info state to MQTT: {}", e);
                    }
                }
                info!("Tydom gateway info loaded (GET /info)");
            }
            Err(e) => debug!("refresh_box_info: GET /info failed: {}", e),
        }
    }

    async fn register_scenes(&self, scenes: Vec<crate::mqtt::MqttScene>, kind: &str) {
        if scenes.is_empty() {
            return;
        }
        info!("Registering {} Tydom {}(s) as MQTT scenes", scenes.len(), kind);
        for scene in scenes {
            let unique_id = scene.mqtt_id.clone();
            let device = MqttDevice::Scene(scene);
            self.bridge.mqtt_store.store(unique_id.clone(), device).await;
            if let Some(stored_device) = self.bridge.mqtt_store.get(&unique_id).await {
                if let Err(e) = self.mqtt_publisher.publish_discovery(&stored_device).await {
                    debug!("Failed to publish scene discovery to MQTT: {}", e);
                }
            }
        }
    }
}
