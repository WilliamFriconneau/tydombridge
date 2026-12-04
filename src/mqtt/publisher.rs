//! MQTT publisher - sends device states to MQTT broker
//!
//! Compatible with tydom2mqtt MQTT topics format:
//! tydom/device_id_endpoint_id/attribute

use crate::mqtt::{ChildSensor, MqttDevice};
use crate::activity_log::{ActivityEntry, ActivityLog, now};
use log::{error, info, warn};
use rumqttc::v5::AsyncClient;
use rumqttc::v5::mqttbytes::QoS;
use rumqttc::v5::mqttbytes::v5::{ConnectProperties, LastWill, LastWillProperties};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;

/// Incoming MQTT command (HA → Tydom via MQTT broker)
#[derive(Debug, Clone)]
pub struct MqttCommand {
    pub topic: String,
    pub payload: String,
    /// True when the broker delivered this as a retained message.
    /// Retained reboot/kill commands MUST be silently ignored to prevent
    /// reboot loops after an unexpected router restart.
    pub retain: bool,
}

pub struct MqttPublisher {
    client: Arc<Mutex<Option<AsyncClient>>>,
    topic_prefix: String,
    connected: Arc<AtomicBool>,
    connection_tx: tokio::sync::broadcast::Sender<()>,
    commands_tx: tokio::sync::broadcast::Sender<MqttCommand>,
    bridge: Arc<Mutex<Option<Arc<crate::bridge::Bridge>>>>,
    activity_log: Arc<ActivityLog>,
    connected_since: Arc<Mutex<Option<SystemTime>>>,
}

/// Home Assistant only reads discovery configs under `homeassistant/`:
/// `homeassistant/<component>/<bridge prefix>/<object id>/config`. State topics
/// stay under the bridge prefix. Found 17/10/2026: the zone, raw-history and
/// degraded sensors were published as `<prefix>/<component>/<id>/config`, so HA
/// never created them — every new discovery topic must come from here.
pub(crate) fn discovery_topic(prefix: &str, component: &str, object_id: &str) -> String {
    format!("homeassistant/{}/{}/{}/config", component, prefix, object_id).to_lowercase()
}

impl MqttPublisher {
    pub fn new(topic_prefix: String, activity_log: Arc<ActivityLog>) -> Self {
        let (tx, _) = tokio::sync::broadcast::channel(10);
        let (cmd_tx, _) = tokio::sync::broadcast::channel(32);
        Self {
            client: Arc::new(Mutex::new(None)),
            topic_prefix,
            connected: Arc::new(AtomicBool::new(false)),
            connection_tx: tx,
            commands_tx: cmd_tx,
            bridge: Arc::new(Mutex::new(None)),
            activity_log,
            connected_since: Arc::new(Mutex::new(None)),
        }
    }

    pub async fn set_bridge(&self, bridge: Arc<crate::bridge::Bridge>) {
        *self.bridge.lock().await = Some(bridge);
    }

    /// Get a receiver for connection events
    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<()> {
        self.connection_tx.subscribe()
    }

    /// Get a receiver for incoming MQTT commands
    pub fn subscribe_commands(&self) -> tokio::sync::broadcast::Receiver<MqttCommand> {
        self.commands_tx.subscribe()
    }

    /// Get the topic prefix
    pub fn topic_prefix(&self) -> &str {
        &self.topic_prefix
    }

    /// Get a cloned handle to the current MQTT client, if connected.
    ///
    /// CRITICAL: always clone-and-drop-the-guard before calling any `.await`
    /// on the returned client (e.g. `.publish()`). `AsyncClient` is a cheap
    /// handle around rumqttc's internal request channel; publishing can block
    /// if that channel is backpressured (broker slow to ACK, burst of QoS1
    /// publishes right after reconnect). If a caller held `self.client`'s
    /// Mutex guard across that blocking publish, the reconnect loop — which
    /// needs the same Mutex to swap in a fresh client on error — deadlocks
    /// waiting for a guard that will never be released, since the only task
    /// that could drain the channel (the reconnect loop's eventloop.poll())
    /// is the one blocked. Never re-add a `client_guard.as_ref()` publish path.
    async fn client_handle(&self) -> Option<AsyncClient> {
        self.client.lock().await.clone()
    }

    /// Publish an empty retained message to clear a retained topic.
    /// Best-effort: silently ignores errors (client may be disconnected).
    pub async fn try_publish_empty_retained(&self, topic: &str) -> Result<(), ()> {
        if let Some(client) = self.client_handle().await {
            let _ = client.publish(topic, QoS::AtLeastOnce, true, "").await;
        }
        Ok(())
    }

    /// Enqueue an internal command to the message bus (fulfilled by TydomClient)
    pub fn enqueue_command(&self, cmd: MqttCommand) {
        let _ = self.commands_tx.send(cmd);
    }

    /// Connect to MQTT broker and start the self-reconnecting event loop.
    ///
    /// The spawned task handles all reconnections internally — no need to call
    /// this more than once. On forced reconnect signal it drops the current
    /// connection and creates a fresh one after a brief backoff.
    pub async fn connect(
        &self,
        host: &str,
        port: u16,
        username: Option<&str>,
        password: Option<&str>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        info!("Starting MQTT connection manager: {}:{}", host, port);

        let client_arc = self.client.clone();
        let connection_tx = self.connection_tx.clone();
        let commands_tx = self.commands_tx.clone();
        let topic_prefix = self.topic_prefix.clone();
        let connected = self.connected.clone();
        let bridge_ref = self.bridge.clone();
        let activity_log = self.activity_log.clone();
        let connected_since = self.connected_since.clone();

        // Snapshot credentials — reused on every reconnect
        let host = host.to_string();
        let username = username.map(|s| s.to_string());
        let password = password.map(|s| s.to_string());

        tokio::spawn(async move {
            // Extract control notifications and bridge handle (set once, used forever)
            let (reconnect_notify, restart_notify, bridge_handle) = {
                let b = bridge_ref.lock().await;
                match b.as_ref() {
                    Some(b) => (
                        Some(b.mqtt_reconnect_tx.clone()),
                        Some(b.restart_tx.clone()),
                        Some(Arc::clone(b)),
                    ),
                    None => (None, None, None),
                }
            };

            let mut backoff_secs = 2u64;

            loop {
                // ── Create fresh MQTT connection ──────────────────────────────
                // Fixed client_id is critical: when the bridge restarts within the
                // will-delay window (30s), the broker sees the same client reconnecting
                // and cancels the pending LWT — so "offline" is never delivered and
                // the alarm stays available in HA during normal supervisor restarts
                // (the add-on's run.sh loop).
                let client_id = "tydombridge-rust".to_string();
                let mut mqttoptions = rumqttc::v5::MqttOptions::new(&client_id, &host, port);
                mqttoptions.set_keep_alive(std::time::Duration::from_secs(60));
                // CleanStart=false + SessionExpiry=60s: session persists across reconnects.
                // The broker honours the will-delay (30s) and cancels it on reconnect.
                mqttoptions.set_clean_start(false);
                let mut conn_props = ConnectProperties::new();
                conn_props.session_expiry_interval = Some(60);
                mqttoptions.set_connect_properties(conn_props);

                if let Some(user) = &username {
                    mqttoptions.set_credentials(user, password.as_deref().unwrap_or(""));
                }

                // MQTT v5 will delay 30s: LWT only fires if TydomBridge hasn't
                // reconnected within 30s. Normal restarts (< 15s) are invisible
                // to HA — no entity flap, no spurious automation triggers.
                let lwt_topic = format!("{}/status", topic_prefix);
                let lwt_props = LastWillProperties {
                    delay_interval: Some(30),
                    payload_format_indicator: None,
                    message_expiry_interval: None,
                    content_type: None,
                    response_topic: None,
                    correlation_data: None,
                    user_properties: vec![],
                };
                mqttoptions.set_last_will(LastWill::new(
                    &lwt_topic,
                    "offline",
                    QoS::AtLeastOnce,
                    true,
                    Some(lwt_props),
                ));

                // The request channel is ONLY drained by eventloop.poll(). Any await on
                // client.publish() from inside the ConnAck poll() arm can therefore
                // self-deadlock: while that arm runs, poll() is not called, so a full
                // channel is never drained, so the arm's own publish().await never
                // returns. The channel fills from OTHER tasks too — refresh_devices()
                // and publish_all() publish via cloned handles the instant Tydom
                // connects, which overlaps MQTT ConnAck on a router reboot (dozens of
                // devices × ~10 msgs each). Two-layer mitigation:
                //  1. Large capacity (1024) so a realistic home install never fills it.
                //  2. The ConnAck arm's own housekeeping discovery publishes use
                //     try_publish (non-blocking) below, so the drainer task can never
                //     block on itself even under pathological load — a dropped discovery
                //     message is cosmetic and re-sent on the next reconnect. Subscribes
                //     stay await (few, first, critical for the alarm command plane).
                let (client, mut eventloop) = AsyncClient::new(mqttoptions, 1024);
                *client_arc.lock().await = Some(client.clone());

                // ── Inner event loop ──────────────────────────────────────────
                'inner: loop {
                    tokio::select! {
                        event = eventloop.poll() => {
                            match event {
                                Ok(event) => match event {
                                    rumqttc::v5::Event::Incoming(rumqttc::v5::mqttbytes::v5::Packet::ConnAck(_)) => {
                                        info!("MQTT connected (ConnAck)");
                                        connected.store(true, Ordering::Relaxed);
                                        backoff_secs = 2; // reset on success

                                        // Track connection time for uptime
                                        *connected_since.lock().await = Some(SystemTime::now());
                                        activity_log.push(ActivityEntry::ConnectionEvent {
                                            timestamp: now(),
                                            service: "mqtt".to_string(),
                                            event: "connected".to_string(),
                                        }).await;

                                        if let Some(b) = &bridge_handle {
                                            b.set_mqtt_connected(true).await;
                                        }

                                        // Publish "online" on MQTT reconnect only if Tydom is
                                        // already confirmed alive — avoids a false "online"
                                        // during the startup window before /refresh/all succeeds.
                                        let tydom_ok = bridge_handle
                                            .as_ref()
                                            .map(|b| b.is_tydom_connected())
                                            .unwrap_or(false);
                                        if tydom_ok {
                                            let _ = client
                                                .publish(
                                                    format!("{}/status", topic_prefix),
                                                    QoS::AtLeastOnce,
                                                    true,
                                                    "online",
                                                )
                                                .await;
                                        }

                                        // Alarm command topics: QoS 0 (AtMostOnce) — no broker queuing.
                                        // With clean_start=false, QoS 1 messages queued while the bridge
                                        // is briefly offline would be replayed on reconnect with retain=false,
                                        // bypassing the retain guard and causing spurious PANIC/ARM execution.
                                        // QoS 0 disables this replay: if the bridge is offline, the command
                                        // is lost (acceptable — HA will resend via watchdog or user action).
                                        let alarm_subs = vec![
                                            format!("{}/alarm_control_panel/+/set_alarm_state", topic_prefix),
                                            format!("{}/button/+/panic", topic_prefix),
                                            format!("{}/button/+/ack", topic_prefix),
                                            format!("{}/button/+/maintenance", topic_prefix),
                                            format!("{}/button/+/maintenance_end", topic_prefix),
                                            format!("{}/button/+/history", topic_prefix),
                                            format!("{}/bridge/kill/set", topic_prefix),
                                            format!("{}/bridge/refresh/set", topic_prefix),
                                            // Metadata-driven entities (crate::meta): QoS 0, like arming.
                                            format!("{}/meta/+/+/set", topic_prefix),
                                        ];
                                        for sub in &alarm_subs {
                                            if let Err(e) = client.subscribe(sub, QoS::AtMostOnce).await {
                                                log::error!("MQTT subscribe (QoS0) failed for {}: {}", sub, e);
                                            }
                                        }
                                        // Non-dangerous command topics: QoS 1 (AtLeastOnce) for reliability
                                        let subs = vec![
                                            format!("{}/cover/+/set_positionCmd", topic_prefix),
                                            format!("{}/cover/+/set_position", topic_prefix),
                                            format!("{}/light/+/set_levelCmd", topic_prefix),
                                            format!("{}/light/+/set_level", topic_prefix),
                                            format!("{}/switch/+/set_state", topic_prefix),
                                            format!("{}/lock/+/set_state", topic_prefix),
                                            format!("{}/climate/+/set_temperature", topic_prefix),
                                            format!("{}/climate/+/set_mode", topic_prefix),
                                            format!("{}/climate/+/set_preset_mode", topic_prefix),
                                            format!("{}/scene/+/set", topic_prefix),
                                        ];
                                        for sub in &subs {
                                            if let Err(e) = client.subscribe(sub, QoS::AtLeastOnce).await {
                                                log::error!("MQTT subscribe failed for {}: {}", sub, e);
                                            }
                                        }
                                        info!("MQTT subscribed to {} alarm topics (QoS0) + {} device topics (QoS1)",
                                            alarm_subs.len(), subs.len());

                                        // ── Discovery: shared device for all bridge-level buttons ──
                                        let device_block = serde_json::json!({
                                            "identifiers": [format!("{}_bridge", topic_prefix)],
                                            "name": "TydomBridge",
                                            "manufacturer": "Delta Dore Hack",
                                            "model": "Bridge",
                                            "sw_version": env!("CARGO_PKG_VERSION"),
                                        });

                                        // Button: restart TydomBridge app (the supervisor —
                                        // the add-on's run.sh loop — respawns it)
                                        let restart_config = serde_json::json!({
                                            "name": "Reboot TydomBridge",
                                            "unique_id": format!("{}_restart", topic_prefix),
                                            "command_topic": format!("{}/bridge/kill/set", topic_prefix),
                                            "device": device_block,
                                            "entity_category": "config",
                                            "icon": "mdi:restart",
                                            "payload_press": "KILL"
                                        });
                                        let _ = client.try_publish(
                                            format!("homeassistant/button/{}/restart/config", topic_prefix),
                                            QoS::AtLeastOnce, true, restart_config.to_string()
                                        );

                                        // Button: force refresh all Tydom device states
                                        let refresh_config = serde_json::json!({
                                            "name": "Rafraîchir état Tydom",
                                            "unique_id": format!("{}_refresh", topic_prefix),
                                            "command_topic": format!("{}/bridge/refresh/set", topic_prefix),
                                            "device": device_block,
                                            "entity_category": "config",
                                            "icon": "mdi:refresh",
                                            "payload_press": "REFRESH"
                                        });
                                        let _ = client.try_publish(
                                            format!("homeassistant/button/{}/refresh/config", topic_prefix),
                                            QoS::AtLeastOnce, true, refresh_config.to_string()
                                        );

                                        // Fire reflex (law S1 bis): subscribe to the smoke detectors
                                        // and publish the "Réflexe incendie" sensor. QoS 1: a smoke
                                        // report must not be lost.
                                        if let Some(b) = &bridge_handle {
                                            for t in b.fire.config.topics() {
                                                if let Err(e) = client.subscribe(&t, QoS::AtLeastOnce).await {
                                                    log::error!("MQTT subscribe failed for {} (fire reflex): {}", t, e);
                                                }
                                            }
                                            if b.fire.config.active() {
                                                let fire_config = serde_json::json!({
                                                    "name": "Réflexe incendie",
                                                    "unique_id": format!("{}_fire_reflex", topic_prefix),
                                                    "state_topic": format!("{}/fire_reflex/state", topic_prefix),
                                                    "payload_on": "ON",
                                                    "payload_off": "OFF",
                                                    "device_class": "smoke",
                                                    "icon": "mdi:fire-alert",
                                                    "device": device_block,
                                                    "availability_topic": format!("{}/status", topic_prefix),
                                                });
                                                let _ = client.try_publish(
                                                    discovery_topic(&topic_prefix, "binary_sensor", "fire_reflex"),
                                                    QoS::AtLeastOnce, true, fire_config.to_string()
                                                );
                                                let on = b.fire.episode_active.load(Ordering::SeqCst);
                                                let _ = client.try_publish(
                                                    format!("{}/fire_reflex/state", topic_prefix),
                                                    QoS::AtLeastOnce, true, if on { "ON" } else { "OFF" }
                                                );
                                            }
                                        }

                                        // Metrics sensor/binary_sensor discovery — diagnostic entities under TydomBridge device
                                        let availability = serde_json::json!([{
                                            "topic": format!("{}/status", topic_prefix),
                                            "payload_available": "online",
                                            "payload_not_available": "offline"
                                        }]);
                                        let metrics_topic = format!("{}/metrics", topic_prefix);
                                        let metrics_sensors = [
                                            (format!("{}_uptime", topic_prefix), "Uptime", "{{ value_json.uptime_secs }}", Some("s"), Some("duration"), "mdi:timer-outline"),
                                            (format!("{}_mem_available", topic_prefix), "RAM disponible", "{{ (value_json.mem_available_kb | int // 1024) }}", Some("MB"), None, "mdi:memory"),
                                            (format!("{}_tydom_reconnects", topic_prefix), "Reconnexions Tydom", "{{ value_json.tydom_reconnect_count }}", None, None, "mdi:reload"),
                                            (format!("{}_mqtt_reconnects", topic_prefix), "Reconnexions MQTT", "{{ value_json.mqtt_reconnect_count }}", None, None, "mdi:reload"),
                                        ];
                                        for (uid, name, tpl, unit, device_class, icon) in &metrics_sensors {
                                            let mut cfg = serde_json::json!({
                                                "name": name,
                                                "unique_id": uid,
                                                "state_topic": metrics_topic,
                                                "value_template": tpl,
                                                "entity_category": "diagnostic",
                                                "icon": icon,
                                                "device": device_block,
                                                "availability": availability,
                                            });
                                            if let Some(u) = unit { cfg["unit_of_measurement"] = serde_json::json!(u); }
                                            if let Some(dc) = device_class { cfg["device_class"] = serde_json::json!(dc); }
                                            let disc_topic = format!("homeassistant/sensor/{}/{}/config", topic_prefix, uid);
                                            let _ = client.try_publish(disc_topic, QoS::AtLeastOnce, true, cfg.to_string());
                                        }

                                        // Binary sensors: tydom_connected + mqtt_connected
                                        // expire_after=120s: if metrics stop (bridge down), HA shows "unavailable"
                                        let metrics_binary = [
                                            (format!("{}_tydom_connected", topic_prefix), "Tydom connecté", "{{ 'ON' if value_json.tydom_connected else 'OFF' }}", "connectivity", "mdi:home-automation"),
                                            (format!("{}_mqtt_connected", topic_prefix), "MQTT connecté", "{{ 'ON' if value_json.mqtt_connected else 'OFF' }}", "connectivity", "mdi:mqtt"),
                                        ];
                                        for (uid, name, tpl, device_class, icon) in &metrics_binary {
                                            let cfg = serde_json::json!({
                                                "name": name,
                                                "unique_id": uid,
                                                "state_topic": metrics_topic,
                                                "value_template": tpl,
                                                "device_class": device_class,
                                                "entity_category": "diagnostic",
                                                "icon": icon,
                                                "expire_after": 120,
                                                "device": device_block,
                                                "availability": availability,
                                            });
                                            let disc_topic = format!("homeassistant/binary_sensor/{}/{}/config", topic_prefix, uid);
                                            let _ = client.try_publish(disc_topic, QoS::AtLeastOnce, true, cfg.to_string());
                                        }

                                        // Alarm HA state sensor (text sensor, expire_after=120s)
                                        let alarm_uid = format!("{}_alarm_ha_state", topic_prefix);
                                        let alarm_cfg = serde_json::json!({
                                            "name": "État alarme",
                                            "unique_id": alarm_uid,
                                            "state_topic": metrics_topic,
                                            "value_template": "{{ value_json.alarm_ha_state }}",
                                            "entity_category": "diagnostic",
                                            "icon": "mdi:shield-home",
                                            "expire_after": 120,
                                            "device": device_block,
                                            "availability": availability,
                                        });
                                        let _ = client.try_publish(
                                            format!("homeassistant/sensor/{}/{}/config", topic_prefix, alarm_uid),
                                            QoS::AtLeastOnce, true, alarm_cfg.to_string()
                                        );

                                        let _ = connection_tx.send(());
                                    }
                                    rumqttc::v5::Event::Incoming(rumqttc::v5::mqttbytes::v5::Packet::Publish(msg)) => {
                                        let payload = String::from_utf8_lossy(&msg.payload).to_string();
                                        let topic = String::from_utf8_lossy(&msg.topic).to_string();
                                        let cmd = MqttCommand {
                                            topic,
                                            payload,
                                            retain: msg.retain,
                                        };
                                        log::debug!("MQTT command: {} = {}", cmd.topic, cmd.payload);
                                        let _ = commands_tx.send(cmd);
                                    }
                                    _ => {}
                                },
                                Err(e) => {
                                    connected.store(false, Ordering::Relaxed);
                                    error!("MQTT eventloop error: {} — reconnecting in {}s", e, backoff_secs);

                                    activity_log.push(ActivityEntry::ConnectionEvent {
                                        timestamp: now(),
                                        service: "mqtt".to_string(),
                                        event: format!("disconnected: {}", e),
                                    }).await;

                                    if let Some(b) = &bridge_handle {
                                        b.set_mqtt_connected(false).await;
                                    }
                                    break 'inner;
                                }
                            }
                        }
                        _ = async {
                            if let Some(n) = &reconnect_notify {
                                n.notified().await
                            } else {
                                std::future::pending::<()>().await
                            }
                        } => {
                            info!("MQTT: forced reconnect signal received");
                            connected.store(false, Ordering::Relaxed);

                            activity_log.push(ActivityEntry::ConnectionEvent {
                                timestamp: now(),
                                service: "mqtt".to_string(),
                                event: "forced reconnect".to_string(),
                            }).await;

                            if let Some(b) = &bridge_handle {
                                b.set_mqtt_connected(false).await;
                            }
                            break 'inner;
                        }
                        _ = async {
                            if let Some(n) = &restart_notify {
                                n.notified().await
                            } else {
                                std::future::pending::<()>().await
                            }
                        } => {
                            warn!("MQTT: restart signal received, exiting");
                            std::process::exit(0);
                        }
                    }
                }

                // ── Clean up before potential reconnect ───────────────────────
                connected.store(false, Ordering::Relaxed);
                *client_arc.lock().await = None;

                // Jitter (0-999ms) avoids every client reconnecting in lockstep
                // after a shared outage (broker restart affecting multiple devices).
                let jitter_ms = rand::random::<u64>() % 1000;
                info!("MQTT: reconnecting in {}s (+{}ms jitter)…", backoff_secs, jitter_ms);
                tokio::time::sleep(
                    tokio::time::Duration::from_secs(backoff_secs) + tokio::time::Duration::from_millis(jitter_ms)
                ).await;
                backoff_secs = (backoff_secs * 2).min(30);
            }
        });

        info!("MQTT connection manager started");
        Ok(())
    }

    /// Check if MQTT client is connected
    pub async fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Publish Home Assistant discovery config for a child sensor
    async fn publish_child_sensor_discovery(
        &self,
        client: &AsyncClient,
        sensor: &ChildSensor,
        mqtt_id: &str,
        device_name: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let sensor_id = sensor.sensor_id(mqtt_id);
        let state_topic = format!("{}/{}/{}/state", self.topic_prefix, sensor.category, sensor_id);
        // tydom2mqtt lowercases the discovery topic path (Sensor.py: config_topic.lower())
        let topic = format!("homeassistant/{}/{}/{}/config", sensor.category, self.topic_prefix, sensor_id).to_lowercase();

        let config = serde_json::json!({
            "name": sensor.attr_name,
            "unique_id": sensor_id,
            "state_topic": state_topic,
            "device": {
                "identifiers": mqtt_id,
                "name": device_name,
                "manufacturer": "Delta Dore Hack",
            }
        });

        client.publish(topic, QoS::AtLeastOnce, true, config.to_string()).await?;
        Ok(())
    }

    /// Publish Home Assistant discovery configuration
    pub async fn publish_discovery(&self, device: &MqttDevice) -> Result<(), Box<dyn std::error::Error>> {
        let Some(client) = self.client_handle().await else { return Ok(()); };
        let client = &client;

        let pfx = &self.topic_prefix;
        let (category, config) = match device {
            MqttDevice::Cover(d) => {
                for sensor in &d.child_sensors() {
                    self.publish_child_sensor_discovery(client, sensor, &d.mqtt_id, &d.name).await?;
                }
                (d.category(), d.discovery_config(pfx))
            }
            MqttDevice::Light(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::Alarm(d) => {
                let sensor_id = d.need_ack_sensor_id();
                let sensor_topic = format!("homeassistant/binary_sensor/{}/{}/config", pfx, sensor_id).to_lowercase();
                client.publish(sensor_topic, QoS::AtLeastOnce, true, d.need_ack_discovery_config(pfx).to_string()).await?;
                for sensor in &d.child_sensors() {
                    self.publish_child_sensor_discovery(client, sensor, &d.mqtt_id, &d.name).await?;
                }
                let mode_sensor_id = d.tydom_mode_sensor_id();
                let mode_topic = format!("homeassistant/sensor/{}/{}/config", pfx, mode_sensor_id).to_lowercase();
                client.publish(mode_topic, QoS::AtLeastOnce, true, d.tydom_mode_discovery_config(pfx).to_string()).await?;
                self.publish_alarm_button_discovery(client, &d.mqtt_id, &d.name, "panic", "🚨 PANIC", "TRIGGER", true).await?;
                self.publish_alarm_button_discovery(client, &d.mqtt_id, &d.name, "ack", "✓ ACK", "ACK", true).await?;
                // Maintenance: greyed out while in maintenance (the panel is "unavailable")…
                self.publish_alarm_button_discovery(client, &d.mqtt_id, &d.name, "maintenance", "Maintenance", "MAINTENANCE", true).await?;
                // …and the way out, which must stay available precisely then.
                self.publish_alarm_button_discovery(client, &d.mqtt_id, &d.name, "maintenance_end", "Fin de maintenance", "END", false).await?;
                // Read-only: the panel's history into alarm_history.log.
                self.publish_alarm_button_discovery(client, &d.mqtt_id, &d.name, "history", "Lire l'historique de la centrale", "READ", false).await?;
                let event_sensor_id = d.last_event_sensor_id();
                let event_topic = format!("homeassistant/sensor/{}/{}/config", pfx, event_sensor_id).to_lowercase();
                client.publish(event_topic, QoS::AtLeastOnce, true, d.last_event_discovery_config(pfx).to_string()).await?;
                (d.category(), d.discovery_config(pfx))
            }
            MqttDevice::Switch(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::Lock(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::Thermostat(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::BinarySensor(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::Sensor(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::Weather(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::Scene(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::BoxInfo(d) => (d.category(), d.discovery_config(pfx)),
            MqttDevice::Unknown { .. } => return Ok(()),
        };

        // Availability strategy (two mechanisms, belt + suspenders):
        //
        // 1. expire_after=120 — for sensor/cover/light entities (HA ignores it on
        //    alarm_control_panel). TydomBridge republishes every 30s via /refresh/all,
        //    so normal operation never expires. Crash/network cut → unavailable in 2 min.
        //
        // 2. availability_topic="{prefix}/status" — for alarm_control_panel, where
        //    expire_after is silently ignored by HA. The bridge publishes "online" on
        //    every MQTT connect (retained) and the LWT fires "offline" after a 30s
        //    will-delay (MQTT v5). Normal restarts < 15s never trigger "offline".
        let mut config = config;
        if category == "alarm_control_panel" {
            // Two-level availability for alarm_control_panel:
            // - Global LWT ({prefix}/status): bridge online/offline
            // - Per-device ({prefix}/alarm_control_panel/{id}/available): MAINTENANCE → offline
            // availability_mode "all" = unavailable if EITHER source reports offline.
            config["availability"] = serde_json::json!([
                {
                    "topic": format!("{}/status", self.topic_prefix),
                    "payload_available": "online",
                    "payload_not_available": "offline"
                },
                {
                    "topic": format!("{}/alarm_control_panel/{}/available", self.topic_prefix, device.mqtt_id()),
                    "payload_available": "online",
                    "payload_not_available": "offline"
                }
            ]);
            config["availability_mode"] = serde_json::json!("all");
        } else {
            config["expire_after"] = serde_json::json!(120);
        }

        // Main device discovery topic
        let topic = format!("homeassistant/{}/{}/{}/config", category, self.topic_prefix, device.mqtt_id());
        let payload = config.to_string();

        info!("MQTT Discovery: {} config ({} category)", device.mqtt_id(), category);
        client.publish(topic, QoS::AtLeastOnce, true, payload).await?;

        Ok(())
    }

    /// Publish device state to MQTT.
    /// `alarm_view`: the zone-aware `AlarmView` for alarm devices — REQUIRED (not
    /// optional in practice) whenever `device` is `MqttDevice::Alarm`; pass `None` for
    /// Cover/Light. There is deliberately no bare-string fallback here: an alarm device
    /// published without a view panics rather than silently publishing a non-zone-aware
    /// state (the exact bug fixed in v1.0.198 — see `AlarmView` doc).
    pub async fn publish_device(&self, device: &MqttDevice, alarm_view: Option<&crate::mqtt::AlarmView>) -> Result<(), Box<dyn std::error::Error>> {
        let Some(client) = self.client_handle().await else { return Ok(()); };
        let client = &client;

        let mqtt_id = device.mqtt_id();

        // Log the publish operation
        self.activity_log.push(ActivityEntry::MqttPublish {
            timestamp: now(),
            topic: format!("device/{}", mqtt_id),
            payload_preview: device.name().to_string(),
        }).await;

        match device {
            MqttDevice::Cover(cover) => {
                let base = format!("{}/cover/{}", self.topic_prefix, mqtt_id);
                if let Some(pos) = cover.position {
                    client.publish(format!("{}/current_position", base), QoS::AtLeastOnce, true, pos.to_string()).await?;
                }
                if let Some(tilt) = cover.tilt {
                    client.publish(format!("{}/current_tilt_position", base), QoS::AtLeastOnce, true, tilt.to_string()).await?;
                }
                if let Ok(attrs) = serde_json::to_string(cover) {
                    client.publish(format!("{}/attributes", base), QoS::AtLeastOnce, true, attrs).await?;
                }
                // Per-attribute child sensors
                for sensor in &cover.child_sensors() {
                    let sensor_id = sensor.sensor_id(mqtt_id);
                    let topic = format!("{}/{}/{}/state", self.topic_prefix, sensor.category, sensor_id);
                    client.publish(topic, QoS::AtLeastOnce, true, sensor.value.clone()).await?;
                }
            }
            MqttDevice::Light(light) => {
                let base = format!("{}/light/{}", self.topic_prefix, mqtt_id);
                if let Some(level) = light.level {
                    client.publish(format!("{}/current_level", base), QoS::AtLeastOnce, true, level.to_string()).await?;
                }
                let on_off = light.on_off.map(|v| if v { "ON" } else { "OFF" }).unwrap_or("OFF");
                client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, on_off).await?;
                if let Ok(attrs) = serde_json::to_string(light) {
                    client.publish(format!("{}/attributes", base), QoS::AtLeastOnce, true, attrs).await?;
                }
            }
            MqttDevice::Alarm(alarm) => {
                let base = format!("{}/alarm_control_panel/{}", self.topic_prefix, mqtt_id);
                // Per-device availability: MAINTENANCE → offline (entity shows unavailable in HA)
                let device_avail = if alarm.is_maintenance() { "offline" } else { "online" };
                client.publish(
                    format!("{}/alarm_control_panel/{}/available", self.topic_prefix, mqtt_id),
                    QoS::AtLeastOnce,
                    true,
                    device_avail,
                ).await?;
                if alarm.is_maintenance() {
                    log::warn!("Alarm[{}]: MAINTENANCE mode — entity set unavailable in HA", mqtt_id);
                }
                // Publish HA-standard state (disarmed/armed_away/armed_home/armed_night/triggered/pending)
                // `None` should never happen (every call site builds an AlarmView first) — but
                // this crate builds with `panic = "abort"`, so panicking here would kill the
                // *entire* process (all MQTT publishing, the Tydom connection, everything) over
                // one stale alarm publish. Log loudly (so the bug is never silent) and fall back
                // to the non-zone-aware state instead — the same graceful-degrade main always had,
                // now paired with a log line main didn't have. Changed after code review 2026-07-11
                // flagged the original panic as a crash-loop risk disproportionate to the bug it guards.
                let ha = match alarm_view {
                    Some(view) => view.ha_state.to_string(),
                    None => {
                        log::error!(
                            "BUG: publish_device called for alarm {} without an AlarmView — every \
                             alarm publish site must build one via AlarmWorkarounds::alarm_view. \
                             Falling back to non-zone-aware state (may show armed_home for armed_night).",
                            mqtt_id
                        );
                        alarm.ha_state().to_string()
                    }
                };
                // While an arm order is being carried out, the Tyxal+ can report itself
                // off for about a second (its refusal event for a defect, right after
                // accepting FORCED_ON). Published, that "disarmed" looks like a real disarm
                // to HA: on 2026-11-07 it made the arrival rule unlock the front door while
                // the family was leaving. Never published during an arm transition; the
                // transition republishes the real state when it ends.
                let arming = match self.bridge.lock().await.as_ref() {
                    Some(b) => b.alarm_arming.load(std::sync::atomic::Ordering::SeqCst),
                    None => false,
                };
                if arming && ha == "disarmed" {
                    log::info!("Alarm[{}]: transient \"disarmed\" during arming — not published", mqtt_id);
                    return Ok(());
                }
                client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, ha).await?;
                if let Ok(attrs) = serde_json::to_string(alarm) {
                    client.publish(format!("{}/attributes", base), QoS::AtLeastOnce, true, attrs).await?;
                }
                // Raw Tydom mode sensor (shows MAINTENANCE, ON, ZONE, OFF… as sent by Tydom)
                let mode_sensor_id = alarm.tydom_mode_sensor_id();
                client.publish(
                    format!("{}/sensor/{}/state", self.topic_prefix, mode_sensor_id),
                    QoS::AtLeastOnce,
                    true,
                    alarm.tydom_mode_value(),
                ).await?;
                // Binary sensor: need_ack
                let sensor_id = alarm.need_ack_sensor_id();
                client.publish(
                    format!("{}/binary_sensor/{}/state", self.topic_prefix, sensor_id),
                    QoS::AtLeastOnce,
                    true,
                    alarm.need_ack_state(),
                ).await?;
                // Per-attribute child sensors (all alarm attributes)
                for sensor in &alarm.child_sensors() {
                    let child_id = sensor.sensor_id(mqtt_id);
                    let topic = format!("{}/{}/{}/state", self.topic_prefix, sensor.category, child_id);
                    client.publish(topic, QoS::AtLeastOnce, true, sensor.value.clone()).await?;
                }
                // Last trigger event sensor (JSON state + attributes)
                if let Some(event_json) = &alarm.last_trigger_event {
                    let event_sensor_id = alarm.last_event_sensor_id();
                    client.publish(
                        format!("{}/sensor/{}/state", self.topic_prefix, event_sensor_id),
                        QoS::AtLeastOnce,
                        true,
                        event_json.clone(),
                    ).await?;
                }
            }
            MqttDevice::Switch(sw) => {
                let base = format!("{}/switch/{}", self.topic_prefix, mqtt_id);
                client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, sw.state_str()).await?;
            }
            MqttDevice::Lock(lock) => {
                let base = format!("{}/lock/{}", self.topic_prefix, mqtt_id);
                client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, lock.state_str()).await?;
            }
            MqttDevice::Thermostat(thermo) => {
                let base = format!("{}/climate/{}", self.topic_prefix, mqtt_id);
                if let Some(t) = thermo.current_temperature {
                    client.publish(format!("{}/current_temperature", base), QoS::AtLeastOnce, true, format!("{:.1}", t)).await?;
                }
                if let Some(t) = thermo.target_temperature {
                    client.publish(format!("{}/target_temperature", base), QoS::AtLeastOnce, true, format!("{:.1}", t)).await?;
                }
                client.publish(format!("{}/mode", base), QoS::AtLeastOnce, true, thermo.ha_mode().to_string()).await?;
                if let Some(ref level) = thermo.thermic_level {
                    client.publish(format!("{}/preset_mode", base), QoS::AtLeastOnce, true, level.clone()).await?;
                }
            }
            MqttDevice::BinarySensor(sensor) => {
                let base = format!("{}/binary_sensor/{}", self.topic_prefix, mqtt_id);
                client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, sensor.state_str()).await?;
            }
            MqttDevice::Sensor(sensor) => {
                let base = format!("{}/sensor/{}", self.topic_prefix, mqtt_id);
                let state = sensor.state_str();
                if !state.is_empty() {
                    client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, state).await?;
                }
            }
            MqttDevice::Weather(w) => {
                let base = format!("{}/weather/{}", self.topic_prefix, mqtt_id);
                client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, w.state_json().to_string()).await?;
            }
            // Scenes have no state_topic (HA's `scene` platform is command-only) —
            // nothing to (re)publish here, discovery config is the whole story.
            MqttDevice::Scene(_) => {}
            MqttDevice::BoxInfo(info) => {
                let base = format!("{}/update/{}", self.topic_prefix, mqtt_id);
                client.publish(format!("{}/state", base), QoS::AtLeastOnce, true, info.state_json().to_string()).await?;
            }
            MqttDevice::Unknown { attributes, .. } => {
                let base = format!("{}/{}", self.topic_prefix, mqtt_id);
                for (name, value) in attributes {
                    let payload = if value.is_string() {
                        value.as_str().unwrap().to_string()
                    } else {
                        value.to_string()
                    };
                    client.publish(format!("{}/{}", base, name), QoS::AtLeastOnce, true, payload).await?;
                }
            }
        }

        self.activity_log.push(ActivityEntry::MqttResponse {
            timestamp: now(),
            topic: format!("device/{}", mqtt_id),
            success: true,
        }).await;

        Ok(())
    }

    /// Publish a structured event to the MQTT event log stream.
    ///
    /// Topic: `{prefix}/events` (non-retained — it's a log stream, not a state)
    /// Payload: JSON `{timestamp, type, source, description, extra}`
    ///
    /// Used for all significant bridge events: alarm triggers, connections, commands.
    /// HA can subscribe to this topic and create automations or notifications.
    pub async fn publish_event(
        &self,
        event_type: &str,
        source: &str,
        description: &str,
        extra: serde_json::Value,
    ) {
        if let Some(client) = self.client_handle().await {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let payload = serde_json::json!({
                "timestamp": ts,
                "type": event_type,
                "source": source,
                "description": description,
                "extra": extra,
            });
            let topic = format!("{}/events", self.topic_prefix);
            // Non-retained: event log stream, not a state.
            // If MQTT is disconnected we simply lose the event (acceptable for a log stream).
            let _ = client.publish(&topic, QoS::AtLeastOnce, false, payload.to_string()).await;
        }
    }

    /// Publish a raw string to a specific topic (used for "pending" alarm state, etc.)
    pub async fn publish_raw(&self, topic: &str, payload: &str) -> Result<(), Box<dyn std::error::Error>> {
        if let Some(client) = self.client_handle().await {
            let preview = if payload.len() > 50 {
                format!("{}...", &payload[..50])
            } else {
                payload.to_string()
            };

            self.activity_log.push(ActivityEntry::MqttPublish {
                timestamp: now(),
                topic: topic.to_string(),
                payload_preview: preview,
            }).await;

            match client.publish(topic, QoS::AtLeastOnce, true, payload.to_owned()).await {
                Ok(_) => {
                    self.activity_log.push(ActivityEntry::MqttResponse {
                        timestamp: now(),
                        topic: topic.to_string(),
                        success: true,
                    }).await;
                    Ok(())
                },
                Err(e) => {
                    self.activity_log.push(ActivityEntry::MqttResponse {
                        timestamp: now(),
                        topic: topic.to_string(),
                        success: false,
                    }).await;
                    Err(e.into())
                }
            }
        } else {
            Ok(())
        }
    }

    /// Publish HA binary_sensor discovery for a per-zone intrusion sensor.
    /// Topic: binary_sensor/alarm_zone_{id}_triggered/config
    /// State: ON when zone triggered since last arret, OFF after disarm.
    ///
    /// `alarm_mqtt_id` associates this sensor with the alarm's HA device (same
    /// `identifiers` as the alarm_control_panel/discovery_config) — without it these
    /// sensors are created as ownerless entities, invisible from the device's own
    /// page in HA (found in production 2026-07-09: existed, retained, republished on
    /// every reconnect, but not discoverable via "Alarme Maison"'s device page —
    /// only by searching Settings → Entities directly).
    pub async fn publish_zone_triggered_discovery(&self, zone_id: u32, zone_name: &str, alarm_mqtt_id: &str) {
        let Some(client) = self.client_handle().await else { return };
        let sensor_id = format!("alarm_zone_{}_triggered", zone_id);
        let topic = discovery_topic(&self.topic_prefix, "binary_sensor", &sensor_id);
        let state_topic = format!("{}/binary_sensor/{}/state", self.topic_prefix, sensor_id);
        let config = serde_json::json!({
            // zone_name already reads e.g. "Garage" (custom label) or "Zone 1" (fallback,
            // see AlarmWorkarounds::zone_label) — do not re-prepend "Zone " here, that
            // produced the double "Zone Zone 1 déclenché" also found in production.
            "name": format!("{} déclenché", zone_name),
            "unique_id": sensor_id,
            "state_topic": state_topic,
            "payload_on": "ON",
            "payload_off": "OFF",
            "device_class": "motion",
            "icon": "mdi:shield-alert-outline",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "identifiers": alarm_mqtt_id,
            },
        });
        if let Ok(payload) = serde_json::to_string(&config) {
            let _ = client.publish(&topic, QoS::AtLeastOnce, true, payload).await;
        }
    }

    /// Publish the "Réflexe incendie" state (retained): ON during a fire episode
    /// handled by the bridge (law S1 bis, see `crate::fire`).
    pub async fn publish_fire_reflex_state(&self, on: bool) {
        let Some(client) = self.client_handle().await else { return };
        let topic = format!("{}/fire_reflex/state", self.topic_prefix);
        let _ = client.publish(&topic, QoS::AtLeastOnce, true, if on { "ON" } else { "OFF" }).await;
    }

    /// Publish HA binary_sensor discovery for "Mode dégradé": ON while the alarm
    /// was armed with `FORCED_ON` (an opening left open or a dead detector).
    pub async fn publish_degraded_discovery(&self, alarm_mqtt_id: &str) {
        let Some(client) = self.client_handle().await else { return };
        let sensor_id = format!("{}_degraded", alarm_mqtt_id);
        let topic = discovery_topic(&self.topic_prefix, "binary_sensor", &sensor_id);
        let config = serde_json::json!({
            "name": "Mode dégradé",
            "unique_id": sensor_id,
            "state_topic": format!("{}/binary_sensor/{}/state", self.topic_prefix, sensor_id),
            "payload_on": "ON",
            "payload_off": "OFF",
            "device_class": "problem",
            "icon": "mdi:shield-alert",
            "availability_topic": format!("{}/status", self.topic_prefix),
            "payload_available": "online",
            "payload_not_available": "offline",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "identifiers": alarm_mqtt_id,
            },
        });
        if let Ok(payload) = serde_json::to_string(&config) {
            let _ = client.publish(&topic, QoS::AtLeastOnce, true, payload).await;
        }
    }

    /// Publish HA sensor discovery for "Défaut alarme": a plain French sentence
    /// describing what the panel reports (detector battery, opening left open…),
    /// or "Aucun". HA only speaks it: the bridge decides what it says.
    pub async fn publish_defect_discovery(&self, alarm_mqtt_id: &str) {
        let Some(client) = self.client_handle().await else { return };
        let sensor_id = format!("{}_defect", alarm_mqtt_id);
        let topic = discovery_topic(&self.topic_prefix, "sensor", &sensor_id);
        let config = serde_json::json!({
            "name": "Défaut alarme",
            "unique_id": sensor_id,
            "state_topic": format!("{}/sensor/{}/state", self.topic_prefix, sensor_id),
            "icon": "mdi:battery-alert",
            "availability_topic": format!("{}/status", self.topic_prefix),
            "payload_available": "online",
            "payload_not_available": "offline",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "identifiers": alarm_mqtt_id,
            },
        });
        if let Ok(payload) = serde_json::to_string(&config) {
            let _ = client.publish(&topic, QoS::AtLeastOnce, true, payload).await;
        }
    }

    /// Publish the "Défaut alarme" state (retained). `None` publishes "Aucun".
    pub async fn publish_defect_state(&self, alarm_mqtt_id: &str, message: Option<&str>) {
        let Some(client) = self.client_handle().await else { return };
        let topic = format!("{}/sensor/{}_defect/state", self.topic_prefix, alarm_mqtt_id);
        let _ = client.publish(&topic, QoS::AtLeastOnce, true, message.unwrap_or("Aucun").to_string()).await;
    }

    /// Publish the "Mode dégradé" state (retained, so HA keeps it across restarts).
    pub async fn publish_degraded_state(&self, alarm_mqtt_id: &str, on: bool) {
        let Some(client) = self.client_handle().await else { return };
        let topic = format!("{}/binary_sensor/{}_degraded/state", self.topic_prefix, alarm_mqtt_id);
        let _ = client.publish(&topic, QoS::AtLeastOnce, true, if on { "ON" } else { "OFF" }).await;
    }

    /// Publish HA sensor discovery for the alarm's diagnostic raw-event history —
    /// decoded Tydom attribute pushes (name=value+timestamp), NOT literal wire frames.
    /// Diagnosing "what happened" otherwise needs shell access to the bridge host
    /// and its logs — this exposes the same information directly in HA.
    /// State = most recent attribute name; full history in `json_attributes_topic`.
    pub async fn publish_raw_history_discovery(&self, alarm_mqtt_id: &str) {
        let Some(client) = self.client_handle().await else { return };
        let sensor_id = format!("{}_raw_history", alarm_mqtt_id);
        let topic = discovery_topic(&self.topic_prefix, "sensor", &sensor_id);
        let state_topic = format!("{}/sensor/{}/state", self.topic_prefix, sensor_id);
        let attrs_topic = format!("{}/sensor/{}/attributes", self.topic_prefix, sensor_id);
        let config = serde_json::json!({
            "name": "Derniers messages Tydom",
            "unique_id": sensor_id,
            "state_topic": state_topic,
            "json_attributes_topic": attrs_topic,
            "icon": "mdi:message-text-clock-outline",
            "entity_category": "diagnostic",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "identifiers": alarm_mqtt_id,
            },
        });
        if let Ok(payload) = serde_json::to_string(&config) {
            let _ = client.publish(&topic, QoS::AtLeastOnce, true, payload).await;
        }
    }

    /// Publish the current raw-event-history snapshot (state + attributes). Called
    /// after every push to the alarm device — cheap: at most 20 small entries.
    pub async fn publish_raw_history_state(&self, alarm_mqtt_id: &str, history: serde_json::Value) {
        let Some(client) = self.client_handle().await else { return };
        let sensor_id = format!("{}_raw_history", alarm_mqtt_id);
        let last_name = history.as_array()
            .and_then(|a| a.last())
            .and_then(|e| e.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("none")
            .to_string();
        let state_topic = format!("{}/sensor/{}/state", self.topic_prefix, sensor_id);
        let attrs_topic = format!("{}/sensor/{}/attributes", self.topic_prefix, sensor_id);
        let _ = client.publish(&state_topic, QoS::AtLeastOnce, true, last_name).await;
        if let Ok(payload) = serde_json::to_string(&serde_json::json!({ "history": history })) {
            let _ = client.publish(&attrs_topic, QoS::AtLeastOnce, true, payload).await;
        }
    }

    /// Publish periodic metrics to {prefix}/metrics — QoS 0, non-retained.
    /// Safe on constrained hardware: no broker ACK queue, no activity log spam.
    pub async fn publish_metrics(
        &self,
        bridge: &Arc<crate::bridge::Bridge>,
        alarm: &Arc<crate::alarm::AlarmWorkarounds>,
        uptime_secs: u64,
    ) {
        let Some(client) = self.client_handle().await else { return };

        let tydom_connected = bridge.tydom_connected.load(Ordering::Relaxed);
        let tydom_reconnects = bridge.tydom_reconnect_count.load(Ordering::Relaxed);
        let mqtt_connected = bridge.mqtt_connected.load(Ordering::Relaxed);
        let mqtt_reconnects = bridge.mqtt_reconnect_count.load(Ordering::Relaxed);
        let mem_kb = read_mem_available_kb();
        let alarm_ha_state = {
            let alarms = bridge.mqtt_store.get_alarms().await;
            if let Some(crate::mqtt::MqttDevice::Alarm(ref a)) = alarms.first().cloned() {
                alarm.alarm_view(a).ha_state.to_string()
            } else {
                "unavailable".to_string()
            }
        };

        let payload = format!(
            r#"{{"version":"{}","uptime_secs":{},"tydom_connected":{},"tydom_reconnect_count":{},"mqtt_connected":{},"mqtt_reconnect_count":{},"mem_available_kb":{},"alarm_ha_state":"{}","timestamp":{}}}"#,
            env!("CARGO_PKG_VERSION"),
            uptime_secs,
            tydom_connected,
            tydom_reconnects,
            mqtt_connected,
            mqtt_reconnects,
            mem_kb,
            alarm_ha_state,
            now(),
        );

        let topic = format!("{}/metrics", self.topic_prefix);
        let _ = client.publish(&topic, QoS::AtMostOnce, false, payload).await;
    }

    /// Publish availability status to {prefix}/status (retained).
    /// "online" only when Tydom has confirmed it's alive via /refresh/all.
    pub async fn publish_status(&self, online: bool) {
        if let Some(client) = self.client_handle().await {
            let payload = if online { "online" } else { "offline" };
            let _ = client
                .publish(
                    format!("{}/status", self.topic_prefix),
                    QoS::AtLeastOnce,
                    true,
                    payload,
                )
                .await;
        }
    }

    pub async fn publish_health(&self, tydom_connected: bool) -> Result<(), Box<dyn std::error::Error>> {
        let Some(client) = self.client_handle().await else { return Ok(()); };

        let topic = format!("{}/health", self.topic_prefix);
        let payload = serde_json::json!({
            "status": "online",
            "tydom_connected": tydom_connected,
            "timestamp": std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
            "version": env!("CARGO_PKG_VERSION"),
        });

        self.activity_log.push(ActivityEntry::MqttPublish {
            timestamp: now(),
            topic: topic.clone(),
            payload_preview: format!("tydom_connected={}", tydom_connected),
        }).await;

        match client.publish(topic, QoS::AtLeastOnce, true, payload.to_string()).await {
            Ok(_) => {
                self.activity_log.push(ActivityEntry::MqttResponse {
                    timestamp: now(),
                    topic: format!("{}/health", self.topic_prefix),
                    success: true,
                }).await;
                Ok(())
            },
            Err(e) => {
                self.activity_log.push(ActivityEntry::MqttResponse {
                    timestamp: now(),
                    topic: format!("{}/health", self.topic_prefix),
                    success: false,
                }).await;
                Err(e.into())
            }
        }
    }

    /// Publish MQTT button discovery for Alarm controls (PANIC, ACK)
    async fn publish_alarm_button_discovery(
        &self,
        client: &AsyncClient,
        alarm_mqtt_id: &str,
        alarm_name: &str,
        action: &str,
        name: &str,
        payload_press: &str,
        follow_alarm_availability: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let button_topic = format!("{}/button/{}/{}", self.topic_prefix, alarm_mqtt_id, action);
        let unique_id = format!("{}_{}", alarm_mqtt_id, action);
        let mut availability = vec![serde_json::json!({
            "topic": format!("{}/status", self.topic_prefix),
            "payload_available": "online",
            "payload_not_available": "offline"
        })];
        if follow_alarm_availability {
            availability.push(serde_json::json!({
                "topic": format!("{}/alarm_control_panel/{}/available", self.topic_prefix, alarm_mqtt_id),
                "payload_available": "online",
                "payload_not_available": "offline"
            }));
        }
        let config = serde_json::json!({
            "name": name,
            "unique_id": unique_id,
            "command_topic": button_topic,
            "payload_press": payload_press,
            "availability": availability,
            "availability_mode": "all",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "name": alarm_name,
                "identifiers": [alarm_mqtt_id],
            }
        });

        let topic = format!("homeassistant/button/{}/{}/config", self.topic_prefix, unique_id);
        info!("MQTT Button Discovery: {} ({})", button_topic, name);
        client.publish(topic, QoS::AtLeastOnce, true, config.to_string()).await?;
        Ok(())
    }

    /// Get MQTT uptime in seconds
    pub async fn mqtt_uptime_secs(&self) -> Option<u64> {
        self.connected_since.lock().await.and_then(|t| {
            t.elapsed().ok().map(|d| d.as_secs())
        })
    }

    /// Get the timestamp when MQTT connected (Unix timestamp)
    pub async fn connected_since(&self) -> Option<i64> {
        self.connected_since.lock().await.and_then(|t| {
            t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
        })
    }
}

/// Read MemAvailable from /proc/meminfo (Linux virtual file, no disk I/O).
/// Returns 0 on any error or on non-Linux platforms.
fn read_mem_available_kb() -> u64 {
    let Ok(content) = std::fs::read_to_string("/proc/meminfo") else { return 0 };
    for line in content.lines() {
        if line.starts_with("MemAvailable:") {
            return line.split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
        }
    }
    0
}

#[cfg(test)]
mod discovery_topic_tests {
    use super::discovery_topic;

    #[test]
    fn discovery_lives_under_homeassistant() {
        assert_eq!(
            discovery_topic("tydombridge", "binary_sensor", "1_2_degraded"),
            "homeassistant/binary_sensor/tydombridge/1_2_degraded/config"
        );
    }

    /// Guard against the 17/10/2026 bug coming back: no discovery config may be
    /// built directly under the bridge prefix.
    #[test]
    fn no_discovery_config_under_bridge_prefix() {
        let src = include_str!("publisher.rs");
        let bad = ["\"{}/binary_sensor/{}/config\"", "\"{}/sensor/{}/config\""];
        for b in bad {
            assert!(!src.contains(b), "discovery topic built under the bridge prefix: {}", b);
        }
    }
}
