//! Alarm workarounds for Tydom alarm panel
//!
//! Inspired by homebridge-tydom securitySystem.ts:
//! - Zone management: Arm/disarm specific zones (Stay, Night)
//! - PIN code handling: Required for all alarm commands
//! - FSM-driven state: ha_state owned by AlarmFsmState, not derived from raw attrs

pub mod audit_log;
pub mod command_queue;
pub(crate) mod executor;
pub mod transition;
pub mod state_machine;

pub use audit_log::AlarmAuditLog;
pub use state_machine::{AlarmFsmState, AlarmInput, AlarmEffect, ArmTarget, ZoneMode, transition};

use crate::bridge::{Bridge, AlarmConfig, AlarmBridgeMode, AlarmState, MqttStore};
use crate::tydom::TydomApi;
use crate::mqtt::MqttPublisher;
use log::{debug, info, warn};
use std::sync::Arc;
use tokio::sync::Mutex;

/// Alarm workarounds handler
///
/// Wraps Tydom alarm commands with zone config, PIN handling, and auto-ACK workarounds.
type TriggeredInfo = Arc<Mutex<Option<(u64, Option<String>)>>>;

/// The FSM state is the authoritative source for HA alarm state (set via ha_state_override).
#[derive(Clone)]
pub struct AlarmWorkarounds {
    bridge: Arc<Bridge>,
    tydom: Arc<TydomApi>,
    config: AlarmConfig,
    /// FSM state — used for auditing and quirk logic (auto-ACK, QQOQCCP).
    /// Does NOT control the published HA state (that comes from Tydom raw attrs).
    pub fsm_state: Arc<Mutex<AlarmFsmState>>,
    /// Unix timestamp (secs) of the last auto-ACK sent — debounce to prevent storms.
    last_ack_at: Arc<std::sync::atomic::AtomicU64>,
    /// Sliding-window ACK storm detection.
    ack_window_start: Arc<std::sync::atomic::AtomicU64>,
    ack_window_count: Arc<std::sync::atomic::AtomicU64>,
    /// Alarm triggered: (unix_ts_when_triggered, alarmMode_before_trigger).
    /// None when alarm is not in triggered state.
    triggered_info: TriggeredInfo,
    /// Auto-recovery consecutive disarm attempts. Reset on successful ClearTriggered.
    pub recovery_attempts: Arc<std::sync::atomic::AtomicU64>,
    /// In-flight guard for the watchdog auto-recovery sequence.
    /// Set true while a recovery task (disarm → ACK → re-arm) is running so the
    /// 10s watchdog tick cannot spawn an overlapping sequence. Reset to false on
    /// every exit path of the recovery task (via a drop-guard).
    pub recovery_in_progress: Arc<std::sync::atomic::AtomicBool>,
    /// Monotonic generation counter for alarm command watchdog cancellation.
    /// Incremented on every alarm command so stale watchdog tasks self-cancel.
    cmd_gen: Arc<std::sync::atomic::AtomicU64>,
    /// Generation counter for zone-state publish debounce.
    /// Incremented on each zone-state batch (deferred publish) and on any authoritative
    /// attr change (immediate publish cancels pending deferred). The deferred task checks
    /// that its captured gen still matches before publishing, and silently drops if not.
    pub zone_settle_gen: Arc<std::sync::atomic::AtomicU64>,
    /// Triggered when Tydom confirms the alarm is fully disarmed (cdata:arret or alarmMode=OFF).
    /// Used by proactive-disarm logic in command_router to wait for real confirmation
    /// before sending the follow-up zoneCmd, instead of a fixed sleep.
    pub disarm_confirmed: Arc<tokio::sync::Notify>,
    /// True from a forced arm (`FORCED_ON`) until the next disarm: the house is
    /// armed with an opening left open or a detector out of order.
    pub degraded: Arc<std::sync::atomic::AtomicBool>,
    /// Last arm order sent by the bridge and when — lets a later
    /// `refusMiseEnMarche` push be matched to the order it refuses. Taken (not
    /// read) on use, so one order is forced at most once.
    last_arm_order: Arc<std::sync::Mutex<Option<(AlarmState, std::time::Instant)>>>,
    /// Set once the panel is seen leaving "disarmed" (armed, zone armed, exit
    /// delay) after the last arm order; reset by `record_order`. Lets the
    /// confirmation watchdog tell a silent refusal (the panel never moved) from
    /// a keypad disarm racing the order (it moved, then came back).
    panel_left_disarmed: Arc<std::sync::atomic::AtomicBool>,
    /// The gateway's answer to each alarm command (`cdata:zoneCmd` /
    /// `cdata:alarmCmd`, `values.result`: ACK, DENIED, DENIED_INSTALL_CODE,
    /// NO_ACK). Subscribed to before an order is sent, so the answer cannot be missed.
    cmd_results: tokio::sync::broadcast::Sender<String>,
    /// True while `arm_with_answer` owns an arm order: a `refusMiseEnMarche`
    /// push must not force that order a second time.
    pub arm_in_progress: Arc<std::sync::atomic::AtomicBool>,
    /// Until when the X3D radio is busy with an alarm exchange (transition.rs).
    radio_busy_until: Arc<std::sync::Mutex<std::time::Instant>>,
    /// Last defect message published, to publish only on change.
    last_defect_message: Arc<std::sync::Mutex<Option<String>>>,
    /// Last ha_state that was written to the audit log as an alarm_state_snapshot.
    /// Avoids flooding the audit log with identical snapshots from periodic Tydom refreshes.
    last_audit_ha_state: Arc<std::sync::Mutex<Option<String>>>,
    /// Zones that triggered the last alarm (1-based zone IDs).
    /// Set when cdata:eventAlarm[intrusion/preAlarm] is received with zones.
    /// Cleared on cdata:arret (disarmed). Used for per-zone binary_sensor publishing.
    pub triggered_zones: Arc<std::sync::Mutex<Vec<u32>>>,
    /// Zone labels fetched from Tydom `label` cdata at startup.
    /// Maps 1-based zone ID → display name (nameCustom preferred, nameStd fallback).
    pub zone_labels: Arc<std::sync::RwLock<Vec<(u32, String)>>>,
    /// Notified when a `cdata:label` push is received and zone_labels is updated.
    /// Used by refresh_devices() to wait for the push after sending GET /cdata?name=label.
    pub label_received: Arc<tokio::sync::Notify>,
    /// `cdata:histo` entries pushed by Tydom after the empty 200 to a histo GET
    /// (same pattern as `cdata:label`), and the signal that one arrived.
    histo_entries: Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
    histo_received: Arc<tokio::sync::Notify>,
    /// One histo query at a time: both use `histo_entries`.
    histo_lock: Arc<tokio::sync::Mutex<()>>,
    /// Panel history entries already written to `alarm_history.log`, loaded
    /// from the file on first use (so a restart never writes them twice).
    history_seen: Arc<std::sync::Mutex<Option<std::collections::HashSet<String>>>>,
    /// A newer history read request replaces the pending one.
    history_gen: Arc<std::sync::atomic::AtomicU64>,
    /// Rolling history of the last raw Tydom attribute pushes for this alarm device —
    /// decoded (name=value+timestamp), not literal wire bytes (never carries a PIN —
    /// those only ever appear in outgoing commands, never in a Tydom push). Diagnostic
    /// only, exposed as an HA sensor attribute, so that diagnosing "what happened"
    /// needs no shell access to the bridge host.
    pub raw_event_history: Arc<std::sync::Mutex<std::collections::VecDeque<RawEventEntry>>>,
}

/// One entry in `AlarmWorkarounds::raw_event_history`.
#[derive(Debug, Clone, serde::Serialize)]
pub struct RawEventEntry {
    pub name: String,
    pub value: String,
    pub ts: u64,
}

impl AlarmWorkarounds {
    pub fn new(
        bridge: Arc<Bridge>,
        tydom: Arc<TydomApi>,
        config: AlarmConfig,
    ) -> Self {
        Self {
            bridge,
            tydom,
            config,
            fsm_state: Arc::new(Mutex::new(AlarmFsmState::Disarmed)),
            last_ack_at: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            ack_window_start: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            ack_window_count: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            triggered_info: Arc::new(Mutex::new(None)),
            recovery_attempts: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            recovery_in_progress: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cmd_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            zone_settle_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            disarm_confirmed: Arc::new(tokio::sync::Notify::new()),
            degraded: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            last_arm_order: Arc::new(std::sync::Mutex::new(None)),
            panel_left_disarmed: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            cmd_results: tokio::sync::broadcast::channel(16).0,
            arm_in_progress: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            radio_busy_until: Arc::new(std::sync::Mutex::new(std::time::Instant::now())),
            last_defect_message: Arc::new(std::sync::Mutex::new(None)),
            last_audit_ha_state: Arc::new(std::sync::Mutex::new(None)),
            triggered_zones: Arc::new(std::sync::Mutex::new(Vec::new())),
            zone_labels: Arc::new(std::sync::RwLock::new(Vec::new())),
            label_received: Arc::new(tokio::sync::Notify::new()),
            histo_entries: Arc::new(std::sync::Mutex::new(Vec::new())),
            histo_received: Arc::new(tokio::sync::Notify::new()),
            histo_lock: Arc::new(tokio::sync::Mutex::new(())),
            history_seen: Arc::new(std::sync::Mutex::new(None)),
            history_gen: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            raw_event_history: Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new())),
        }
    }

    /// Maximum entries kept in `raw_event_history` — small on purpose, this device runs
    /// on a router with ~10MB free flash and constrained RAM.
    const RAW_EVENT_HISTORY_CAP: usize = 20;

    /// Record one raw Tydom attribute push for the diagnostic history sensor.
    /// `value` is truncated defensively — Tydom attrs are small, but never trust an
    /// upstream payload size unconditionally.
    pub fn record_raw_event(&self, name: &str, value: &serde_json::Value) {
        let mut value_str = value.to_string();
        if value_str.len() > 200 {
            // `String::truncate` panics unless the byte offset falls on a UTF-8 char
            // boundary — Tydom attrs include French labels (cdata:label — "Entrée",
            // "Séjour"…) with multi-byte accented characters, so a fixed byte offset
            // is not safe (found by code review 2026-07-11; panic=abort would have
            // killed the whole process, not just this push). Walk back to the
            // nearest valid boundary at or before 200.
            let mut cut = 200;
            while cut > 0 && !value_str.is_char_boundary(cut) {
                cut -= 1;
            }
            value_str.truncate(cut);
            value_str.push('…');
        }
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        if let Ok(mut guard) = self.raw_event_history.lock() {
            guard.push_back(RawEventEntry { name: name.to_string(), value: value_str, ts });
            while guard.len() > Self::RAW_EVENT_HISTORY_CAP {
                guard.pop_front();
            }
        }
    }

    /// Snapshot the raw event history as a JSON array (newest last), for publishing.
    pub fn raw_event_history_json(&self) -> serde_json::Value {
        let guard = match self.raw_event_history.lock() {
            Ok(g) => g,
            Err(_) => return serde_json::json!([]),
        };
        serde_json::to_value(guard.iter().collect::<Vec<_>>()).unwrap_or(serde_json::json!([]))
    }

    /// Set triggered zones from a cdata:eventAlarm[intrusion/preAlarm] event.
    /// Zone IDs are 1-based (already normalized from Tydom 0-based).
    pub fn set_triggered_zones(&self, zones: Vec<u32>) {
        if let Ok(mut guard) = self.triggered_zones.lock() {
            // Merge: add new zones, don't remove existing ones (multi-zone triggers)
            for z in zones {
                if !guard.contains(&z) {
                    guard.push(z);
                }
            }
        }
    }

    /// Clear triggered zones (called on cdata:arret / disarmed).
    pub fn clear_triggered_zones(&self) {
        if let Ok(mut guard) = self.triggered_zones.lock() {
            guard.clear();
        }
    }

    /// Get current triggered zones (snapshot).
    pub fn get_triggered_zones(&self) -> Vec<u32> {
        self.triggered_zones.lock().map(|g| g.clone()).unwrap_or_default()
    }

    /// Load zone labels from Tydom `label` cdata response.
    /// Parses zones array: [{id: 0, nameStd: "HALL", nameCustom: "Zone A"}, ...]
    /// Stores as 1-based (id+1) with nameCustom preferred over nameStd.
    pub async fn load_zone_labels_from_label_response(&self, label_json: &serde_json::Value) {
        let Some(zones) = label_json.get("zones").and_then(|z| z.as_array()) else { return };
        let mut labels = Vec::new();
        for zone in zones {
            let Some(id_0) = zone.get("id").and_then(|v| v.as_u64()) else { continue };
            let id_1 = id_0 as u32 + 1; // normalize to 1-based
            let name = zone.get("nameCustom").and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| zone.get("nameStd").and_then(|v| v.as_str()))
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("Zone {}", id_1));
            labels.push((id_1, name));
        }
        if !labels.is_empty() {
            if let Ok(mut guard) = self.zone_labels.write() {
                *guard = labels;
                info!("Alarm: loaded {} zone labels from Tydom", guard.len());
            }
        }
    }

    /// Get zone label for a given 1-based zone ID.
    pub fn zone_label(&self, zone_id: u32) -> String {
        self.zone_labels.read().ok()
            .and_then(|g| g.iter().find(|(id, _)| *id == zone_id).map(|(_, n)| n.clone()))
            .unwrap_or_else(|| format!("Zone {}", zone_id))
    }

    /// Returns true if the given ha_state differs from the last audit snapshot state,
    /// and updates the tracked state. Used to suppress identical alarm_state_snapshot
    /// entries from periodic Tydom refreshes that change nothing.
    pub fn audit_ha_state_changed(&self, ha_state: &str) -> bool {
        let mut guard = self.last_audit_ha_state.lock().unwrap();
        if guard.as_deref() == Some(ha_state) {
            return false;
        }
        *guard = Some(ha_state.to_string());
        true
    }

    /// Increment the alarm command generation counter and return the new value.
    /// Call before issuing any alarm ARM/DISARM command. Stale watchdog tasks
    /// that captured a previous gen will self-cancel on next check.
    pub fn next_cmd_gen(&self) -> u64 {
        self.cmd_gen.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1
    }

    /// Returns the current alarm command generation counter.
    pub fn current_cmd_gen(&self) -> u64 {
        self.cmd_gen.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Record the moment the alarm entered triggered state.
    /// `pre_mode` is the alarmMode value just before the trigger — used for re-arming.
    /// Only the first call takes effect; subsequent calls while still triggered are no-ops.
    pub async fn record_triggered(&self, pre_mode: Option<String>) {
        let mut info = self.triggered_info.lock().await;
        if info.is_none() {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs()).unwrap_or(0);
            *info = Some((ts, pre_mode));
        }
    }

    /// Clear the alarm triggered state (called on disarm / arret event).
    pub async fn clear_triggered(&self) {
        *self.triggered_info.lock().await = None;
        self.recovery_attempts.store(0, std::sync::atomic::Ordering::Relaxed);
    }

    /// Increment recovery attempt counter (called by watchdog before each auto-disarm).
    /// Returns the new count.
    pub fn increment_recovery_attempts(&self) -> u64 {
        self.recovery_attempts.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
    }

    /// Read current auto-ACK count in the rolling 10-min window.
    pub fn current_ack_window_count(&self) -> u64 {
        self.ack_window_count.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Returns (unix_ts_triggered, Option<pre_trigger_alarmMode>) if alarm is currently triggered.
    pub async fn get_triggered_info(&self) -> Option<(u64, Option<String>)> {
        self.triggered_info.lock().await.clone()
    }

    /// Apply one FSM input: run transition, update fsm_state, execute effects.
    /// This is the authoritative path — ha_state_override is set in the MqttStore.
    /// ha_state itself is never published from here — it is a pure derive of the raw
    /// Tydom attrs (see AlarmView-to-be / project_ha_state), never an FSM-invented value.
    pub async fn apply_fsm_input(
        &self,
        input: AlarmInput,
        device_id: u64,
        endpoint_id: u64,
        mqtt_publisher: &Arc<MqttPublisher>,
    ) {
        if Self::input_shows_panel_armed(&input) {
            self.panel_left_disarmed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let (effects, disarmed) = {
            let mut guard = self.fsm_state.lock().await;
            let (new_state, effects) = transition(guard.clone(), input);
            let disarmed = new_state == AlarmFsmState::Disarmed;
            *guard = new_state;
            (effects, disarmed)
        };
        if disarmed {
            self.set_degraded(device_id, endpoint_id, false, mqtt_publisher).await;
        }
        self.execute_push_effects(effects, device_id, endpoint_id, mqtt_publisher).await;
    }

    /// Execute the effects produced by an FSM transition.
    /// Handles audit, MQTT event publish, persistence, SpawnAck, RecordTriggered,
    /// ClearTriggered, and the pending-command disk queue. The FSM no longer emits any
    /// Tydom-dispatch effect — arm/disarm/panic/ack are sent by command_router directly.
    async fn execute_push_effects(
        &self,
        effects: Vec<AlarmEffect>,
        device_id: u64,
        endpoint_id: u64,
        mqtt_publisher: &Arc<MqttPublisher>,
    ) {
        for effect in effects {
            match effect {
                AlarmEffect::AppendAudit { source, event, description } => {
                    self.bridge.alarm_audit.append(source, event, &description,
                        serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id }));
                }
                AlarmEffect::PublishMqttEvent { kind, description, extra } => {
                    mqtt_publisher.publish_event(kind, "tydom", &description, extra).await;
                }
                AlarmEffect::SpawnAck => {
                    self.spawn_auto_acknowledge_defects(device_id, endpoint_id);
                }
                AlarmEffect::RecordTriggered { pre_arm_ha } => {
                    // Map FSM HA state back to watchdog-compatible alarmMode-style string
                    let pre_mode = pre_arm_ha.map(|ha| match ha {
                        "armed_away" => "ON",
                        "armed_home" => "HOME_ARM",
                        "armed_night" => "NIGHT_ARM",
                        other => other,
                    }.to_string());
                    self.record_triggered(pre_mode).await;
                }
                AlarmEffect::ClearTriggered => {
                    self.clear_triggered().await;
                }
                AlarmEffect::PersistFsmState => {
                    let state = self.fsm_state.lock().await.clone();
                    command_queue::persist_fsm_state(&state);
                }
                AlarmEffect::WritePendingCommand { target } => {
                    let target_str = match target {
                        ArmTarget::Away  => "ARM_AWAY",
                        ArmTarget::Home  => "ARM_HOME",
                        ArmTarget::Night => "ARM_NIGHT",
                    };
                    command_queue::write(command_queue::PersistedKind::AlarmArm {
                        target: target_str.to_string(),
                        device_id,
                        endpoint_id,
                    });
                }
                AlarmEffect::ClearPendingCommand => {
                    command_queue::clear();
                }
                // The exhaustive match (no catch-all `_`) forces any new AlarmEffect
                // variant to be explicitly categorised. The former command-dispatch
                // effects (SendTydom*/SpawnCommandWatchdog/CancelCommandWatchdog) were
                // no-ops here — the real dispatch + 2s/5s watchdog live in command_router —
                // and were removed in the FSM collapse.
            }
        }
    }

    /// Classify a Tydom cdata alarm event name + zones into an FSM input.
    /// Uses zone config to determine ZoneMode for "marcheZone" events.
    pub fn classify_cdata_event(&self, event_name: &str, zones: Vec<u32>) -> Option<AlarmInput> {
        match event_name {
            "arret"        => Some(AlarmInput::CdataDisarmed),
            "marcheTotale" => Some(AlarmInput::CdataArmedFull),
            "marcheZone"   => {
                let mut zones = zones;
                zones.sort_unstable();
                let mut zones_home  = self.config.zones_home.clone().unwrap_or_default();
                let mut zones_night = self.config.zones_night.clone().unwrap_or_default();
                zones_home.sort_unstable();
                zones_night.sort_unstable();
                // Night mode: zones match night config AND home ≠ night (otherwise HOME)
                let mode = if zones == zones_night
                    && self.config.zones_night.is_some()
                    && (zones_home != zones_night || zones_home.is_empty())
                {
                    ZoneMode::Night
                } else {
                    ZoneMode::Home
                };
                Some(AlarmInput::CdataArmedZone { mode })
            }
            "preAlarm"  => Some(AlarmInput::CdataPreAlarm  { zones }),
            "intrusion" => Some(AlarmInput::CdataIntrusion { zones }),
            other        => Some(AlarmInput::CdataUnknown  { name: other.to_string() }),
        }
    }

    /// Classify a Tydom data-push alarm attribute into an FSM input.
    /// Returns None for non-alarm attributes.
    pub fn classify_push_attr(attr_name: &str, value: &serde_json::Value) -> Option<AlarmInput> {
        match attr_name {
            "alarmState" => value.as_str().map(|s| AlarmInput::PushAlarmState { raw: s.to_string() }),
            "alarmMode"  => value.as_str().map(|s| AlarmInput::PushAlarmMode  { raw: s.to_string() }),
            "alarmSOS"   => value.as_bool().map(|b| AlarmInput::PushAlarmSos  { active: b }),
            _ => None,
        }
    }

    /// Classify an MQTT alarm command (ARM_AWAY / ARM_HOME / ARM_NIGHT / DISARM) into an FSM input.
    pub fn classify_alarm_command(target_state: AlarmState) -> AlarmInput {
        match target_state {
            AlarmState::ArmedAway  => AlarmInput::CommandArm { target: ArmTarget::Away },
            AlarmState::ArmedHome  => AlarmInput::CommandArm { target: ArmTarget::Home },
            AlarmState::ArmedNight => AlarmInput::CommandArm { target: ArmTarget::Night },
            AlarmState::Disarmed   => AlarmInput::CommandDisarm,
            AlarmState::Triggered  => AlarmInput::CommandTrigger,
            AlarmState::Unknown    => AlarmInput::CommandDisarm, // fallback
        }
    }

    /// Execute an alarm state change with mode-specific behavior
    pub async fn execute_alarm_command(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!(
            "Alarm[{}]: Executing {:?} (mode={:?})",
            device_id, target_state, self.config.bridge_mode
        );

        let mode = self.bridge.alarm_mode.lock().await.clone();
        match mode {
            AlarmBridgeMode::Passthrough => {
                self.execute_passthrough(device_id, endpoint_id, target_state).await
            }
            AlarmBridgeMode::Proxy => {
                self.execute_proxy(device_id, endpoint_id, target_state).await
            }
        }
    }

    /// Passthrough mode: Direct command forwarding
    async fn execute_passthrough(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let zones = self.get_zones_for_state(target_state);
        let cmd = target_state.to_tydom_cmd();

        self.tydom
            .put_alarm_cdata(device_id, endpoint_id, &self.config.pin, cmd, zones)
            .await?;

        debug!("Alarm[{}]: Passthrough command sent", device_id);
        Ok(())
    }

    /// Proxy mode: auto-ACK before any command when triggered or unackedEvent=true,
    /// then forward command. Rollback removed — FSM owns ha_state, Tydom push updates it.
    async fn execute_proxy(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Auto-ACK before any action when the alarm has pending events to clear:
        //   1. Always ACK on DISARM (standard sequence)
        //   2. ACK before re-arm if triggered or unackedEvent=true — Tydom rejects
        //      arm commands when defects are not acknowledged
        // ACK is for events, not defects: only after a trigger. Arming is never
        // delayed by it (2.3.8+).
        let needs_ack = target_state == AlarmState::Disarmed
            || matches!(
                self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await,
                Some(crate::mqtt::MqttDevice::Alarm(ref a)) if a.ha_state() == "triggered"
            );
        if needs_ack {
            self.auto_acknowledge_defects(device_id, endpoint_id).await;
        }
        self.execute_passthrough(device_id, endpoint_id, target_state).await
    }


    /// Retry an order after a Tydom reconnection: the same planned transition as
    /// an order from HA (alarm/transition.rs), in the generation the caller took.
    pub async fn retry_arm_after_reconnect(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!("Alarm[{}]: retrying {:?} after reconnect", device_id, target_state);
        let gen = self.current_cmd_gen();
        match self.run_transition(device_id, endpoint_id, target_state, gen, None).await {
            crate::alarm::transition::Outcome::Done { .. } | crate::alarm::transition::Outcome::Superseded => Ok(()),
            crate::alarm::transition::Outcome::Failed(e) | crate::alarm::transition::Outcome::NotSent(e) => Err(e.into()),
        }
    }

    /// Listen for the gateway's answers to the next alarm commands.
    pub fn subscribe_cmd_results(&self) -> tokio::sync::broadcast::Receiver<String> {
        self.cmd_results.subscribe()
    }

    /// The gateway answered an alarm command (`values.result` of `cdata:zoneCmd`
    /// or `cdata:alarmCmd`).
    pub fn push_cmd_result(&self, result: &str) {
        let _ = self.cmd_results.send(result.to_string());
    }

    /// Remember an order sent to the panel: an arm order is kept for
    /// `take_recent_arm_order`, any other order (disarm, panic) forgets it.
    pub fn record_order(&self, target: AlarmState) {
        let mut g = self.last_arm_order.lock().unwrap_or_else(|e| e.into_inner());
        *g = target.is_armed().then(|| (target, std::time::Instant::now()));
        self.panel_left_disarmed.store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// True when `input` is an observation of the panel out of "disarmed":
    /// armed (full or zones) or in exit/entry delay. Commands from HA are not
    /// observations and never count.
    pub fn input_shows_panel_armed(input: &AlarmInput) -> bool {
        match input {
            AlarmInput::CdataArmedFull | AlarmInput::CdataArmedZone { .. } => true,
            AlarmInput::PushAlarmMode { raw } => !matches!(raw.as_str(), "OFF" | "MAINTENANCE"),
            AlarmInput::PushAlarmState { raw } => raw.as_str() != "OFF",
            _ => false,
        }
    }

    /// Whether the panel was seen out of "disarmed" since the last arm order.
    pub fn panel_left_disarmed(&self) -> bool {
        self.panel_left_disarmed.load(std::sync::atomic::Ordering::SeqCst)
    }


    /// Plain French message for the defects the panel reports, or `None` if none.
    /// Spoken as is by HA: it must make sense alone.
    pub fn defect_message(a: &crate::mqtt::alarm::MqttAlarm) -> Option<String> {
        let mut parts: Vec<&str> = Vec::new();
        if a.syst_battery_defect == Some(true) {
            parts.push("Un détecteur d'alarme a une pile faible");
        }
        if a.unit_battery_defect == Some(true) {
            parts.push("La centrale d'alarme a une pile faible");
        }
        if a.syst_open_issue == Some(true) {
            parts.push("Une ouverture surveillée par l'alarme est restée ouverte");
        }
        if a.syst_supervision_defect == Some(true) {
            parts.push("Un détecteur d'alarme ne répond plus");
        }
        if a.syst_sector_defect == Some(true) {
            parts.push("La centrale d'alarme n'est plus sur secteur");
        }
        if a.syst_technical_defect == Some(true) || a.alarm_technical == Some(true) {
            parts.push("L'alarme signale un défaut technique");
        }
        if a.syst_auto_protect == Some(true) || a.unit_auto_protect == Some(true) {
            parts.push("Un élément de l'alarme a été ouvert ou arraché");
        }
        (!parts.is_empty()).then(|| format!("{}.", parts.join(". ")))
    }

    /// Recompute the defect message from the stored alarm and publish it if it
    /// changed. A new defect also goes to the event stream (audit + HA).
    pub async fn refresh_defect_message(
        &self,
        device_id: u64,
        endpoint_id: u64,
        mqtt_publisher: &Arc<MqttPublisher>,
    ) {
        let Some(crate::mqtt::MqttDevice::Alarm(a)) =
            self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await
        else {
            return;
        };
        let mut msg = Self::defect_message(&a);
        if msg.is_some() {
            let detail = self.open_issue_sentences(device_id, endpoint_id).await;
            if !detail.is_empty() {
                msg = Some(detail.join(" "));
            }
        }
        if !self.defect_message_changed(&msg) {
            return;
        }
        let mqtt_id = format!("{}_{}", device_id, endpoint_id);
        mqtt_publisher.publish_defect_state(&mqtt_id, msg.as_deref()).await;
        if let Some(m) = &msg {
            warn!("Alarm[{}]: défaut signalé par la centrale — {}", device_id, m);
            mqtt_publisher.publish_event("alarm_defect", "tydom", m,
                serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id })).await;
        } else {
            info!("Alarm[{}]: plus aucun défaut signalé", device_id);
        }
    }

    /// Plain French sentences for the panel's open issues (`histo OPEN_ISSUES`):
    /// which product, which zone. Entries without a product are skipped; the
    /// flag-based `defect_message` stays the fallback.
    pub fn describe_open_issues(
        entries: &[serde_json::Value],
        zone_label: impl Fn(u32) -> String,
    ) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for v in entries {
            // CURRENT_DEFECTS shape: the product and its defects, no event.
            if let (Some(product), Some(defects)) = (v.get("product"), v.get("defects").and_then(|d| d.as_array())) {
                let pick = |k: &str| product.get(k).and_then(|x| x.as_str()).map(str::trim)
                    .filter(|x| !x.is_empty()).map(str::to_string);
                let Some(name) = pick("nameCustom").or_else(|| pick("nameStd")) else { continue };
                let product_txt = match pick("typeLong") {
                    Some(k) if !name.contains(&k) => format!("{} {}", k, name),
                    _ => name,
                };
                for d in defects.iter().filter_map(|d| d.as_str()) {
                    let what = match d.to_lowercase().as_str() {
                        x if x.contains("pile") || x.contains("batt") => "Pile faible",
                        x if x.contains("supervision") || x.contains("liaison") => "Ne répond plus",
                        x if x.contains("autoprot") => "Autoprotection ouverte",
                        x if x.contains("ouvert") || x.contains("issue") => "Resté ouvert",
                        _ => "Défaut",
                    };
                    let sentence = format!("{} : {}.", what, product_txt);
                    if !out.contains(&sentence) {
                        out.push(sentence);
                    }
                }
                continue;
            }
            let Some(ev) = v.get("event") else { continue };
            let Some(product) = ev.get("product") else { continue };
            let pick = |k: &str| product.get(k).and_then(|x| x.as_str()).map(str::trim)
                .filter(|x| !x.is_empty()).map(str::to_string);
            let Some(name) = pick("nameCustom").or_else(|| pick("nameStd")).or_else(|| pick("number")) else {
                continue;
            };
            let kind = pick("typeLong");
            let ev_name = ev.get("name").and_then(|x| x.as_str()).unwrap_or("").to_lowercase();
            let what = if ev_name.contains("pile") || ev_name.contains("batt") {
                "Pile faible"
            } else if ev_name.contains("supervision") || ev_name.contains("liaison") {
                "Ne répond plus"
            } else if ev_name.contains("autoprot") || ev_name.contains("sabot") {
                "Autoprotection ouverte"
            } else if ev_name.contains("ouvert") || ev_name.contains("issue") {
                "Resté ouvert"
            } else {
                "Défaut"
            };
            let product_txt = match kind {
                Some(k) if !name.contains(&k) => format!("{} {}", k, name),
                _ => name,
            };
            let zones: Vec<String> = ev.get("zones").and_then(|z| z.as_array()).into_iter().flatten()
                .filter_map(|z| z.as_u64()).map(|z| zone_label(z as u32)).collect();
            let sentence = if zones.is_empty() {
                format!("{} : {}.", what, product_txt)
            } else {
                format!("{} : {}, {}.", what, product_txt, zones.join(", "))
            };
            if !out.contains(&sentence) {
                out.push(sentence);
            }
        }
        out
    }

    /// Open issues as sentences, or empty if the panel does not answer.
    async fn open_issue_sentences(&self, device_id: u64, endpoint_id: u64) -> Vec<String> {
        // CURRENT_DEFECTS holds the product with a low battery or a fault
        // (`{"defects": ["pile"], "product": {…}}`, tests of 2026-11-09).
        for kind in ["OPEN_ISSUES", "CURRENT_DEFECTS", "UNACKED_EVENTS"] {
            let sentences = self.open_issue_sentences_of(device_id, endpoint_id, kind).await;
            if !sentences.is_empty() {
                return sentences;
            }
        }
        Vec::new()
    }

    async fn open_issue_sentences_of(&self, device_id: u64, endpoint_id: u64, kind: &str) -> Vec<String> {
        let _histo = self.histo_lock.lock().await;
        self.histo_entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let received = self.histo_received.notified();
        tokio::pin!(received);
        received.as_mut().enable();
        let mut entries = match self.tydom.get_alarm_histo_all(device_id, endpoint_id, kind, 10).await {
            Ok(e) => e,
            Err(e) => {
                warn!("Alarm[{}]: histo {} failed: {}", device_id, kind, e);
                return Vec::new();
            }
        };
        if entries.is_empty() {
            // The data comes as `cdata:histo` pushes after the empty 200.
            if tokio::time::timeout(std::time::Duration::from_secs(4), received).await.is_ok() {
                tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            }
            entries = std::mem::take(&mut *self.histo_entries.lock().unwrap_or_else(|e| e.into_inner()));
        }
        info!("Alarm[{}]: histo {} → {}", device_id, kind, serde_json::Value::Array(entries.clone()));
        Self::describe_open_issues(&entries, |z| self.zone_label(z))
    }

    /// The panel's history (`ALL`, the list the official app shows), read and
    /// written to `alarm_history.log`: one JSON line per entry not seen before,
    /// with the panel's own date and the time of the read. Read-only on the panel.
    /// Asked after every panel event, at startup and from the HA button: a beep
    /// or a refusal must be explainable afterwards, whatever the log level.
    pub async fn log_panel_history(&self, device_id: u64, endpoint_id: u64, why: &str) {
        let entries = {
            let _histo = self.histo_lock.lock().await;
            self.histo_entries.lock().unwrap_or_else(|e| e.into_inner()).clear();
            let first = self.histo_received.notified();
            tokio::pin!(first);
            first.as_mut().enable();
            let mut entries = match self.tydom.get_alarm_histo_all(device_id, endpoint_id, "ALL", Self::HISTORY_READ_LEN).await {
                Ok(e) => e,
                Err(e) => {
                    warn!("Alarm[{}]: panel history read failed ({}): {}", device_id, why, e);
                    return;
                }
            };
            if entries.is_empty() {
                // One `cdata:histo` push per entry after the empty 200: wait for the
                // first, then until the pushes stop (1.2 s of quiet, 15 s at most).
                if tokio::time::timeout(std::time::Duration::from_secs(5), first).await.is_ok() {
                    let end = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
                    loop {
                        let next = self.histo_received.notified();
                        if tokio::time::timeout(std::time::Duration::from_millis(1200), next).await.is_err()
                            || tokio::time::Instant::now() >= end { break; }
                    }
                }
                entries = std::mem::take(&mut *self.histo_entries.lock().unwrap_or_else(|e| e.into_inner()));
            }
            entries
        };
        let path = crate::bridge::config::data_dir().join("alarm_history.log");
        let read_ts = chrono::Utc::now().to_rfc3339();
        let new_lines = {
            let mut guard = self.history_seen.lock().unwrap_or_else(|e| e.into_inner());
            let seen = guard.get_or_insert_with(|| Self::history_keys_from_file(&path));
            Self::new_history_lines(&entries, seen, &read_ts, why)
        };
        if new_lines.is_empty() {
            info!("Alarm[{}]: panel history read ({}): {} entries, nothing new", device_id, why, entries.len());
            return;
        }
        use std::io::Write;
        match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            Ok(mut f) => {
                for (line, summary) in &new_lines {
                    info!("Alarm[{}]: panel history — {}", device_id, summary);
                    let _ = writeln!(f, "{}", line);
                }
            }
            Err(e) => warn!("Alarm[{}]: cannot write {:?}: {}", device_id, path, e),
        }
    }

    /// How many entries one history read asks for (newest first).
    const HISTORY_READ_LEN: u32 = 30;

    /// An entry without its position in the list (`index`, `step`, `nbElemTot`
    /// move each time the panel adds an event): what stays identifies it.
    pub(crate) fn history_entry_identity(entry: &serde_json::Value) -> serde_json::Value {
        let mut e = entry.clone();
        if let Some(o) = e.as_object_mut() {
            for k in ["index", "step", "nbElemTot"] { o.remove(k); }
        }
        e
    }

    /// The JSON lines (and a one-line summary) of the entries not seen yet,
    /// oldest first. Empty answers (`nbElemTot: 0`) are skipped.
    pub(crate) fn new_history_lines(
        entries: &[serde_json::Value],
        seen: &mut std::collections::HashSet<String>,
        read_ts: &str,
        why: &str,
    ) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for entry in entries.iter().rev() {
            let id = Self::history_entry_identity(entry);
            if id.as_object().map(|o| o.is_empty()).unwrap_or(true) { continue; }
            if !seen.insert(id.to_string()) { continue; }
            let event = id.get("event");
            let date = event.and_then(|e| e.get("date")).and_then(|d| d.as_str()).unwrap_or("").to_string();
            let name = event.and_then(|e| e.get("name")).and_then(|n| n.as_str()).map(String::from)
                .or_else(|| id.get("defects").map(|d| format!("défaut {}", d)))
                .unwrap_or_else(|| "?".to_string());
            let line = serde_json::json!({
                "read_ts": read_ts, "why": why, "panel_date": date, "name": name, "entry": id,
            }).to_string();
            out.push((line, format!("{} {} {}", date, name, id)));
        }
        out
    }

    fn history_keys_from_file(path: &std::path::Path) -> std::collections::HashSet<String> {
        let mut keys = std::collections::HashSet::new();
        if let Ok(text) = std::fs::read_to_string(path) {
            for l in text.lines() {
                if let Some(e) = serde_json::from_str::<serde_json::Value>(l).ok().and_then(|v| v.get("entry").cloned()) {
                    keys.insert(e.to_string());
                }
            }
        }
        keys
    }

    /// Read the panel history `delay_secs` from now, never during an alarm order
    /// (the X3D radio is the alarm's then); a newer request replaces this one.
    pub fn spawn_panel_history(self: &Arc<Self>, device_id: u64, endpoint_id: u64, why: &'static str, delay_secs: u64) {
        use std::sync::atomic::Ordering::SeqCst;
        let gen = self.history_gen.fetch_add(1, SeqCst) + 1;
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(delay_secs)).await;
            if me.history_gen.load(SeqCst) != gen { return; }
            while me.arm_in_progress.load(SeqCst) {
                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
            }
            me.wait_radio_quiet().await;
            me.log_panel_history(device_id, endpoint_id, why).await;
        });
    }

    /// A `cdata:histo` push: keep its entries for the pending histo query.
    pub fn push_histo(&self, value: &serde_json::Value) {
        let mut g = self.histo_entries.lock().unwrap_or_else(|e| e.into_inner());
        match value {
            serde_json::Value::Array(items) => g.extend(items.iter().cloned()),
            v => g.push(v.clone()),
        }
        drop(g);
        self.histo_received.notify_one();
    }

    /// `refresh_defect_message` off the message pump (it queries Tydom).
    pub fn spawn_refresh_defect_message(
        &self,
        device_id: u64,
        endpoint_id: u64,
        mqtt_publisher: Arc<MqttPublisher>,
    ) {
        let alarm = self.clone();
        tokio::spawn(async move {
            alarm.refresh_defect_message(device_id, endpoint_id, &mqtt_publisher).await;
        });
    }

    /// Record `msg` as the current defect message; true if it changed.
    pub fn defect_message_changed(&self, msg: &Option<String>) -> bool {
        let mut g = self.last_defect_message.lock().unwrap_or_else(|e| e.into_inner());
        if *g == *msg {
            return false;
        }
        *g = msg.clone();
        true
    }

    /// The arm order sent less than `max_age` ago, if any; consumes it.
    pub fn take_recent_arm_order(&self, max_age: std::time::Duration) -> Option<AlarmState> {
        let mut g = self.last_arm_order.lock().unwrap_or_else(|e| e.into_inner());
        match g.take() {
            Some((t, at)) if at.elapsed() <= max_age => Some(t),
            _ => None,
        }
    }

    pub fn force_arm_enabled(&self) -> bool {
        self.config.force_arm
    }

    /// Arm orders leave as `FORCED_ON` from the start (see `AlarmConfig::force_arm_always`).
    pub fn force_arm_always(&self) -> bool {
        self.config.force_arm_always
    }

    /// The arm order itself, already forced: same auto-ACK rule as
    /// `execute_proxy` (only after a trigger), then `FORCED_ON`.
    pub async fn execute_forced_first(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let triggered = matches!(
            self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await,
            Some(crate::mqtt::MqttDevice::Alarm(ref a)) if a.ha_state() == "triggered"
        );
        if triggered {
            self.auto_acknowledge_defects(device_id, endpoint_id).await;
        }
        self.send_forced_arm(device_id, endpoint_id, target_state).await
    }

    /// Raise or clear the "Mode dégradé" sensor; publishes only on change.
    pub async fn set_degraded(
        &self,
        device_id: u64,
        endpoint_id: u64,
        on: bool,
        mqtt_publisher: &Arc<MqttPublisher>,
    ) {
        let was = self.degraded.swap(on, std::sync::atomic::Ordering::SeqCst);
        if was == on {
            return;
        }
        let mqtt_id = format!("{}_{}", device_id, endpoint_id);
        mqtt_publisher.publish_degraded_state(&mqtt_id, on).await;
        if on {
            warn!("Alarm[{}]: MODE DÉGRADÉ — armée malgré un défaut ou un refus de la centrale", device_id);
            self.bridge.alarm_audit.append("bridge", "FORCED_ARM",
                "Armée malgré un défaut ou un refus de la centrale",
                serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id }));
            let published = self.last_defect_message.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let cause = match published {
                Some(m) => Some(m),
                None => match self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await {
                    Some(crate::mqtt::MqttDevice::Alarm(a)) => Self::defect_message(&a),
                    _ => None,
                },
            };
            let text = match &cause {
                Some(c) => format!("L'alarme s'est armée en forcé. {}", c),
                None => "L'alarme s'est armée en forcé malgré un refus de la centrale.".to_string(),
            };
            mqtt_publisher.publish_event("alarm_degraded", "bridge", &text,
                serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id, "cause": cause })).await;
        } else {
            info!("Alarm[{}]: mode dégradé levé (désarmée)", device_id);
        }
    }


    /// ACK defects → wait 2 s → `FORCED_ON`, without raising "Mode dégradé": the
    /// caller raises it once the panel confirms it is armed.
    pub async fn send_forced_arm(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // No ACK and no pause (2.3.8): an ACK does not clear a battery defect and
        // the order must leave at once.
        info!("Alarm[{}]: {:?} FORCED_ON", device_id, target_state);
        let zones = self.get_zones_for_state(target_state);
        self.tydom
            .put_alarm_cdata(device_id, endpoint_id, &self.config.pin, target_state.to_tydom_cmd_forced(), zones)
            .await?;
        Ok(())
    }


    /// Nothing armed the panel: say so plainly, with the cause when known.
    pub async fn report_arm_failed(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
        mqtt_publisher: &Arc<MqttPublisher>,
    ) {
        let cause = match self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await {
            Some(crate::mqtt::MqttDevice::Alarm(a)) => Self::defect_message(&a),
            _ => None,
        };
        let text = match &cause {
            Some(c) => format!("L'alarme n'a pas pu être armée. {}", c),
            None => "L'alarme n'a pas pu être armée : la centrale refuse.".to_string(),
        };
        warn!("Alarm[{}]: {:?} — {}", device_id, target_state, text);
        self.bridge.alarm_audit.append("bridge", "ARM_FAILED", &text,
            serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id,
                                "target": format!("{:?}", target_state), "cause": cause }));
        mqtt_publisher.publish_event("arm_failed", "bridge", &text,
            serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id,
                                "target": format!("{:?}", target_state), "cause": cause })).await;
    }

    /// Trigger panic alarm immediately.
    ///
    /// Sends `alarmCmd=PANIC` directly — no ACK, no zone list, no optimistic state.
    /// State update comes from Tydom push (preAlarm → intrusion events).
    pub async fn execute_panic(
        &self,
        device_id: u64,
        endpoint_id: u64,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!("Alarm[{}]: PANIC triggered", device_id);
        self.tydom
            .put_alarm_cdata(device_id, endpoint_id, &self.config.pin, "PANIC", None)
            .await?;
        Ok(())
    }

    /// Auto-ACK workaround: Acknowledge defects before arming
    ///
    /// Tydom alarm rejects arm commands when there are open defects.
    /// This workaround sends an ACK command first to clear them.
    pub(crate) async fn auto_acknowledge_defects(&self, device_id: u64, endpoint_id: u64) {
        debug!("Alarm[{}]: Auto-acknowledging defects before arming", device_id);

        match self
            .tydom
            .put_ackevents_cdata(device_id, endpoint_id, &self.config.pin)
            .await
        {
            Ok(_) => {
                debug!("Alarm[{}]: Defects acknowledged", device_id);
            }
            Err(e) => {
                // ACK might fail if there are no defects - that's OK
                debug!("Alarm[{}]: ACK not needed or failed: {}", device_id, e);
            }
        }
    }

    /// Spawn auto-ACK in a separate task to avoid deadlocking the message pump.
    ///
    /// Debounced: only fires once per 60s to prevent ACK storms.
    /// After an alarm event, Tydom may push multiple attribute updates in quick succession,
    /// each of which could trigger another ACK → infinite loop without this guard.
    pub(crate) fn spawn_auto_acknowledge_defects(&self, device_id: u64, endpoint_id: u64) {
        use std::sync::atomic::Ordering;
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        // Debounce: at most one ACK per 60s
        let last = self.last_ack_at.load(Ordering::SeqCst);
        if now.saturating_sub(last) < 60 {
            debug!("auto-ACK debounced (last={}s ago)", now.saturating_sub(last));
            return;
        }
        self.last_ack_at.store(now, Ordering::SeqCst);

        // Sliding-window ACK storm detection: > 5 ACKs in 10 min = alarm stuck in defect.
        // This is an impossible state in normal operation — the ACK should clear the defect.
        // If it doesn't, the alarm panel is broken → restart the bridge (the
        // supervisor — the add-on's run.sh loop — will recover it).
        let window_start = self.ack_window_start.load(Ordering::Relaxed);
        let ack_count = if now.saturating_sub(window_start) > 600 {
            self.ack_window_start.store(now, Ordering::Relaxed);
            self.ack_window_count.store(1, Ordering::Relaxed);
            1
        } else {
            self.ack_window_count.fetch_add(1, Ordering::Relaxed) + 1
        };
        if ack_count > 5 {
            warn!("SANITY WATCHDOG: ACK storm — {} auto-ACKs in < 10min without defect clearing. \
                   Alarm panel may be stuck. Restarting bridge (run.sh will recover).", ack_count);
            std::process::exit(0);
        }

        let alarm = self.clone();
        tokio::spawn(async move {
            alarm.auto_acknowledge_defects(device_id, endpoint_id).await;
        });
    }

    /// Exposed for watchdog diagnostics: which zones should be armed for a given state.
    pub fn zones_for_state(&self, state: AlarmState) -> Option<Vec<u32>> {
        self.get_zones_for_state(state)
    }

    /// Compute the zone-aware `AlarmView` for MQTT publication — the only way to get a
    /// publishable `ha_state` for an alarm device (see `AlarmView` doc). Supplies the
    /// configured zone slices from `self.config` to `AlarmView::from_tydom`.
    ///
    /// For partial arm (alarmMode=ZONE), maps the currently-armed zone set against
    /// configured zones_home / zones_night to determine the precise HA state.
    /// `view.unrecognized_zones` is non-empty only when `view.ha_state == "armed_custom_bypass"`.
    pub fn alarm_view(&self, device: &crate::mqtt::alarm::MqttAlarm) -> crate::mqtt::AlarmView {
        crate::mqtt::AlarmView::from_tydom(
            device,
            self.config.zones_home.as_deref().unwrap_or(&[]),
            self.config.zones_night.as_deref().unwrap_or(&[]),
            self.config.zones_away.as_deref().unwrap_or(&[]),
        )
    }

    /// Get zone list for a given alarm state.
    /// Returns None to arm all zones (Tydom default when no zones field is sent).
    /// Empty zone lists are treated as None (full arm, not zone command).
    fn get_zones_for_state(&self, state: AlarmState) -> Option<Vec<u32>> {
        let zones = match state {
            AlarmState::ArmedHome  => self.config.zones_home.clone(),
            AlarmState::ArmedNight => self.config.zones_night.clone(),
            AlarmState::ArmedAway  => self.config.zones_away.clone(),
            // Disarmed / Triggered never send a zone list
            _ => return None,
        };
        // Empty zone list = arm all zones (use alarmCmd instead of zoneCmd)
        if zones.as_ref().is_some_and(|z| z.is_empty()) {
            None
        } else {
            zones
        }
    }

    /// Extract the 1-based triggering zone IDs from a `cdata:eventAlarm` or
    /// `histo` event payload — both share the same `event.zones: [{id: N}, ...]`
    /// shape (histo is documented as carrying "les mêmes valeurs que les
    /// eventAlarm push", see docs/wiki/Tydom-Protocol.md).
    fn extract_zones_from_event_data(event_data: &serde_json::Value) -> Vec<u32> {
        event_data
            .get("event")
            .and_then(|e| e.get("zones"))
            .and_then(|z| z.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|z| z.get("id").and_then(|id| id.as_u64()).map(|i| i as u32 + 1))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Who armed or disarmed, read from a spontaneous `cdata:eventAlarm`
    /// (`arret`, `marcheTotale`, `marcheZone`). Read-only: nothing is sent to Tydom.
    /// Priority as in hass-deltadore-tydom-component PR 419: named user code,
    /// then named product (badge, remote), then "nameStd number", nameStd, typeLong.
    pub fn alarm_actor_from_event(event_data: &serde_json::Value) -> Option<String> {
        let event = event_data.get("event")?;
        let text = |v: Option<&serde_json::Value>| {
            v.and_then(|s| s.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
        };
        if let Some(code) = text(event.get("accessCode").and_then(|a| a.get("nameCustom"))) {
            return Some(code);
        }
        let product = event.get("product")?;
        if let Some(name) = text(product.get("nameCustom")) {
            return Some(name);
        }
        if let Some(std) = text(product.get("nameStd")) {
            return Some(match product.get("number").and_then(|n| n.as_u64()) {
                Some(n) => format!("{} {}", std, n),
                None => std,
            });
        }
        text(product.get("typeLong"))
    }

    /// Panel event name in the bridge's vocabulary. Some Tyxal+ panels name an
    /// intrusion `alarmIntrusion` instead of `intrusion`; both mean the same
    /// trigger and must reach the same handling (zones, lastTriggerEvent, FSM).
    pub fn canonical_event_name(name: &str) -> &str {
        match name {
            "alarmIntrusion" => "intrusion",
            other => other,
        }
    }

    /// Build a last_trigger_event JSON string for a given alarm event.
    /// Format: {"event":"intrusion","zones":[1,2],"zone_names":["Zone A"],
    /// "detector":"DMB 0A0A0","timestamp":1716900000}
    pub fn build_trigger_event_json(event_name: &str, event_data: &serde_json::Value) -> String {
        let zones = Self::extract_zones_from_event_data(event_data);
        let event = event_data.get("event");
        let zone_names: Vec<String> = event
            .and_then(|e| e.get("zones"))
            .and_then(|z| z.as_array())
            .map(|arr| arr.iter()
                .filter_map(|z| z.get("nameCustom").and_then(|n| n.as_str()).map(str::to_string))
                .collect())
            .unwrap_or_default();
        let detector = event
            .and_then(|e| e.get("product"))
            .map(|p| [p.get("typeLong"), p.get("nameCustom")].iter()
                .filter_map(|v| v.and_then(|v| v.as_str()))
                .collect::<Vec<_>>()
                .join(" "))
            .filter(|d| !d.is_empty());

        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);

        serde_json::json!({
            "event": event_name,
            "zones": zones,
            "zone_names": zone_names,
            "detector": detector,
            "timestamp": ts
        })
        .to_string()
    }

    /// When alarmState/alarmSOS pushed the FSM straight to Triggered but no
    /// cdata:eventAlarm arrived to name the zone (fallback push path, seen on a
    /// real false alarm), fetch the REAL triggering zone(s) from
    /// Tydom's `histo` event history instead of publishing a description-only
    /// event with hardcoded empty zones. `histo` is the same read-only endpoint
    /// the official Tydom app itself queries for its event detail screen
    /// (docs/wiki/Tydom-Protocol.md "histo, lecture seule") — confirmed slow
    /// but reliable, and it retains several days of history, so there's no
    /// rush: retry for ~2 minutes rather than giving up after one attempt.
    ///
    /// Runs in its own task for the same reason as spawn_qqoqccp_trigger_log:
    /// the histo GET reuses the single Tydom WebSocket connection and would
    /// deadlock the pump if awaited inline from the push handler.
    pub fn spawn_histo_fallback_zones(
        &self,
        event_name: String,
        device_id: u64,
        endpoint_id: u64,
        mqtt_store: MqttStore,
        mqtt_publisher: Arc<MqttPublisher>,
    ) {
        let alarm = self.clone();
        let tydom = self.tydom.clone();
        tokio::spawn(async move {
            const RETRY_DELAYS_SECS: &[u64] = &[5, 10, 15, 30, 60];
            let mut last_histo: Option<serde_json::Value> = None;
            let mut zones: Vec<u32> = Vec::new();

            for (attempt, delay) in RETRY_DELAYS_SECS.iter().enumerate() {
                tokio::time::sleep(std::time::Duration::from_secs(*delay)).await;

                match tydom.get_alarm_histo(device_id, endpoint_id, "EVENTS", 0, 1).await {
                    Ok(histo) => {
                        let found = Self::extract_zones_from_event_data(&histo);
                        last_histo = Some(histo);
                        if !found.is_empty() {
                            zones = found;
                            break;
                        }
                        debug!("Alarm[{}:{}]: histo attempt {} returned no zones yet, retrying",
                            device_id, endpoint_id, attempt + 1);
                    }
                    Err(e) => {
                        warn!("Alarm[{}:{}]: histo fallback query attempt {} failed: {}",
                            device_id, endpoint_id, attempt + 1, e);
                    }
                }
            }

            let Some(histo) = last_histo else {
                warn!("Alarm[{}:{}]: histo fallback exhausted all {} attempts with no successful response — \
                    trigger reason stays unattributed for this episode",
                    device_id, endpoint_id, RETRY_DELAYS_SECS.len());
                return;
            };

            let event_json = Self::build_trigger_event_json(&event_name, &histo);
            let _ = mqtt_store.update_from_tydom_push(device_id, endpoint_id, "lastTriggerEvent",
                &serde_json::json!(event_json)).await;

            if zones.is_empty() {
                warn!("Alarm[{}:{}]: histo answered but carried no zones after all retries — \
                    Tydom itself has nothing to attribute this trigger to",
                    device_id, endpoint_id);
            } else {
                alarm.set_triggered_zones(zones.clone());
                for &zone_id in &zones {
                    let zone_name = alarm.zone_label(zone_id);
                    let topic = format!("{}/binary_sensor/alarm_zone_{}_triggered/state",
                        mqtt_publisher.topic_prefix(), zone_id);
                    let _ = mqtt_publisher.publish_raw(&topic, "ON").await;
                    debug!("Alarm: zone {} ({}) → binary_sensor ON (histo fallback, no eventAlarm push)", zone_id, zone_name);
                }
                info!("Alarm[{}:{}]: histo fallback attributed real zone(s) {:?}", device_id, endpoint_id, zones);
            }

            // The store write above only updates the in-memory MqttAlarm — this
            // task runs long after handle_tydom_push's own end-of-batch publish
            // already fired (without this data, since histo wasn't ready yet).
            // Republish now so the MQTT sensor/attributes actually reflect the
            // freshly-fetched lastTriggerEvent.
            if let Some(device) = mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await {
                let view = if let crate::mqtt::MqttDevice::Alarm(ref alarm_data) = device {
                    Some(alarm.alarm_view(alarm_data))
                } else {
                    None
                };
                if let Err(e) = mqtt_publisher.publish_device(&device, view.as_ref()).await {
                    warn!("Alarm[{}:{}]: failed to republish after histo fallback: {}", device_id, endpoint_id, e);
                }
            }
        });
    }

    /// Spawn a background QQOQCCP-structured trigger log (Quoi/Qui/Où/Quand/Comment/
    /// Combien/Pourquoi). Queries `histo` — which carries richer per-event context
    /// (exact date, access code, triggering product) than the real-time push — and
    /// appends one enriched audit + MQTT entry, in the window between the trigger
    /// and the user's ACK.
    ///
    /// Runs in its own task: the histo GET reuses the single Tydom WebSocket
    /// connection and would deadlock the message pump if awaited inline from the
    /// push handler (the pump can't route the GET's response while blocked on it).
    pub fn spawn_qqoqccp_trigger_log(
        &self,
        event_name: &'static str,
        device_id: u64,
        endpoint_id: u64,
        zones: Vec<u32>,
        mqtt_publisher: Arc<MqttPublisher>,
    ) {
        let bridge = self.bridge.clone();
        let tydom = self.tydom.clone();
        let fsm_state = self.fsm_state.clone();
        tokio::spawn(async move {
            // Tydom records the histo entry server-side around the same time as the
            // push notification — give it a moment to land before querying.
            tokio::time::sleep(std::time::Duration::from_secs(3)).await;

            let histo = match tydom.get_alarm_histo(device_id, endpoint_id, "EVENTS", 0, 1).await {
                Ok(json) => json,
                Err(e) => {
                    warn!("QQOQCCP[{}:{}]: histo query failed: {}", device_id, endpoint_id, e);
                    return;
                }
            };
            // get_alarm_histo() already extracts the Format B `.values` object
            let event = histo.get("event");

            let quoi = match event_name {
                "intrusion" => "Intrusion détectée".to_string(),
                "preAlarm"  => "Pré-alarme (délai d'entrée)".to_string(),
                other       => other.to_string(),
            };
            let qui = event
                .and_then(|e| e.get("accessCode"))
                .and_then(|a| a.get("nameCustom"))
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "Inconnu — détection automatique par capteur (aucun code utilisé)".to_string());
            let ou = if zones.is_empty() {
                "toutes zones".to_string()
            } else {
                format!("zone(s) {:?}", zones)
            };
            let quand = event
                .and_then(|e| e.get("date"))
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
            let comment = event
                .and_then(|e| e.get("product"))
                .and_then(|p| p.get("nameCustom").or_else(|| p.get("nameStd")).or_else(|| p.get("typeLong")))
                .and_then(|s| s.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| "Inconnu — produit déclencheur non identifié par Tydom".to_string());
            let combien = format!("{} zone(s) concernée(s)", zones.len().max(1));
            // Read pre-arm context straight from the FSM — the single source of
            // truth for alarm state (avoids the legacy alarm_triggered_info store).
            let pre_arm_ha: Option<&'static str> = {
                let guard = fsm_state.lock().await;
                match &*guard {
                    AlarmFsmState::Triggered { pre_arm } => pre_arm.as_deref().map(|s| s.ha_state()),
                    // preAlarm leaves FSM in Pending — unwrap to the real armed state.
                    AlarmFsmState::Pending { pre_arm }   => Some(pre_arm.ha_state()),
                    _ => None,
                }
            };
            let pourquoi = match pre_arm_ha {
                Some("armed_away") => "alarme armée en mode absence (totale) au moment du déclenchement".to_string(),
                Some("armed_home") => "alarme armée en mode présence (zones jour) au moment du déclenchement".to_string(),
                Some("armed_night") => "alarme armée en mode nuit (zones) au moment du déclenchement".to_string(),
                Some(other)        => format!("alarme dans l'état '{}' au moment du déclenchement", other),
                None               => "alarme désarmée au moment du déclenchement".to_string(),
            };

            let description = format!(
                "QQOQCCP déclenchement — Quoi: {} | Qui: {} | Où: {} | Quand: {} | Comment: {} | Combien: {} | Pourquoi: {}",
                quoi, qui, ou, quand, comment, combien, pourquoi
            );
            let extra = serde_json::json!({
                "device_id": device_id,
                "endpoint_id": endpoint_id,
                "qqoqccp": {
                    "quoi": quoi, "qui": qui, "ou": ou, "quand": quand,
                    "comment": comment, "combien": combien, "pourquoi": pourquoi,
                },
                "raw_histo_event": event,
            });

            bridge.alarm_audit.append("histo", "qqoqccp_trigger", &description, extra.clone());
            mqtt_publisher.publish_event("alarm_event", "histo", &description, extra).await;
            info!("QQOQCCP[{}:{}]: {}", device_id, endpoint_id, description);
        });
    }

}

#[cfg(test)]
mod tests {
    #[test]
    fn alarm_intrusion_is_an_intrusion_with_its_detector_and_zone() {
        assert_eq!(AlarmWorkarounds::canonical_event_name("alarmIntrusion"), "intrusion");
        assert_eq!(AlarmWorkarounds::canonical_event_name("marcheZone"), "marcheZone");
        let frame = serde_json::json!({"event": {"date": "2024-01-01T00:00:00", "name": "alarmIntrusion",
            "product": {"nameCustom": "DMB0A0A0", "typeLong": "DMB", "typeShort": "DMB"},
            "zones": [{"id": 0, "nameCustom": "Zone A"}]}});
        let j: serde_json::Value = serde_json::from_str(
            &AlarmWorkarounds::build_trigger_event_json("intrusion", &frame)).unwrap();
        assert_eq!(j["event"], "intrusion");
        assert_eq!(j["zones"], serde_json::json!([1]));
        assert_eq!(j["zone_names"], serde_json::json!(["Zone A"]));
        assert_eq!(j["detector"], "DMB DMB0A0A0");
    }

    #[test]
    fn panel_history_writes_each_entry_once_oldest_first() {
        let newer = serde_json::json!({"event": {"name": "marcheTotale", "date": "2026-12-02T07:54:16", "zones": []}, "index": 0, "step": 0});
        let older = serde_json::json!({"event": {"name": "refusMiseEnMarche", "date": "2026-12-01T23:18:09", "zones": [{"id": 0}]}, "index": 1, "step": 1});
        let empty = serde_json::json!({"index": 0, "nbElemTot": 0, "step": 0});
        let mut seen = std::collections::HashSet::new();
        let lines = super::AlarmWorkarounds::new_history_lines(&[newer.clone(), older.clone(), empty], &mut seen, "t", "test");
        assert_eq!(lines.len(), 2);
        assert!(lines[0].0.contains("refusMiseEnMarche") && lines[0].0.contains("2026-12-01T23:18:09"));
        assert!(lines[1].0.contains("marcheTotale"));
        // The same events at another position in a later read: nothing new.
        let moved = serde_json::json!({"event": {"name": "marcheTotale", "date": "2026-12-02T07:54:16", "zones": []}, "index": 1, "step": 1});
        assert!(super::AlarmWorkarounds::new_history_lines(&[moved, older], &mut seen, "t", "test").is_empty());
    }

    use super::*;

    #[test]
    fn test_alarm_state_to_cmd() {
        assert_eq!(AlarmState::Disarmed.to_tydom_cmd(), "OFF");
        assert_eq!(AlarmState::ArmedAway.to_tydom_cmd(), "ON");
        assert_eq!(AlarmState::ArmedHome.to_tydom_cmd(), "ON");
        assert_eq!(AlarmState::ArmedNight.to_tydom_cmd(), "ON");
    }

    #[test]
    fn test_alarm_state_to_forced_cmd() {
        assert_eq!(AlarmState::ArmedAway.to_tydom_cmd_forced(), "FORCED_ON");
        assert_eq!(AlarmState::ArmedHome.to_tydom_cmd_forced(), "FORCED_ON");
        assert_eq!(AlarmState::ArmedNight.to_tydom_cmd_forced(), "FORCED_ON");
        assert_eq!(AlarmState::Disarmed.to_tydom_cmd_forced(), "OFF");
        assert_eq!(AlarmState::Triggered.to_tydom_cmd_forced(), "PANIC");
    }

    /// An arm order given from HA must be obeyed, so forced
    /// arming is on unless ALARM_FORCE_ARM=0 says otherwise.
    #[test]
    fn test_force_arm_on_by_default() {
        std::env::remove_var("ALARM_FORCE_ARM");
        let cfg: crate::bridge::config::AlarmConfig =
            serde_json::from_value(serde_json::json!({ "name": "A", "pin": "0" })).unwrap();
        assert!(cfg.force_arm);
    }

    #[test]
    fn test_alarm_state_is_armed() {
        assert!(!AlarmState::Disarmed.is_armed());
        assert!(AlarmState::ArmedAway.is_armed());
        assert!(AlarmState::ArmedHome.is_armed());
        assert!(AlarmState::ArmedNight.is_armed());
        assert!(!AlarmState::Triggered.is_armed());
    }

    #[test]
    fn test_triggered_maps_to_panic_cmd() {
        // execute_panic sends alarmCmd=PANIC — verify the mapping is clean
        assert_eq!(AlarmState::Triggered.to_tydom_cmd(), "PANIC");
        assert!(!AlarmState::Triggered.is_armed());
    }

    /// A refusal is answered once, only for an arm order, only while recent.
    #[tokio::test]
    async fn test_recent_arm_order_is_taken_once() {
        let a = make_test_alarm();
        let max = std::time::Duration::from_secs(120);
        assert_eq!(a.take_recent_arm_order(max), None);
        a.record_order(AlarmState::ArmedHome);
        assert_eq!(a.take_recent_arm_order(max), Some(AlarmState::ArmedHome));
        assert_eq!(a.take_recent_arm_order(max), None, "a second refusal must not force again");
    }

    #[tokio::test]
    async fn test_disarm_order_forgets_arm_order() {
        let a = make_test_alarm();
        a.record_order(AlarmState::ArmedAway);
        a.record_order(AlarmState::Disarmed);
        assert_eq!(a.take_recent_arm_order(std::time::Duration::from_secs(120)), None);
    }

    #[tokio::test]
    async fn test_stale_arm_order_is_not_forced() {
        let a = make_test_alarm();
        a.record_order(AlarmState::ArmedNight);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(a.take_recent_arm_order(std::time::Duration::from_millis(5)), None);
    }

    fn make_test_alarm() -> AlarmWorkarounds {
        use crate::bridge::config::{AlarmBridgeMode, AlarmConfig, TydomClientConfig, WatchdogConfig};
        use crate::bridge::Bridge;

        let alarm_config = AlarmConfig {
            name: "Alarme".to_string(),
            pin: "000000".to_string(),
            bridge_mode: AlarmBridgeMode::Proxy,
            zones_home: Some(vec![1]),
            zones_night: Some(vec![1, 2]),
            zones_away: Some(vec![]),
            auto_acknowledge: true,
            force_arm: true,
            force_arm_always: false,
            maintenance_code: String::new(),
            exposed_states: vec!["home".into(), "away".into(), "night".into(), "disarmed".into()],
        };
        let bridge = Arc::new(Bridge::new(alarm_config.clone(), WatchdogConfig::default()));
        let tydom_cfg = TydomClientConfig {
            mac: "001A2B3C4D5E".to_string(),
            password: "secret".to_string(),
            host: "127.0.0.1".to_string(),
            user_agent: "tydombridge-test".to_string(),
            local_ip: None,
            keep_alive_interval: 30,
            request_timeout: 5,
            reconnect_max_attempts: 0,
        };
        let activity = Arc::new(crate::activity_log::ActivityLog::new(
            std::env::temp_dir().join("tydom_alarm_mod_test_activity.json"),
        ));
        let tydom = Arc::new(TydomApi::new(tydom_cfg, activity));
        AlarmWorkarounds::new(bridge, tydom, alarm_config)
    }

    #[tokio::test]
    async fn raw_event_history_records_in_order() {
        let alarm = make_test_alarm();
        alarm.record_raw_event("alarmMode", &serde_json::json!("ON"));
        alarm.record_raw_event("alarmState", &serde_json::json!("OFF"));
        let history = alarm.raw_event_history_json();
        let arr = history.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["name"], "alarmMode");
        assert_eq!(arr[1]["name"], "alarmState");
    }

    #[tokio::test]
    async fn raw_event_history_caps_at_20_dropping_oldest() {
        let alarm = make_test_alarm();
        for i in 0..25 {
            alarm.record_raw_event("attr", &serde_json::json!(i));
        }
        let history = alarm.raw_event_history_json();
        let arr = history.as_array().unwrap();
        assert_eq!(arr.len(), 20, "must cap at RAW_EVENT_HISTORY_CAP, never grow unbounded");
        // Oldest 5 (values 0..5) dropped — first entry should be value 5.
        assert_eq!(arr[0]["value"], "5");
        assert_eq!(arr[19]["value"], "24");
    }

    #[tokio::test]
    async fn raw_event_history_truncates_oversized_values() {
        let alarm = make_test_alarm();
        let huge = "x".repeat(1000);
        alarm.record_raw_event("attr", &serde_json::json!(huge));
        let history = alarm.raw_event_history_json();
        let stored = history.as_array().unwrap()[0]["value"].as_str().unwrap();
        assert!(stored.len() < 300, "must truncate oversized values, got {} chars", stored.len());
    }

    #[tokio::test]
    async fn raw_event_history_truncation_never_panics_on_multibyte_boundary() {
        // Regression test for the exact bug found by code review 2026-07-11:
        // String::truncate(200) panics if byte 200 lands mid-character. Build a
        // string engineered so a naive fixed-offset truncation would land inside
        // a multi-byte accented character around that boundary — French zone/
        // product labels from cdata:label (e.g. "Entrée", "Séjour") are exactly
        // this shape. Must not panic, and must still produce valid UTF-8.
        let alarm = make_test_alarm();
        let padding = "a".repeat(199);
        let label = format!("{}éééééééééé", padding); // byte 199 is 'a', byte 200 is mid-'é'
        alarm.record_raw_event("cdata:label", &serde_json::json!(label));
        let history = alarm.raw_event_history_json();
        let stored = history.as_array().unwrap()[0]["value"].as_str().unwrap();
        // Reaching this line at all (no panic) is the actual regression check.
        assert!(stored.ends_with('…'), "truncation marker must be present — got {:?}", stored);
    }

    // ── Who armed / disarmed (spontaneous cdata:eventAlarm) ─────────────────
    // Same priority as hass-deltadore-tydom-component PR 419 (v0.31).

    #[test]
    fn actor_prefers_named_access_code_over_product() {
        let v = serde_json::json!({"event": {"name": "arret",
            "accessCode": {"nameCustom": "Alice"},
            "product": {"nameCustom": "TYDOM application"}}});
        assert_eq!(AlarmWorkarounds::alarm_actor_from_event(&v).as_deref(), Some("Alice"));
    }

    #[test]
    fn actor_falls_back_to_named_product() {
        let v = serde_json::json!({"event": {"name": "marcheTotale",
            "accessCode": {"nameCustom": "  "},
            "product": {"nameCustom": "Télécommande entrée", "typeLong": "TL 2000"}}});
        assert_eq!(AlarmWorkarounds::alarm_actor_from_event(&v).as_deref(), Some("Télécommande entrée"));
    }

    #[test]
    fn actor_uses_standard_name_with_number_then_type() {
        let v = serde_json::json!({"event": {"name": "arret",
            "product": {"nameStd": "BADGE", "number": 2}}});
        assert_eq!(AlarmWorkarounds::alarm_actor_from_event(&v).as_deref(), Some("BADGE 2"));
        let v = serde_json::json!({"event": {"name": "arret", "product": {"typeLong": "TL 2000"}}});
        assert_eq!(AlarmWorkarounds::alarm_actor_from_event(&v).as_deref(), Some("TL 2000"));
    }

    #[test]
    fn actor_none_when_event_names_nobody() {
        let v = serde_json::json!({"event": {"name": "arret"}});
        assert_eq!(AlarmWorkarounds::alarm_actor_from_event(&v), None);
        assert_eq!(AlarmWorkarounds::alarm_actor_from_event(&serde_json::json!({})), None);
    }

    #[test]
    fn current_defects_name_the_product() {
        let entries = vec![serde_json::json!({"defects": ["pile"], "index": 4, "nbElemTot": 1,
            "product": {"nameCustom": "DMB0001", "typeLong": "DMB", "typeShort": "DMB"}, "step": 0})];
        let s = AlarmWorkarounds::describe_open_issues(&entries, |z| format!("zone {}", z));
        assert_eq!(s, vec!["Pile faible : DMB0001.".to_string()]);
    }

    /// The panel armed (or entered exit delay): these pushes count as "left disarmed".
    #[test]
    fn test_arming_inputs_are_observations() {
        for seen in [
            AlarmInput::CdataArmedFull,
            AlarmInput::CdataArmedZone { mode: ZoneMode::Night },
            AlarmInput::PushAlarmMode { raw: "ON".to_string() },
            AlarmInput::PushAlarmState { raw: "DELAYED".to_string() },
        ] {
            assert!(AlarmWorkarounds::input_shows_panel_armed(&seen), "{:?}", seen);
        }
    }

    /// A new arm order forgets what was seen for the previous one.
    #[tokio::test]
    async fn test_new_order_resets_panel_observation() {
        let a = make_test_alarm();
        a.record_order(AlarmState::ArmedAway);
        a.panel_left_disarmed.store(true, std::sync::atomic::Ordering::SeqCst);
        a.record_order(AlarmState::ArmedAway);
        assert!(!a.panel_left_disarmed());
    }

    /// Disarm orders, commands and "OFF" pushes are not observations of arming.
    #[test]
    fn test_inputs_that_do_not_show_arming() {
        for input in [
            AlarmInput::CdataDisarmed,
            AlarmInput::PushAlarmMode { raw: "OFF".to_string() },
            AlarmInput::PushAlarmMode { raw: "MAINTENANCE".to_string() },
            AlarmInput::PushAlarmState { raw: "OFF".to_string() },
            AlarmInput::CommandArm { target: ArmTarget::Away },
            AlarmInput::CommandDisarm,
        ] {
            assert!(!AlarmWorkarounds::input_shows_panel_armed(&input), "{:?}", input);
        }
    }

    #[test]
    fn test_defect_message_battery() {
        let mut m = crate::mqtt::alarm::MqttAlarm::new(1, 2, "Alarme".to_string());
        assert_eq!(AlarmWorkarounds::defect_message(&m), None);
        m.syst_battery_defect = Some(true);
        assert_eq!(
            AlarmWorkarounds::defect_message(&m).as_deref(),
            Some("Un détecteur d'alarme a une pile faible.")
        );
        m.syst_open_issue = Some(true);
        assert_eq!(
            AlarmWorkarounds::defect_message(&m).as_deref(),
            Some("Un détecteur d'alarme a une pile faible. Une ouverture surveillée par l'alarme est restée ouverte.")
        );
    }

    #[tokio::test]
    async fn test_defect_message_published_only_on_change() {
        let a = make_test_alarm();
        let msg = Some("Un détecteur d'alarme a une pile faible.".to_string());
        assert!(a.defect_message_changed(&msg));
        assert!(!a.defect_message_changed(&msg));
        assert!(a.defect_message_changed(&None));
    }

    #[test]
    fn test_describe_open_issues_battery_with_zone() {
        let entries = vec![serde_json::json!({
            "step": 0, "nbElemTot": 1, "index": 0,
            "event": {"name": "defautPile", "zones": [1],
                      "product": {"nameCustom": "DMB0A0A0", "typeLong": "DMB", "number": "3"}}
        })];
        let out = AlarmWorkarounds::describe_open_issues(&entries, |z| format!("zone {}", z));
        assert_eq!(out, vec!["Pile faible : DMB0A0A0, zone 1.".to_string()]);
    }

    #[test]
    fn test_describe_open_issues_skips_entries_without_product() {
        let entries = vec![serde_json::json!({"event": {"name": "defautPile"}}), serde_json::json!({})];
        assert!(AlarmWorkarounds::describe_open_issues(&entries, |z| z.to_string()).is_empty());
    }

    #[test]
    fn test_describe_open_issues_fallbacks_and_dedup() {
        let e = serde_json::json!({"event": {"name": "battDefect",
                  "product": {"nameStd": "Détecteur 1"}}});
        let out = AlarmWorkarounds::describe_open_issues(&[e.clone(), e], |z| z.to_string());
        assert_eq!(out, vec!["Pile faible : Détecteur 1.".to_string()]);
    }

    #[test]
    fn test_extract_cdata_values_all() {
        let body = Some(serde_json::json!([{"endpoints": [{"cdata": [
            {"name": "histo", "values": {"index": 0}},
            {"name": "histo", "values": {"index": 1}}]}]}]));
        let v = crate::tydom::TydomApi::extract_cdata_values_all(&body);
        assert_eq!(v.len(), 2);
    }

    #[tokio::test]
    async fn test_push_histo_collects_entries() {
        let a = make_test_alarm();
        a.push_histo(&serde_json::json!({"index": 0, "event": {"name": "x"}}));
        a.push_histo(&serde_json::json!([{"index": 1}, {"index": 2}]));
        assert_eq!(a.histo_entries.lock().unwrap().len(), 3);
    }
}
