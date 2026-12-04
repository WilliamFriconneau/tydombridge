//! Tydom push dispatcher: routes incoming device attribute pushes to MqttStore + MQTT.
//!
//! Called for every attribute batch pushed by the Tydom WebSocket pump.
//! Publishes to MQTT exactly once per batch, after all attributes are processed,
//! to avoid spurious intermediate states (e.g. armed_home between two alarm attrs).
//!
//! Alarm HA state is derived from raw Tydom attrs (alarmMode/alarmState/alarmSOS)
//! plus zone-config analysis — no override from FSM or cdata events.

use crate::alarm::AlarmWorkarounds;

use crate::bridge::{Bridge, MqttStore};
use crate::mqtt::{MqttDevice, MqttPublisher};
use log::{debug, info, warn};
use std::sync::Arc;

pub(super) async fn handle_tydom_push(
    dev_id: u64,
    ep_id: u64,
    attrs: Vec<(String, serde_json::Value)>,
    bridge: Arc<Bridge>,
    alarm: Arc<AlarmWorkarounds>,
    mqtt_store: MqttStore,
    mqtt_publisher: Arc<MqttPublisher>,
) {
    bridge.record_tydom_incoming();
    // Is this device an alarm panel? Checked once to avoid per-attr store lookups.
    let is_alarm_device = matches!(
        mqtt_store.get_by_tydom_ids(dev_id, ep_id).await,
        Some(crate::mqtt::MqttDevice::Alarm(_))
    );
    // Process each attribute in the batch; publish ONCE after all attrs are handled.
    // This prevents spurious intermediate states from being published to MQTT.
    let mut needs_publish = false;
    // For alarm devices: track whether any non-zone attr changed this batch.
    // Zone state attrs (zone1State..zone8State) may arrive in separate WebSocket batches
    // when arming via the Tydom app (zone by zone), causing a spurious armed_home publish
    // before all zones are confirmed ON. If ONLY zone states changed, we defer the publish
    // by 50ms so all zone states can settle before we compute the HA panel state.
    // Non-zone attrs (alarmMode, alarmState, cdata events, etc.) are always authoritative
    // and trigger an immediate publish — cancelling any pending deferred task via gen counter.
    let mut has_authoritative_change = !is_alarm_device; // non-alarm: always immediate
    for (name, value) in &attrs {
        let name = name.clone();
        let value = value.clone();

    // ── Diagnostic history: every raw attribute push for this alarm device ────
    // Recorded per-attribute (cheap, in-memory), but published once per BATCH after
    // the loop (see below) — matches this function's own documented rule (top of
    // file) of publishing exactly once per batch; publishing per-attribute here was
    // flagged by code review 2026-07-11 as up to 8x redundant MQTT round trips for
    // a single zone-state batch, and exposed inconsistent intermediate snapshots.
    if is_alarm_device {
        alarm.record_raw_event(&name, &value);
        // Every alarm frame is kept at info and in the audit log, whatever the log
        // level: a beep or a refusal must be explainable afterwards (a NO_ACK on
        // 01/12/2026 was only visible in the in-memory diagnostic history).
        // outTemperature is the only exception: it says nothing about the alarm.
        if name != "outTemperature" {
            info!("Alarm[{}:{}]: panel → {} = {}", dev_id, ep_id, name, value);
            bridge.alarm_audit.append("tydom_raw", &name,
                &format!("Centrale : {} = {}", name, value),
                serde_json::json!({ "device_id": dev_id, "endpoint_id": ep_id, "value": value }));
        }
    }

    // ── Alarm label push (zone names, products) ──────────────────────────────
    // Tydom sends cdata:label as a push AFTER the empty 200 response to GET /cdata?name=label.
    // We capture it here so refresh_devices() can wait on alarm.label_received.
    if name == "cdata:label" && is_alarm_device {
        alarm.load_zone_labels_from_label_response(&value).await;
        alarm.label_received.notify_one();
        continue; // no MqttStore update needed
    }

    // ── Alarm history push (answer to GET /cdata?name=histo, same pattern) ────
    if name == "cdata:histo" && is_alarm_device {
        alarm.push_histo(&value);
        continue;
    }

    // ── A cdata the bridge has no code for: logged in full ────────────────────
    if name.starts_with("cdata:")
        && !matches!(name.as_str(), "cdata:label" | "cdata:histo" | "cdata:eventAlarm"
                                  | "cdata:zoneCmd" | "cdata:alarmCmd" | "cdata:partCmd"
                                  | "cdata:ackEventCmd" | "cdata:authentCmd" | "cdata:irvCmd")
    {
        warn!("UNKNOWN cdata {} from {}:{}: {}", name, dev_id, ep_id, value);
    }

    // ── Gateway's answer to an alarm command (ACK / DENIED / …) ───────────────
    if matches!(name.as_str(), "cdata:zoneCmd" | "cdata:alarmCmd" | "cdata:partCmd"
                             | "cdata:ackEventCmd" | "cdata:authentCmd" | "cdata:irvCmd") {
        let result = value.get("result").and_then(|r| r.as_str()).unwrap_or("");
        info!("Alarm[{}:{}]: {} answered {} (authent={})", dev_id, ep_id, &name[6..],
              if result.is_empty() { "?" } else { result },
              value.get("authent").and_then(|a| a.as_str()).unwrap_or("?"));
        if !result.is_empty() {
            alarm.push_cmd_result(result);
        }
        if !result.is_empty() && result != "ACK" {
            alarm.spawn_panel_history(dev_id, ep_id, "réponse de la centrale autre que ACK", 20);
        }
        continue;
    }

    // ── Alarm cdata events (authoritative state transitions) ──────────────────
    if name == "cdata:eventAlarm" {
        if let Some(event_name) = value.get("event").and_then(|e| e.get("name")).and_then(|n| n.as_str()) {
            let event_name = AlarmWorkarounds::canonical_event_name(event_name);
            // Every panel event: its history is read once things settle.
            alarm.spawn_panel_history(dev_id, ep_id, "événement de la centrale", 20);
            let zones: Vec<u32> = value.get("event")
                .and_then(|e| e.get("zones"))
                .and_then(|z| z.as_array())
                .map(|arr| arr.iter()
                    .filter_map(|z| z.get("id").and_then(|id| id.as_u64()).map(|i| i as u32 + 1))
                    .collect())
                .unwrap_or_default();

            let zone_str = if zones.is_empty() {
                "toutes zones".to_string()
            } else {
                format!("zones {:?}", zones)
            };

            // Who armed / disarmed (read-only, from this same frame). "inconnu"
            // when Tydom names nobody, so a stale name never lingers.
            let actor = matches!(event_name, "arret" | "marcheTotale" | "marcheZone" | "arretZone").then(|| {
                AlarmWorkarounds::alarm_actor_from_event(&value).unwrap_or_else(|| "inconnu".to_string())
            });
            let par = actor.as_deref().map(|a| format!(" par {}", a)).unwrap_or_default();

            // ActivityLog (HTTP debug UI) — not in FSM effects
            match event_name {
                "arret"        => { info!("Alarm[{}:{}]: arret{}", dev_id, ep_id, par);
                                    bridge.log_activity("info", "alarm", &format!("Alarme désarmée{} ({}:{})", par, dev_id, ep_id)).await;
                                    alarm.disarm_confirmed.notify_waiters();
                                    // Clear per-zone triggered sensors on disarm
                                    let triggered = alarm.get_triggered_zones();
                                    if !triggered.is_empty() {
                                        alarm.clear_triggered_zones();
                                        for zone_id in triggered {
                                            let topic = format!("{}/binary_sensor/alarm_zone_{}_triggered/state",
                                                mqtt_publisher.topic_prefix(), zone_id);
                                            let _ = mqtt_publisher.publish_raw(&topic, "OFF").await;
                                        }
                                    } }
                "marcheTotale" => { info!("Alarm[{}:{}]: marcheTotale{}", dev_id, ep_id, par);
                                    bridge.log_activity("info", "alarm", &format!("Alarme armée totale{} ({}:{})", par, dev_id, ep_id)).await; }
                "marcheZone"   => { info!("Alarm[{}:{}]: marcheZone — {}{}", dev_id, ep_id, zone_str, par);
                                    bridge.log_activity("info", "alarm", &format!("Alarme armée partielle {}{} ({}:{})", zone_str, par, dev_id, ep_id)).await; }
                "preAlarm"     => { info!("Alarm[{}:{}]: preAlarm — {}", dev_id, ep_id, zone_str);
                                    bridge.log_activity("warn", "alarm", &format!("⚠️ Pré-alarme {} ({}:{})", zone_str, dev_id, ep_id)).await; }
                "intrusion"    => { warn!("Alarm[{}:{}]: INTRUSION — {}", dev_id, ep_id, zone_str);
                                    bridge.log_activity("error", "alarm", &format!("🚨 INTRUSION {} ({}:{})", zone_str, dev_id, ep_id)).await; }
                "arretZone"    => { info!("Alarm[{}:{}]: arretZone — {}{}", dev_id, ep_id, zone_str, par);
                                    bridge.log_activity("info", "alarm", &format!("Zones désarmées {}{} ({}:{})", zone_str, par, dev_id, ep_id)).await; }
                "refusMiseEnMarche" => { info!("Alarm[{}:{}]: refusMiseEnMarche — {}", dev_id, ep_id, zone_str); }
                "demarrage"    => { info!("Alarm[{}:{}]: demarrage (gateway restart)", dev_id, ep_id); }
                // Installer mode entered (the maintenance button, installer code); its end
                // comes as a plain "arret".
                "passageEnMaintenance" => { info!("Alarm[{}:{}]: passageEnMaintenance{}", dev_id, ep_id, par);
                                    bridge.log_activity("info", "alarm", &format!("Centrale en maintenance{} ({}:{})", par, dev_id, ep_id)).await; }
                other          => { warn!("UNKNOWN alarm event '{}' from {}:{}: {}", other, dev_id, ep_id, value); }
            }

            if let Some(a) = &actor {
                if mqtt_store.update_from_tydom_push(dev_id, ep_id, "changedBy", &serde_json::json!(a)).await {
                    needs_publish = true;
                }
            }

            // lastTriggerEvent + per-zone triggered binary sensors
            if matches!(event_name, "preAlarm" | "intrusion") {
                let event_json = AlarmWorkarounds::build_trigger_event_json(event_name, &value);
                let _ = mqtt_store.update_from_tydom_push(dev_id, ep_id, "lastTriggerEvent",
                    &serde_json::json!(event_json)).await;
                // Track which zones triggered — used for per-zone binary_sensor publication
                alarm.set_triggered_zones(zones.clone());
                // Publish per-zone triggered binary sensors immediately (async publish after)
                for &zone_id in &zones {
                    let zone_name = alarm.zone_label(zone_id);
                    let topic = format!("{}/binary_sensor/alarm_zone_{}_triggered/state",
                        mqtt_publisher.topic_prefix(), zone_id);
                    let _ = mqtt_publisher.publish_raw(&topic, "ON").await;
                    debug!("Alarm: zone {} ({}) → binary_sensor ON ({})", zone_id, zone_name, event_name);
                }

                // QQOQCCP structured trigger log (Quoi/Qui/Où/Quand/Comment/Combien/
                // Pourquoi), enriched via `histo` — appears in the audit log + MQTT
                // events stream a few seconds after the trigger, before the user ACKs.
                let event_name_static: &'static str = match event_name {
                    "intrusion" => "intrusion",
                    "preAlarm"  => "preAlarm",
                    _ => unreachable!("matched above"),
                };
                alarm.spawn_qqoqccp_trigger_log(event_name_static, dev_id, ep_id, zones.clone(), mqtt_publisher.clone());
            }

            // Tydom refused to arm (opening left open, detector out of order).
            // No state change: the panel stays where it was. Orders from the bridge
            // read their own answer (ACK / DENIED) and force there (alarm/transition.rs);
            // a refusal of a keypad or remote order is only reported.
            if event_name == "refusMiseEnMarche" {
                warn!("Alarm[{}:{}]: Tydom REFUSED to arm ({})", dev_id, ep_id, zone_str);
                mqtt_publisher.publish_event(
                    "arm_refused", "tydom",
                    &format!("Mise en marche refusée par la centrale ({})", zone_str),
                    serde_json::json!({ "device_id": dev_id, "endpoint_id": ep_id, "zones": zones }),
                ).await;
            }

            // FSM: classify → transition → execute effects (audit, MQTT events).
            // `refusMiseEnMarche` is handled above and is not a state transition.
            if event_name == "refusMiseEnMarche" {
                // nothing for the FSM
            } else if let Some(fsm_input) = alarm.classify_cdata_event(event_name, zones) {
                let is_known = !matches!(fsm_input, crate::alarm::AlarmInput::CdataUnknown { .. });
                alarm.apply_fsm_input(fsm_input, dev_id, ep_id, &mqtt_publisher).await;
                if is_known {
                    needs_publish = true;
                    has_authoritative_change = true; // cdata = authoritative, publish immediately
                }
            }
        } else {
            warn!("Alarm[{}:{}]: cdata:eventAlarm received but event name not found — possible Tydom format change — raw: {}", dev_id, ep_id, value);
            mqtt_publisher.publish_event(
                "parse_warning",
                "tydom",
                "cdata:eventAlarm reçu sans event.name — structure inattendue (changement firmware Tydom?)",
                serde_json::json!({
                    "cdata_name": "eventAlarm",
                    "device_id": dev_id,
                    "endpoint_id": ep_id,
                    "raw_frame": value,
                }),
            ).await;
        }
    }

    // ── Unknown device detection ──────────────────────────────────────────────
    let device_known = mqtt_store.get_by_tydom_ids(dev_id, ep_id).await;
    let device_was_known = device_known.is_some();
    if !device_was_known {
        warn!("Push from unknown device {}:{} (attr={}) — new device or Tydom ID change",
            dev_id, ep_id, name);
        if name.starts_with("cdata:") {
            mqtt_publisher.publish_event(
                "parse_warning",
                "tydom",
                &format!("Push cdata '{}' reçu pour un device inconnu {}:{}", name, dev_id, ep_id),
                serde_json::json!({
                    "attr": name,
                    "device_id": dev_id,
                    "endpoint_id": ep_id,
                    "raw_frame": value,
                }),
            ).await;
        }
    } else if let Some(ref existing_device) = device_known {
        if !existing_device.is_known_attribute(&name) {
            warn!("Push[{}:{}]: unrecognised attribute '{}' = {} — possible Tydom firmware change",
                dev_id, ep_id, name, value);
            mqtt_publisher.publish_event(
                "parse_warning",
                "tydom",
                &format!("Attribut inconnu '{}' reçu pour {}:{} — changement firmware Tydom possible", name, dev_id, ep_id),
                serde_json::json!({
                    "attr": name,
                    "value": value,
                    "device_id": dev_id,
                    "endpoint_id": ep_id,
                }),
            ).await;
        }
    }

    // ── Store update: raw sensors + non-alarm devices ────────────────────────
    // cdata:* attributes are handled above and have no MqttAlarm field — skip
    // the store write to avoid a spurious needs_publish = true on every alarm event.
    // A data point the gateway never declared in its metadata: logged.
    if !name.starts_with("cdata:") && !crate::meta::is_declared(&bridge, dev_id, ep_id, &name) {
        warn!("UNKNOWN data point {}:{} {} = {}", dev_id, ep_id, name, value);
    }

    // Every declared data point also feeds its metadata entity (crate::meta).
    if !name.starts_with("cdata:") {
        crate::meta::publish_state(&bridge, &mqtt_publisher, dev_id, ep_id, &name, &value).await;
    }

    if !name.starts_with("cdata:") && mqtt_store.update_from_tydom_push(dev_id, ep_id, &name, &value).await {
        needs_publish = true;

        // ── Cover watchdog: a position (or level, for garage doors) push ───────
        // confirms any pending order for this shutter — see cover_watch. "level"
        // is also used by lights, so this is gated on the device actually being
        // a Cover (checked via the pre-update snapshot `device_known`).
        if matches!(name.as_str(), "position" | "level")
            && matches!(device_known, Some(crate::mqtt::MqttDevice::Cover(_)))
        {
            if let Some(pos) = value.as_u64() {
                crate::tydom::cover_watch::record_push(&bridge, dev_id, ep_id, pos as u32).await;
            }
        }
        // Zone state attrs may arrive one at a time (Tydom app arms zone by zone).
        // They are NOT authoritative alone — we debounce to let all zones settle.
        // Everything else (alarmMode, alarmState, alarmSOS, cover/light attrs…) is authoritative.
        if !matches!(name.as_str(),
            "zone1State"|"zone2State"|"zone3State"|"zone4State"|
            "zone5State"|"zone6State"|"zone7State"|"zone8State")
        {
            has_authoritative_change = true;
        }

        // ── Alarm push attrs: feed FSM (fallback path when cdata wasn't received) ──
        if matches!(name.as_str(), "alarmMode" | "alarmState" | "alarmSOS") {
            // lastTriggerEvent misses any trigger that arrives via this fallback path
            // (no cdata:eventAlarm frame at all — confirmed happening in production,
            // alarmState=ON pushed directly, no
            // eventAlarm). Detect a genuine new transition into triggered (not "still
            // triggered") by comparing before/after — classify_push_attr's own
            // idempotency handles the "already triggered" case, we just need to
            // observe its effect.
            let was_triggered = alarm.get_triggered_info().await.is_some();
            if let Some(fsm_input) = AlarmWorkarounds::classify_push_attr(&name, &value) {
                alarm.apply_fsm_input(fsm_input, dev_id, ep_id, &mqtt_publisher).await;
            }
            if !was_triggered && alarm.get_triggered_info().await.is_some() {
                // Query Tydom's real event history (`histo`) for the actual
                // triggering zone instead of publishing a description-only event
                // with hardcoded empty zones — on a real false alarm the app
                // showed "<zone> / intrusion" but this fallback previously never
                // recovered which zone, only that *something* triggered.
                warn!("Alarm[{}:{}]: triggered via raw push ({}) without cdata:eventAlarm — querying histo for real zone attribution",
                    dev_id, ep_id, name);
                alarm.spawn_histo_fallback_zones(
                    format!("{}_push_fallback", name),
                    dev_id, ep_id, mqtt_store.clone(), mqtt_publisher.clone());
            }
            // Fallback disarm confirmation: alarmMode=OFF push (when cdata:arret is absent)
            if name == "alarmMode" && value.as_str() == Some("OFF") {
                alarm.disarm_confirmed.notify_waiters();
            }
        }
    }

    // ── Auto-ACK: disarmed + unackedEvent=true → send ackEventCmd ────────────
    if matches!(name.as_str(), "unackedEvent" | "alarmMode" | "alarmState") {
        if let Some(MqttDevice::Alarm(alarm_data)) = mqtt_store.get_by_tydom_ids(dev_id, ep_id).await {
            if alarm_data.ha_state() == "disarmed" && alarm_data.unacked_event == Some(true) {
                info!("Alarm[{}:{}]: disarmed + unackedEvent=true ({}) → auto-ACK", dev_id, ep_id, name);
                alarm.spawn_auto_acknowledge_defects(dev_id, ep_id);
            }
        }
    }

    // ── Defects: a plain sentence for HA when the panel's defect flags change ──
    let is_defect_attr = name.ends_with("Defect")
        || matches!(name.as_str(), "systOpenIssue" | "alarmTechnical" | "systAutoProtect" | "unitAutoProtect");
    if is_defect_attr && matches!(device_known, Some(MqttDevice::Alarm(_))) {
        alarm.spawn_refresh_defect_message(dev_id, ep_id, mqtt_publisher.clone());
    }
    } // end for (name, value) in &attrs

    // Diagnostic history: one publish for the whole batch, not per-attribute.
    if is_alarm_device {
        mqtt_publisher.publish_raw_history_state(&format!("{}_{}", dev_id, ep_id), alarm.raw_event_history_json()).await;
    }

    // ── Publish once after all attributes processed ───────────────────────────
    if needs_publish {
        if let Some(device) = mqtt_store.get_by_tydom_ids(dev_id, ep_id).await {
            if is_alarm_device && !has_authoritative_change {
                // Zone-state-only batch: Tydom app may arm zone by zone with a delay between
                // each zone, so we defer 50ms to let all zone states settle before computing
                // the HA panel state. Any subsequent batch (zone or authoritative) cancels
                // this deferred task via the zone_settle_gen counter.
                let gen = alarm.zone_settle_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let (alarm2, bridge2, mqtt2, store2) =
                    (alarm.clone(), bridge.clone(), mqtt_publisher.clone(), mqtt_store.clone());
                tokio::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    if alarm2.zone_settle_gen.load(std::sync::atomic::Ordering::Relaxed) != gen {
                        return; // a newer batch arrived — it will handle the publish
                    }
                    if let Some(settled) = store2.get_by_tydom_ids(dev_id, ep_id).await {
                        publish_alarm_panel_state(dev_id, ep_id, &settled, &alarm2, &bridge2, &mqtt2).await;
                    }
                });
            } else {
                // Immediate publish: authoritative change, or non-alarm device.
                // Increment gen to cancel any pending zone-state deferred task.
                if is_alarm_device {
                    alarm.zone_settle_gen.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                publish_alarm_panel_state(dev_id, ep_id, &device, &alarm, &bridge, &mqtt_publisher).await;
            }
        }
    }
}

/// Compute zone-aware HA state and publish device to MQTT, with audit snapshot.
/// Used for both immediate and deferred (debounced) publishes.
async fn publish_alarm_panel_state(
    dev_id: u64,
    ep_id: u64,
    device: &crate::mqtt::MqttDevice,
    alarm: &AlarmWorkarounds,
    bridge: &crate::bridge::Bridge,
    mqtt_publisher: &Arc<MqttPublisher>,
) {
    let view = if let crate::mqtt::MqttDevice::Alarm(ref alarm_data) = device {
        let view = alarm.alarm_view(alarm_data);
        if !view.unrecognized_zones.is_empty() {
            warn!("Alarm[{}:{}]: zones {:?} armées hors config (home/night/away) → armed_custom_bypass",
                dev_id, ep_id, view.unrecognized_zones);
            mqtt_publisher.publish_event(
                "alarm_event",
                "tydom_push",
                &format!("Zones inconnues armées {:?} — armed_custom_bypass (hors config home/night/away)", view.unrecognized_zones),
                serde_json::json!({ "unknown_zones": view.unrecognized_zones }),
            ).await;
        }
        // Only log snapshot when ha_state actually changes — avoids flooding the audit log
        // with identical entries from periodic Tydom refreshes (refresh_all every ~120s).
        if alarm.audit_ha_state_changed(view.ha_state) {
            let armed_zones = alarm_data.armed_zones();
            bridge.alarm_audit.append(
                "tydom_push",
                "alarm_state_snapshot",
                &format!("HA={} | alarmMode={} alarmState={} SOS={} zones={:?}",
                    view.ha_state,
                    alarm_data.alarm_mode.as_deref().unwrap_or("?"),
                    alarm_data.alarm_state.as_deref().unwrap_or("?"),
                    alarm_data.alarm_sos.map_or("?".to_string(), |b| b.to_string()),
                    armed_zones,
                ),
                serde_json::json!({
                    "ha_state": view.ha_state,
                    "alarmMode": alarm_data.alarm_mode,
                    "alarmState": alarm_data.alarm_state,
                    "alarmSOS": alarm_data.alarm_sos,
                    "armed_zones": armed_zones,
                    "zone1State": alarm_data.zone1_state,
                    "zone2State": alarm_data.zone2_state,
                    "zone3State": alarm_data.zone3_state,
                    "zone4State": alarm_data.zone4_state,
                    "unackedEvent": alarm_data.unacked_event,
                }),
            );
        }
        Some(view)
    } else {
        None
    };
    if let Err(e) = mqtt_publisher.publish_device(device, view.as_ref()).await {
        debug!("Failed to publish MQTT update for {}: {}", device.mqtt_id(), e);
    } else {
        bridge.record_mqtt_publish();
    }
}
