//! MQTT command router: HA → Tydom command dispatch.
//!
//! `handle_mqtt_command()` receives every MQTT command published by HA and routes
//! it to the appropriate Tydom API call.  `PendingCommand` tracks commands that
//! failed mid-flight (transport error) so they can be retried after reconnect.

use crate::alarm::AlarmWorkarounds;
use crate::bridge::{AlarmState, Bridge};
use crate::mqtt::MqttPublisher;
use crate::mqtt::publisher::MqttCommand;
use log::{debug, info, warn};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;

use super::client::TydomApi;

// ── Pending command (retry after reconnect) ────────────────────────────────

/// A command that failed and must be retried after Tydom reconnection.
/// Has a TTL of 60s — if reconnection takes too long, the command is dropped (stale).
/// `pub(crate)` (not `pub(super)`): shared with `alarm::executor`, which stores/reads
/// `PendingCommandKind::Alarm` entries — the executor lives in a different parent
/// module (`alarm`, not `tydom`), so `pub(super)` wouldn't reach it.
#[derive(Debug, Clone)]
pub(crate) struct PendingCommand {
    pub(crate) kind: PendingCommandKind,
    pub(crate) queued_at: std::time::Instant,
}

#[derive(Debug, Clone)]
pub(crate) enum PendingCommandKind {
    Cover { device_id: u64, endpoint_id: u64, position: u32 },
    /// `gen` is the value of `alarm_cmd_gen` at the time this command was stored.
    /// Any subsequent alarm command (ARM or DISARM) will increment the counter,
    /// making the stored gen stale. The retry path checks for staleness and discards
    /// this command if a newer one has been issued — preventing spurious re-arms
    /// after a successful DISARM.
    Alarm { device_id: u64, endpoint_id: u64, target_state: AlarmState, gen: u64 },
}

impl PendingCommand {
    pub(crate) fn is_expired(&self) -> bool {
        self.queued_at.elapsed() > Duration::from_secs(60)
    }
}

/// Returns true when the system uptime is at least `min_secs` seconds.
/// Used as a safety guard to refuse reboot/kill commands immediately after startup,
/// which is the primary vector for reboot loops (retained MQTT + fast restart).
fn reboot_guard_ok(min_secs: u64) -> bool {
    let uptime = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next().and_then(|v| v.parse::<f64>().ok()))
        .unwrap_or(0.0) as u64;
    if uptime < min_secs {
        warn!("reboot_guard: uptime={}s < required {}s", uptime, min_secs);
        return false;
    }
    true
}

/// Current known position of a cover, if `device_id`/`endpoint_id` is one.
/// Used by the cover watchdog ([`super::cover_watch`]) to tell "already at
/// target" apart from "needs to move".
async fn cover_name(bridge: &Bridge, device_id: u64, endpoint_id: u64) -> String {
    match bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await {
        Some(crate::mqtt::MqttDevice::Cover(c)) => c.name.clone(),
        _ => String::new(),
    }
}

async fn cover_known_position(bridge: &Bridge, device_id: u64, endpoint_id: u64) -> Option<u32> {
    match bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await {
        Some(crate::mqtt::MqttDevice::Cover(c)) => c.position,
        _ => None,
    }
}

/// Route an incoming MQTT command to the appropriate Tydom API call.
/// Topic format: category/topic_prefix/mqtt_id/action
/// mqtt_id format: device_id_endpoint_id (same as tydom2mqtt)
#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_mqtt_command(
    tydom: Arc<TydomApi>,
    bridge: Arc<Bridge>,
    alarm: &Arc<AlarmWorkarounds>,
    mqtt_publisher: Arc<MqttPublisher>,
    topic_prefix: &str,
    pending_command: &Arc<Mutex<Option<PendingCommand>>>,
    reconnect_notify: &Arc<tokio::sync::Notify>,
    cmd_debounce: &Arc<Mutex<HashMap<String, (String, std::time::Instant)>>>,
    cmd: &MqttCommand,
) {
    let topic = &cmd.topic;
    let payload = cmd.payload.trim();

    debug!("MQTT command: {} = {}", topic, payload);

    // Smoke detector reports (zigbee2mqtt) feed the fire reflex, law S1 bis.
    if bridge.fire.on_mqtt(topic, payload, cmd.retain) {
        return;
    }

    // Metadata-driven entities (crate::meta): topic_prefix/meta/{dev}_{ep}/{key}/set
    if crate::meta::handle_command(&tydom, &bridge, topic_prefix, topic, payload, cmd.retain).await {
        return;
    }

    // Trigger on-demand refresh_all: topic_prefix/bridge/refresh/set
    // Retained messages are ignored — prevents refresh storm on broker reconnect.
    if topic == &format!("{}/bridge/refresh/set", topic_prefix) {
        if cmd.retain {
            return;
        }
        info!("MQTT refresh command received — triggering refresh_all");
        bridge.refresh_devices_tx.notify_one();
        return;
    }

    // Check for kill command: topic_prefix/bridge/kill/set
    if topic == &format!("{}/bridge/kill/set", topic_prefix) {
        if cmd.retain {
            warn!("MQTT kill command ignored — retained message (safety guard, prevents restart loop)");
            return;
        }
        if !reboot_guard_ok(120) {
            warn!("MQTT kill command ignored — uptime < 2 min (safety guard)");
            return;
        }
        warn!("MQTT kill command received — bridge will exit (run.sh will restart)");
        bridge.log_activity("warn", "system",
            "Reboot TydomBridge demandé via MQTT button").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        std::process::exit(0);
    }

    // Parse topic: prefix/category/mqtt_id/action
    let parts: Vec<&str> = topic.split('/').collect();
    if parts.len() < 4 {
        return;
    }

    let category = parts[1];
    let mqtt_id = parts[2]; // "device_id_endpoint_id"
    let action = parts[3];

    // Scene/group activation: topic_prefix/scene/scene_{id}/set
    // Handled before the generic device_id/endpoint_id parsing below — a scene has
    // no (device_id, endpoint_id) pair, only `mqtt_id = "scene_{scenario_id}"`
    // (see MqttScene::new), which the generic `split('_')` parser below cannot
    // make sense of (it would parse "scene" as device_id 0 and bail out).
    if category == "scene" && action == "set" {
        if cmd.retain {
            // A retained scene activation would re-fire on every MQTT reconnect.
            warn!("Scene activation ignored — retained message (topic={})", topic);
            return;
        }
        if let Some(id_str) = mqtt_id.strip_prefix("scene_") {
            if let Ok(scenario_id) = id_str.parse::<u64>() {
                bridge.log_activity("info", "mqtt",
                    &format!("Scénario {} activé (depuis HA/MQTT)", scenario_id)).await;
                if let Err(e) = tydom.activate_scenario(scenario_id).await {
                    warn!("Scene[{}]: activation failed: {}", scenario_id, e);
                }
            }
        }
        return;
    }

    // Parse device_id and endpoint_id from mqtt_id (format: device_id_endpoint_id)
    let ids: Vec<&str> = mqtt_id.split('_').collect();
    if ids.len() < 2 {
        return;
    }
    let device_id: u64 = ids[0].parse().unwrap_or(0);
    let endpoint_id: u64 = ids[1].parse().unwrap_or(0);

    if device_id == 0 {
        return;
    }

    // S1 bis guard: while a detector reports smoke, no command may close a cover,
    // whoever sends it (HA, a person, an automation).
    if category == "cover" && bridge.fire.blocks_closing() && crate::fire::is_closing_command(action, payload) {
        warn!("Cover {}: '{}={}' REFUSED — smoke reported (law S1 bis)", mqtt_id, action, payload);
        bridge.log_activity("warn", "fire",
            &format!("Fermeture du volet {} refusée : fumée signalée (S1 bis)", mqtt_id)).await;
        return;
    }

    match (category, action) {
        ("cover", "set_positionCmd") => {
            // Payload: "UP", "DOWN", "STOP"
            // Let the radio settle after an alarm exchange (orders were dropped).
            alarm.wait_radio_quiet().await;
            // Quieter full moves (COVER_SLOW), never while there is smoke.
            let sent_cmd = if bridge.fire.blocks_closing() {
                payload
            } else {
                super::cover_speed::config().command(&cover_name(&bridge, device_id, endpoint_id).await, payload)
            };
            bridge.log_activity("info", "mqtt",
                &format!("Volet {}_{} → {} (depuis HA/MQTT)", device_id, endpoint_id, sent_cmd)).await;
            match tydom
                .set_data(device_id, endpoint_id, "positionCmd", serde_json::json!(sent_cmd))
                .await
            {
                Ok(_) => {
                    // UP/DOWN have a clear target position to confirm against;
                    // STOP does not (the cover is meant to stay wherever it was),
                    // so it is not watched by the cover watchdog.
                    let target = match payload {
                        "UP" => Some(100u32),
                        "DOWN" => Some(0u32),
                        _ => None,
                    };
                    if let Some(target) = target {
                        let known_position = cover_known_position(&bridge, device_id, endpoint_id).await;
                        super::cover_watch::record_order(&bridge, device_id, endpoint_id, target, known_position).await;
                    }
                }
                Err(e) => {
                    warn!("Cover[{}]: positionCmd={} failed: {} — triggering reconnect", device_id, payload, e);
                    reconnect_notify.notify_one();
                }
            }
        }
        ("cover", "set_position") => {
            // Payload: 0-100 integer
            if let Ok(pos) = payload.parse::<u32>() {
                // Debounce: drop identical position within 2s (HA may fire twice on slider release)
                {
                    let debounce_key = format!("{}/set_position", mqtt_id);
                    let now = std::time::Instant::now();
                    let mut map = cmd_debounce.lock().await;
                    // Evict stale entries to keep the map bounded (fixed device set in practice,
                    // but topics come from untrusted MQTT wildcard subscriptions).
                    map.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(10));
                    if let Some((last_payload, last_time)) = map.get(&debounce_key) {
                        if last_payload == payload && now.duration_since(*last_time) < Duration::from_secs(2) {
                            debug!("Debounce: cover/{}/set_position={} ignored (duplicate within 2s)", mqtt_id, pos);
                            return;
                        }
                    }
                    map.insert(debounce_key, (payload.to_string(), now));
                }
                bridge.log_activity("info", "mqtt",
                    &format!("Volet {}_{} → position {} (depuis HA/MQTT)", device_id, endpoint_id, pos)).await;
                alarm.wait_radio_quiet().await;
                let known_position = cover_known_position(&bridge, device_id, endpoint_id).await;
                // A full move asked as a position goes slow too (COVER_SLOW).
                let slow = if bridge.fire.blocks_closing() {
                    None
                } else {
                    super::cover_speed::config().position_as_command(&cover_name(&bridge, device_id, endpoint_id).await, pos)
                };
                let sent = match slow {
                    Some(cmd) => tydom.set_data(device_id, endpoint_id, "positionCmd", serde_json::json!(cmd)).await,
                    None => tydom.set_data(device_id, endpoint_id, "position", serde_json::json!(pos)).await,
                };
                match sent {
                    Ok(_) => {
                        super::cover_watch::record_order(&bridge, device_id, endpoint_id, pos, known_position).await;
                    }
                    Err(e) => {
                        warn!("Cover set_position failed: {}, storing pending command", e);
                        // Only overwrite the pending slot if there is no pending alarm command.
                        // An alarm retry is safety-critical; a cover position retry is not.
                        let mut slot = pending_command.lock().await;
                        let is_alarm = matches!(slot.as_ref().map(|p| &p.kind),
                            Some(PendingCommandKind::Alarm { .. }));
                        if !is_alarm {
                            *slot = Some(PendingCommand {
                                kind: PendingCommandKind::Cover { device_id, endpoint_id, position: pos },
                                queued_at: std::time::Instant::now(),
                            });
                        } else {
                            warn!("Cover set_position: pending alarm command takes priority — \
                                   cover retry discarded (reconnect still triggered)");
                        }
                        drop(slot);
                        reconnect_notify.notify_waiters();
                    }
                }
            }
        }
        ("light", "set_levelCmd") => {
            if let Err(e) = tydom
                .set_data(device_id, endpoint_id, "levelCmd", serde_json::json!(payload))
                .await
            {
                warn!("Light[{}]: levelCmd={} failed: {} — triggering reconnect", device_id, payload, e);
                reconnect_notify.notify_one();
            }
        }
        ("light", "set_level") => {
            if let Ok(lvl) = payload.parse::<u32>() {
                if let Err(e) = tydom
                    .set_data(device_id, endpoint_id, "level", serde_json::json!(lvl))
                    .await
                {
                    warn!("Light[{}]: level={} failed: {} — triggering reconnect", device_id, lvl, e);
                    reconnect_notify.notify_one();
                }
            }
        }
        ("alarm_control_panel", "set_alarm_state") => {
            // Payload: "ARM_AWAY", "ARM_HOME", "ARM_NIGHT", "DISARM", "TRIGGER", "ACK"

            // Safety guard: reject retained alarm commands.
            // A retained TRIGGER can replay on every MQTT reconnect → spurious PANIC.
            // A retained ARM can re-arm silently after the user has disarmed.
            if cmd.retain {
                warn!("ALARM COMMAND REJECTED — retained message ignored (payload={}, topic={}). \
                       Safety guard: retained alarm commands must never execute. \
                       Clear the retained message on the broker if needed.", payload, topic);
                return;
            }

            // Debounce: drop identical alarm command within 2s (HA may double-fire on state restore)
            {
                let debounce_key = format!("{}/set_alarm_state", mqtt_id);
                let now = std::time::Instant::now();
                let mut map = cmd_debounce.lock().await;
                map.retain(|_, (_, t)| now.duration_since(*t) < Duration::from_secs(10));
                if let Some((last_payload, last_time)) = map.get(&debounce_key) {
                    if last_payload == payload && now.duration_since(*last_time) < Duration::from_secs(2) {
                        debug!("Debounce: alarm/{}/set_alarm_state={} ignored (duplicate within 2s)", mqtt_id, payload);
                        return;
                    }
                }
                map.insert(debounce_key, (payload.to_string(), now));
            }

            // Audit trail: log ALL alarm commands to syslog + persistent file + MQTT event.
            warn!("ALARM COMMAND: payload={} topic={} retain={}", payload, topic, cmd.retain);
            bridge.log_activity("warn", "mqtt",
                &format!("Alarme {}_{} → {} (MQTT, retain={})", device_id, endpoint_id, payload, cmd.retain)).await;
            // Persistent audit log — durée jours, survit aux reboots
            bridge.alarm_audit.append(
                "mqtt_cmd",
                payload,
                &format!("Commande MQTT alarme: {} (topic={}, retain={})", payload, topic, cmd.retain),
                serde_json::json!({ "payload": payload, "topic": topic, "retain": cmd.retain }),
            );
            // Per-payload description — makes trigger source unambiguous in HA and OpenWrt logs.
            let event_description = match payload {
                "TRIGGER"   => "🚨 Alarme déclenchée MANUELLEMENT via Home Assistant (commande PANIC/TRIGGER)".to_string(),
                "DISARM"    => format!("Alarme désarmée via Home Assistant (retain={})", cmd.retain),
                "ARM_AWAY"  => format!("Armement TOTAL via Home Assistant (retain={})", cmd.retain),
                "ARM_HOME"  => format!("Armement PARTIEL (HOME) via Home Assistant (retain={})", cmd.retain),
                "ARM_NIGHT" => format!("Armement NUIT via Home Assistant (retain={})", cmd.retain),
                "ACK"       => "Acquittement défauts via Home Assistant".to_string(),
                other       => format!("Commande alarme '{}' via Home Assistant (retain={})", other, cmd.retain),
            };
            mqtt_publisher.publish_event(
                "alarm_command",
                "mqtt",
                &event_description,
                serde_json::json!({
                    "payload": payload,
                    "topic": topic,
                    "retain": cmd.retain,
                    "trigger_source": if payload == "TRIGGER" { "home_assistant" } else { "home_assistant_cmd" },
                }),
            ).await;

            let alarm_devices = bridge.get_alarms().await;
            let executor = crate::alarm::executor::AlarmCommandExecutor::new(
                tydom.clone(), bridge.clone(), alarm.clone(), mqtt_publisher.clone(), pending_command.clone(),
            );

            // Pre-init safety: mqtt_store is empty while refresh_devices() is still running.
            // Alarm commands arriving in this window would otherwise be silently dropped.
            // Solution: queue as in-memory PendingCommand + persist to disk — both paths are
            // checked after refresh_devices() completes (mod.rs lines 280-395).
            // TRIGGER and ACK are excluded: fire-and-forget, not safe to replay.
            if alarm_devices.is_empty() {
                if !matches!(payload, "TRIGGER" | "ACK") {
                    let target_state = match payload {
                        "ARM_AWAY"  => AlarmState::ArmedAway,
                        "ARM_HOME"  => AlarmState::ArmedHome,
                        "ARM_NIGHT" => AlarmState::ArmedNight,
                        "DISARM"    => AlarmState::Disarmed,
                        _ => return,
                    };
                    executor.queue_pre_init(device_id, endpoint_id, payload, target_state).await;
                }
                return;
            }

            if let Some(alarm_dev) = alarm_devices.first() {
                let alarm_device_id = alarm_dev.device_id();
                let alarm_endpoint_id = alarm_dev.endpoint_id();

                // Handle TRIGGER (panic) separately — no pending command retry
                if payload == "TRIGGER" {
                    executor.panic(alarm_device_id, alarm_endpoint_id).await;
                    return;
                }

                // Handle ACK (acknowledge defects/events)
                if payload == "ACK" {
                    executor.ack(alarm_device_id, alarm_endpoint_id).await;
                    return;
                }

                let target_state = match payload {
                    "ARM_AWAY"  => AlarmState::ArmedAway,
                    "ARM_HOME"  => AlarmState::ArmedHome,
                    "ARM_NIGHT" => AlarmState::ArmedNight,
                    "DISARM"    => AlarmState::Disarmed,
                    _ => return,
                };

                executor.execute_arm_or_disarm(alarm_device_id, alarm_endpoint_id, target_state).await;
            }
        }
        ("button", "panic") => {
            // MQTT button: tydombridge/button/{alarm_mqtt_id}/panic — manual PANIC trigger
            if cmd.retain {
                warn!("PANIC BUTTON REJECTED — retained message ignored (topic={}). Safety guard.", topic);
                bridge.alarm_audit.append("mqtt_cmd", "PANIC_REJECTED_RETAINED",
                    &format!("Bouton PANIC rejeté — message retained (topic={})", topic),
                    serde_json::json!({ "topic": topic }),
                );
                return;
            }
            let alarm_devices = bridge.get_alarms().await;
            if let Some(alarm_dev) = alarm_devices.first() {
                warn!("ALARM COMMAND: payload=PANIC topic={} retain={}", topic, cmd.retain);
                bridge.log_activity("warn", "mqtt",
                    &format!("PANIC button déclenché (MQTT, retain={})", cmd.retain)).await;
                bridge.alarm_audit.append("mqtt_cmd", "PANIC",
                    &format!("Bouton PANIC MQTT déclenché (topic={})", topic),
                    serde_json::json!({ "topic": topic, "retain": cmd.retain }),
                );
                let executor = crate::alarm::executor::AlarmCommandExecutor::new(
                    tydom.clone(), bridge.clone(), alarm.clone(), mqtt_publisher.clone(), pending_command.clone(),
                );
                executor.panic(alarm_dev.device_id(), alarm_dev.endpoint_id()).await;
            }
        }
        ("button", "ack") => {
            // MQTT button: tydombridge/button/{alarm_mqtt_id}/ack
            if cmd.retain {
                warn!("ACK BUTTON REJECTED — retained message ignored (topic={}). Safety guard.", topic);
                return;
            }
            let alarm_devices = bridge.get_alarms().await;
            if let Some(alarm_dev) = alarm_devices.first() {
                info!("MQTT Button: ACK triggered via {}", mqtt_id);
                let executor = crate::alarm::executor::AlarmCommandExecutor::new(
                    tydom.clone(), bridge.clone(), alarm.clone(), mqtt_publisher.clone(), pending_command.clone(),
                );
                executor.ack(alarm_dev.device_id(), alarm_dev.endpoint_id()).await;
            }
        }
        ("button", "maintenance") | ("button", "maintenance_end") => {
            // Maintenance mode (battery change, product work without tamper alarm):
            // tydombridge/button/{alarm_mqtt_id}/maintenance and …/maintenance_end.
            if cmd.retain {
                warn!("MAINTENANCE BUTTON REJECTED — retained message ignored (topic={})", topic);
                return;
            }
            let alarm_devices = bridge.get_alarms().await;
            if let Some(alarm_dev) = alarm_devices.first() {
                let enter = action == "maintenance";
                warn!("ALARM COMMAND: {} topic={}", if enter { "MAINTENANCE" } else { "MAINTENANCE_END" }, topic);
                bridge.alarm_audit.append("mqtt_cmd", if enter { "MAINTENANCE" } else { "MAINTENANCE_END" },
                    if enter { "Mode maintenance demandé via Home Assistant" } else { "Fin de maintenance demandée via Home Assistant" },
                    serde_json::json!({ "topic": topic }),
                );
                let executor = crate::alarm::executor::AlarmCommandExecutor::new(
                    tydom.clone(), bridge.clone(), alarm.clone(), mqtt_publisher.clone(), pending_command.clone(),
                );
                executor.maintenance(alarm_dev.device_id(), alarm_dev.endpoint_id(), enter).await;
            }
        }
        ("button", "history") => {
            // Read-only: the panel's history, written to alarm_history.log.
            if cmd.retain {
                warn!("HISTORY BUTTON — retained message ignored (topic={})", topic);
                return;
            }
            if let Some(alarm_dev) = bridge.get_alarms().await.first() {
                info!("Alarm: panel history read asked from Home Assistant");
                alarm.spawn_panel_history(alarm_dev.device_id(), alarm_dev.endpoint_id(), "demande depuis Home Assistant", 0);
            }
        }
        // ── Switch / Plug ─────────────────────────────────────────────────────
        ("switch", "set_state") => {
            let cmd_value = match payload {
                "ON" | "1" | "true" => serde_json::json!("ON"),
                _ => serde_json::json!("OFF"),
            };
            bridge.log_activity("info", "mqtt",
                &format!("Switch {}_{} → {} (depuis HA/MQTT)", device_id, endpoint_id, payload)).await;
            if let Err(e) = tydom.set_data(device_id, endpoint_id, "plugCmd", cmd_value).await {
                warn!("Switch[{}]: set_state={} failed: {} — triggering reconnect", device_id, payload, e);
                reconnect_notify.notify_one();
            }
        }
        // ── Door Lock ─────────────────────────────────────────────────────────
        ("lock", "set_state") => {
            let pos = match payload {
                "UNLOCK" | "OPEN" => "OPEN",
                _ => "CLOSE",
            };
            bridge.log_activity("info", "mqtt",
                &format!("Lock {}_{} → {} (depuis HA/MQTT)", device_id, endpoint_id, pos)).await;
            if let Err(e) = tydom.set_data(device_id, endpoint_id, "podPosition", serde_json::json!(pos)).await {
                warn!("Lock[{}]: set_state={} failed: {} — triggering reconnect", device_id, payload, e);
                reconnect_notify.notify_one();
            }
        }
        // ── Thermostat ────────────────────────────────────────────────────────
        ("climate", "set_temperature") => {
            if let Ok(temp) = payload.parse::<f64>() {
                bridge.log_activity("info", "mqtt",
                    &format!("Thermostat {}_{} → setpoint {:.1}°C (depuis HA/MQTT)", device_id, endpoint_id, temp)).await;
                if let Err(e) = tydom.set_data(device_id, endpoint_id, "setpoint", serde_json::json!(temp)).await {
                    warn!("Thermostat[{}]: set_temperature={} failed: {} — triggering reconnect", device_id, temp, e);
                    reconnect_notify.notify_one();
                }
            }
        }
        ("climate", "set_mode") => {
            let tydom_mode = match payload {
                "off" => "STOP",
                "auto" => "ANTI_FROST",
                _ => "NORMAL",
            };
            bridge.log_activity("info", "mqtt",
                &format!("Thermostat {}_{} → hvacMode {} (depuis HA/MQTT)", device_id, endpoint_id, tydom_mode)).await;
            if let Err(e) = tydom.set_data(device_id, endpoint_id, "hvacMode", serde_json::json!(tydom_mode)).await {
                warn!("Thermostat[{}]: set_mode={} failed: {} — triggering reconnect", device_id, tydom_mode, e);
                reconnect_notify.notify_one();
            }
        }
        ("climate", "set_preset_mode") => {
            bridge.log_activity("info", "mqtt",
                &format!("Thermostat {}_{} → thermicLevel {} (depuis HA/MQTT)", device_id, endpoint_id, payload)).await;
            if let Err(e) = tydom.set_data(device_id, endpoint_id, "thermicLevel", serde_json::json!(payload)).await {
                warn!("Thermostat[{}]: set_preset_mode={} failed: {} — triggering reconnect", device_id, payload, e);
                reconnect_notify.notify_one();
            }
        }
        _ => {
            debug!("Unknown MQTT command topic: {}", topic);
        }
    }
}
