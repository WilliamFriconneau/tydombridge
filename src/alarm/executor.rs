//! Alarm command executor — arm/disarm/panic/ack dispatch.
//!
//! An arm or disarm order is handed to `AlarmWorkarounds::run_transition`
//! (see `alarm/transition.rs`): a planned sequence of commands, each one waiting
//! for the gateway's ACK / DENIED, with forced arming when the panel refuses.

use crate::alarm::AlarmWorkarounds;
use crate::alarm::transition::Outcome;
use crate::bridge::{AlarmState, Bridge};
use crate::mqtt::MqttPublisher;
use crate::tydom::TydomApi;
use log::{info, warn};
use std::sync::Arc;
use tokio::sync::Mutex;

use crate::tydom::command_router::{PendingCommand, PendingCommandKind};

pub(crate) struct AlarmCommandExecutor {
    #[allow(dead_code)]
    pub(crate) tydom: Arc<TydomApi>,
    pub(crate) bridge: Arc<Bridge>,
    pub(crate) alarm: Arc<AlarmWorkarounds>,
    pub(crate) mqtt_publisher: Arc<MqttPublisher>,
    pub(crate) pending_command: Arc<Mutex<Option<PendingCommand>>>,
}

impl AlarmCommandExecutor {
    /// Single constructor — `command_router.rs` built this struct literal from
    /// scratch at 3 separate call sites (found by code review 2026-07-11); any
    /// future field added here had to be replicated by hand at each one, with no
    /// compiler help if a site was missed. One constructor removes that drift risk.
    pub(crate) fn new(
        tydom: Arc<TydomApi>,
        bridge: Arc<Bridge>,
        alarm: Arc<AlarmWorkarounds>,
        mqtt_publisher: Arc<MqttPublisher>,
        pending_command: Arc<Mutex<Option<PendingCommand>>>,
    ) -> Self {
        Self { tydom, bridge, alarm, mqtt_publisher, pending_command }
    }

    /// PANIC — no optimistic state, no pending-command retry (fire-and-forget:
    /// Tydom push events, not this call, are authoritative for the resulting state).
    pub(crate) async fn panic(&self, device_id: u64, endpoint_id: u64) {
        let _ = self.alarm.execute_panic(device_id, endpoint_id).await;
    }

    /// ACK — acknowledge defects/events. Same fire-and-forget shape as PANIC.
    pub(crate) async fn ack(&self, device_id: u64, endpoint_id: u64) {
        self.alarm.auto_acknowledge_defects(device_id, endpoint_id).await;
    }

    /// Pre-init safety path: `mqtt_store` is still empty while `refresh_devices()` is
    /// running. Queue the command (in-memory always; ARM additionally persisted to
    /// disk so it survives a crash before init completes) — both paths are drained
    /// after `refresh_devices()` finishes (see `tydom/mod.rs`). Caller has already
    /// excluded TRIGGER/ACK (not safe to replay) and resolved `target_state`/`payload`.
    pub(crate) async fn queue_pre_init(
        &self,
        device_id: u64,
        endpoint_id: u64,
        payload: &str,
        target_state: AlarmState,
    ) {
        warn!(
            "Alarm[{}:{}]: command {} received before store ready — queuing for post-init retry",
            device_id, endpoint_id, payload
        );
        // DISARM is not written to disk: if the bridge crashes before disarming, the
        // alarm stays armed (safe failure mode). The file-queue parser doesn't handle
        // "DISARM" anyway (ARM_* only).
        if target_state != AlarmState::Disarmed {
            crate::alarm::command_queue::write(crate::alarm::command_queue::PersistedKind::AlarmArm {
                target: payload.to_string(),
                device_id,
                endpoint_id,
            });
        }
        let pending_gen = self.alarm.next_cmd_gen();
        *self.pending_command.lock().await = Some(PendingCommand {
            kind: PendingCommandKind::Alarm { device_id, endpoint_id, target_state, gen: pending_gen },
            queued_at: std::time::Instant::now(),
        });
    }

    /// Maintenance mode on (`alarmCmd MAINTENANCE`, as the official app sends it)
    /// or off (`alarmCmd OFF`). Refused while the panel is armed: entering
    /// maintenance switches the alarm off, never silently from a remote press.
    pub(crate) async fn maintenance(&self, device_id: u64, endpoint_id: u64, enter: bool) {
        let now = self.alarm.panel_now(device_id, endpoint_id).await;
        if enter && now.mode != "OFF" && now.mode != "MAINTENANCE" && !now.mode.is_empty() {
            let text = "Mode maintenance refusé : l'alarme est armée, il faut d'abord la désarmer.";
            warn!("Alarm[{}]: {}", device_id, text);
            self.mqtt_publisher.publish_event("maintenance_refused", "bridge", text,
                serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id, "mode": now.mode })).await;
            return;
        }
        // Stops any transition in progress.
        let gen = self.alarm.next_cmd_gen();
        let value = if enter { "MAINTENANCE" } else { "OFF" };
        match self.alarm.send_and_wait(device_id, endpoint_id, "alarmCmd", Some(value), None, gen).await {
            Ok(Some(r)) if r == "ACK" => info!("Alarm[{}]: maintenance {}", device_id, if enter { "on" } else { "off" }),
            Ok(other) => {
                let hint = if enter && other.as_deref() == Some("DENIED") {
                    " Elle demande le code installateur ou un code maître : le mettre dans l'option alarm_maintenance_code."
                } else { "" };
                let text = format!("{} : la centrale a répondu {}.{}",
                    if enter { "Mode maintenance refusé" } else { "Fin de maintenance refusée" },
                    other.as_deref().unwrap_or("rien"), hint);
                warn!("Alarm[{}]: {}", device_id, text);
                self.mqtt_publisher.publish_event("maintenance_refused", "bridge", &text,
                    serde_json::json!({ "device_id": device_id, "endpoint_id": endpoint_id })).await;
            }
            Err(e) => warn!("Alarm[{}]: maintenance order not sent: {}", device_id, e),
        }
        // The pushes update the panel and its availability; ask for them now.
        let _ = self.alarm.refresh_after_order().await;
    }

    /// Arm or disarm: re-publish the current state, register the order, then run
    /// the transition in its own task (a later order, a disarm above all, is never
    /// kept waiting: it bumps the generation and the running task stops).
    pub(crate) async fn execute_arm_or_disarm(
        &self,
        alarm_device_id: u64,
        alarm_endpoint_id: u64,
        target_state: AlarmState,
    ) {
        // Re-publish the current real state to the broker (retained).
        if let Some(dev) = self.bridge.mqtt_store.get_by_tydom_ids(alarm_device_id, alarm_endpoint_id).await {
            let view = if let crate::mqtt::MqttDevice::Alarm(ref a) = dev { Some(self.alarm.alarm_view(a)) } else { None };
            let _ = self.mqtt_publisher.publish_device(&dev, view.as_ref()).await;
        }

        // Remember the order (a later `refusMiseEnMarche` is matched to it).
        self.alarm.record_order(target_state);

        // FSM: register command (no state change until Tydom push confirms).
        let fsm_input = AlarmWorkarounds::classify_alarm_command(target_state);
        self.alarm.apply_fsm_input(fsm_input, alarm_device_id, alarm_endpoint_id, &self.mqtt_publisher).await;

        let gen = self.alarm.next_cmd_gen();
        let alarm = self.alarm.clone();
        let bridge = self.bridge.clone();
        let publisher = self.mqtt_publisher.clone();
        let pending = self.pending_command.clone();
        tokio::spawn(async move {
            let outcome = alarm.run_transition(alarm_device_id, alarm_endpoint_id, target_state, gen, Some(&publisher)).await;
            // Publish the real state now that the transition is over (a "disarmed"
            // held back during arming, if it was real, shows up here).
            if let Some(dev) = bridge.mqtt_store.get_by_tydom_ids(alarm_device_id, alarm_endpoint_id).await {
                let view = if let crate::mqtt::MqttDevice::Alarm(ref a) = dev { Some(alarm.alarm_view(a)) } else { None };
                let _ = publisher.publish_device(&dev, view.as_ref()).await;
            }
            match outcome {
                Outcome::Done { forced } => {
                    info!("Alarm[{}]: {:?} done{}", alarm_device_id, target_state, if forced { " (forced)" } else { "" });
                }
                Outcome::Superseded => info!("Alarm[{}]: {:?} superseded by a newer order", alarm_device_id, target_state),
                Outcome::Failed(why) => {
                    warn!("Alarm[{}]: {:?} failed: {}", alarm_device_id, target_state, why);
                    if target_state.is_armed() {
                        alarm.report_arm_failed(alarm_device_id, alarm_endpoint_id, target_state, &publisher).await;
                    }
                }
                Outcome::NotSent(e) => {
                    // The order never reached the gateway: retried after the reconnect.
                    warn!("Alarm[{}]: {:?} not sent ({}) — retry after reconnect", alarm_device_id, target_state, e);
                    let pending_gen = alarm.next_cmd_gen();
                    *pending.lock().await = Some(PendingCommand {
                        kind: PendingCommandKind::Alarm {
                            device_id: alarm_device_id,
                            endpoint_id: alarm_endpoint_id,
                            target_state,
                            gen: pending_gen,
                        },
                        queued_at: std::time::Instant::now(),
                    });
                    bridge.tydom_reconnect_tx.notify_one();
                }
            }
        });
    }
}
