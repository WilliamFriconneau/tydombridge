//! HTTP server — read-only diagnostics API (port 8080).
//!
//! The former web admin UI (embedded HTML/CSS/JS control panel with login,
//! device controls, and password-in-localStorage) has been removed:
//! configuration is the add-on's options in Home Assistant, and state-changing
//! actions go through MQTT `bridge/*` topics. What remains is a read-only JSON
//! API (the Supervisor's watchdog reads `/api/health`) and the read-only
//! "Tydom" panel through HA's ingress.

use crate::bridge::{Bridge, Config};
use crate::tydom::TydomApi;
use crate::activity_log::{ActivityLog, ActivityEntry, now};
use axum::{
    extract::{Query, Request, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Json, Response},
    routing::get,
    Router,
};
use crate::mqtt::MqttPublisher;
use log::info;
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone)]
struct HttpState {
    bridge: Arc<Bridge>,
    /// Full app config — used for Tydom MAC/mode display and MQTT config in read-only endpoints.
    config: Arc<Config>,
    /// Tydom API — used for connection uptime/timing info.
    tydom: Arc<TydomApi>,
    /// MQTT publisher — used for MQTT connection status
    mqtt_publisher: Arc<MqttPublisher>,
    /// Activity log — used for activity API endpoints (Task 2)
    activity_log: Arc<ActivityLog>,
    /// Alarm workarounds — used for triggered_info watchdog display
    alarm: crate::alarm::AlarmWorkarounds,
    /// Gateway answers shown on the view page, re-read at most every 5 min.
    gateway_cache: Arc<tokio::sync::Mutex<Option<(std::time::Instant, serde_json::Value)>>>,
}

/// Auth gate for every route except `/api/health` — applied as a `route_layer` on
/// the whole protected sub-router (not a per-handler check) specifically so a
/// future route can never be added without it: that per-handler pattern (checked
/// individually in each of ~10 handlers) is exactly what silently regressed when
/// the admin UI was removed in Phase 1 (found by code review 2026-07-11 — every
/// read-only diagnostic endpoint shipped with zero auth once HTTP_BIND is opened
/// to the LAN, where main required the Tydom password on all of them).
/// Single header, no Basic-Auth/base64 — deliberately minimal, matches Phase 1's
/// "no UI, no session" simplification; a debug API only needs one shared secret.
async fn require_auth(State(state): State<HttpState>, headers: HeaderMap, request: Request, next: Next) -> Response {
    let expected = state.config.tydom.password.as_bytes();
    let authorized = headers.get("X-Tydom-Auth")
        .and_then(|h| h.to_str().ok())
        .map(|candidate| {
            // Constant-time comparison — resist timing attacks on LAN.
            let c = candidate.as_bytes();
            c.len() == expected.len()
                && c.iter().zip(expected.iter()).fold(0u8, |acc, (a, b)| acc | (a ^ b)) == 0
        })
        .unwrap_or(false);
    if authorized {
        next.run(request).await
    } else {
        (StatusCode::UNAUTHORIZED, "Unauthorized — set X-Tydom-Auth: <tydom password>").into_response()
    }
}

pub async fn start(
    bridge: Arc<Bridge>,
    config: Arc<Config>,
    tydom: Arc<TydomApi>,
    mqtt_publisher: Arc<MqttPublisher>,
    activity_log: Arc<ActivityLog>,
    alarm: crate::alarm::AlarmWorkarounds,
) -> Result<(), Box<dyn std::error::Error>> {
    let state = HttpState { bridge, config, tydom, mqtt_publisher, activity_log, alarm,
                            gateway_cache: Arc::new(tokio::sync::Mutex::new(None)) };

    // Read-only view page (HA ingress panel): reachable from the HA ingress proxy,
    // or with X-Tydom-Auth. It shows addresses: never open to the whole LAN.
    let view = Router::new()
        .route("/", get(view_page))
        .route("/api/view", get(view_data))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_ingress_or_auth));

    // Everything except /api/health requires X-Tydom-Auth (see require_auth doc).
    // route_layer (not .layer()) applies the middleware to these routes only,
    // before they're merged with the unauthenticated health route below.
    let protected = Router::new()
        .route("/api/status", get(get_status))
        .route("/api/activity", get(get_activity))
        .route("/api/activity/recent", get(activity_recent))
        .route("/api/activity/stats", get(activity_stats))
        .route("/api/devices", get(get_devices))
        .route("/api/devices/raw", get(get_devices_raw))
        .route("/api/devices/state", get(get_devices_state))
        .route("/api/connections", get(get_connections))
        .route("/api/mqtt/status", get(get_mqtt_status))
        .route("/api/mqtt/devices", get(get_mqtt_devices))
        .route("/api/system/usage", get(get_system_usage))
        .route("/api/alarm/audit", get(get_alarm_audit))
        .route_layer(middleware::from_fn_with_state(state.clone(), require_auth));

    let app = Router::new()
        // Lightweight no-auth status for HA REST sensors and uptime monitors —
        // deliberately excluded from the auth gate above.
        .route("/api/health", get(health_check))
        .merge(protected)
        .merge(view)
        // Read-only JSON diagnostics only: no admin UI, no state-changing routes.
        // Configuration is the add-on's options; commands go through MQTT bridge/* topics.
        .with_state(state);

    // Localhost-only by default; the add-on sets HTTP_BIND=0.0.0.0:8092 for the
    // Supervisor's watchdog and the ingress panel.
    let bind_addr = std::env::var("HTTP_BIND").unwrap_or_else(|_| "127.0.0.1:8080".to_string());
    info!("HTTP server listening on {}", bind_addr);
    let listener = tokio::net::TcpListener::bind(&bind_addr).await?;
    axum::serve(listener, app.into_make_service_with_connect_info::<std::net::SocketAddr>()).await?;
    Ok(())
}

async fn get_status(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let tydom_connected = state.bridge.tydom_connected.load(std::sync::atomic::Ordering::Relaxed);
    let mqtt_connected = state.mqtt_publisher.is_connected().await;
    let all_devices = state.bridge.mqtt_store.get_all().await;
    let device_count = all_devices.len();

    // Alarm HA state (zone-aware)
    let alarms = state.bridge.mqtt_store.get_alarms().await;
    let (alarm_ha_state, alarm_mode_raw, alarm_state_raw) =
        if let Some(crate::mqtt::MqttDevice::Alarm(ref a)) = alarms.first().cloned() {
            (state.alarm.alarm_view(a).ha_state, a.alarm_mode.clone(), a.alarm_state.clone())
        } else {
            ("unavailable", None, None)
        };
    let alarm_recovery_attempts = state.alarm.recovery_attempts.load(std::sync::atomic::Ordering::Relaxed);
    let alarm_ack_count = state.alarm.current_ack_window_count();
    let alarm_fsm_state = state.alarm.fsm_state.lock().await.ha_state();

    // Device breakdown by type
    let covers = all_devices.iter().filter(|d| matches!(d, crate::mqtt::MqttDevice::Cover(_))).count();
    let lights = all_devices.iter().filter(|d| matches!(d, crate::mqtt::MqttDevice::Light(_))).count();
    let sensors = all_devices.iter().filter(|d| matches!(d, crate::mqtt::MqttDevice::BinarySensor(_) | crate::mqtt::MqttDevice::Sensor(_))).count();
    let thermostats = all_devices.iter().filter(|d| matches!(d, crate::mqtt::MqttDevice::Thermostat(_))).count();
    let alarms_count = all_devices.iter().filter(|d| matches!(d, crate::mqtt::MqttDevice::Alarm(_))).count();

    // Connection timing
    let tydom_silence_secs = state.bridge.tydom_last_incoming_age_secs();
    let tydom_uptime_secs = state.tydom.tydom_uptime_secs().await.unwrap_or(0);
    let mqtt_uptime_secs = state.mqtt_publisher.mqtt_uptime_secs().await.unwrap_or(0);
    let app_uptime_secs = state.activity_log.app_uptime_secs();
    let app_started_at = state.activity_log.app_start_time
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    // Memory
    let (mem_available_mb, mem_total_mb) = read_mem_info();

    // E2E watchdog state (from disk — survives restarts)
    let e2e_state: serde_json::Value = std::fs::read_to_string("/tmp/watchdog_e2e.json")
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(serde_json::json!({"consecutive_failures": 0, "last_failure_ts": 0}));

    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "status": "running",
        "app_uptime_secs": app_uptime_secs,
        "app_started_at": app_started_at,
        "connections": {
            "tydom_connected": tydom_connected,
            "tydom_uptime_secs": tydom_uptime_secs,
            "tydom_last_push_age_secs": tydom_silence_secs,
            "tydom_reconnect_count": state.bridge.tydom_reconnect_count.load(std::sync::atomic::Ordering::Relaxed),
            "mqtt_connected": mqtt_connected,
            "mqtt_uptime_secs": mqtt_uptime_secs,
            "mqtt_reconnect_count": state.bridge.mqtt_reconnect_count.load(std::sync::atomic::Ordering::Relaxed),
        },
        "alarm": {
            "ha_state": alarm_ha_state,
            "fsm_state": alarm_fsm_state,
            "alarm_mode_raw": alarm_mode_raw,
            "alarm_state_raw": alarm_state_raw,
            "recovery_attempts": alarm_recovery_attempts,
            "ack_window_count": alarm_ack_count,
            "triggered_zones": state.alarm.get_triggered_zones(),
            "zone_labels": state.alarm.zone_labels.read().ok()
                .map(|g| g.iter().map(|(id, name)| serde_json::json!({"id": id, "name": name})).collect::<Vec<_>>())
                .unwrap_or_default(),
        },
        "devices": {
            "total": device_count,
            "alarm": alarms_count,
            "cover": covers,
            "light": lights,
            "thermostat": thermostats,
            "sensor": sensors,
        },
        "system": {
            "mem_available_mb": mem_available_mb,
            "mem_total_mb": mem_total_mb,
            "e2e_consecutive_failures": e2e_state.get("consecutive_failures").and_then(|v| v.as_u64()).unwrap_or(0),
            "e2e_last_failure_ts": e2e_state.get("last_failure_ts").and_then(|v| v.as_u64()).unwrap_or(0),
        },
    })).into_response()
}

fn read_mem_info() -> (u64, u64) {
    let content = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let parse_kb = |key: &str| -> u64 {
        content.lines()
            .find(|l| l.starts_with(key))
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0) / 1024
    };
    (parse_kb("MemAvailable:"), parse_kb("MemTotal:"))
}

async fn get_activity(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let logs = state.bridge.get_activity_logs().await;
    Json(serde_json::json!(logs)).into_response()
}

/// GET /api/activity/recent?limit=N - Returns recent activity entries with summaries
async fn activity_recent(
    State(state): State<HttpState>,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let limit = params
        .get("limit")
        .and_then(|l| l.parse::<usize>().ok())
        .unwrap_or(100);

    let entries = state.activity_log.get_recent(limit).await;
    let response_entries: Vec<serde_json::Value> = entries
        .iter()
        .map(|entry| {
            let mut val = serde_json::to_value(entry).unwrap_or_default();
            // Add summary field for display
            if let Some(obj) = val.as_object_mut() {
                let summary = match entry {
                    ActivityEntry::TydomRequest { endpoint, action, .. } => {
                        Some(format!("Tydom: PUT {} → {}", endpoint, action))
                    }
                    ActivityEntry::TydomResponse { success, error, .. } => {
                        Some(format!("Tydom: {}", if *success { "Success" } else { error.as_deref().unwrap_or("Error") }))
                    }
                    ActivityEntry::MqttPublish { topic, .. } => {
                        Some(format!("MQTT: Publish {}", topic))
                    }
                    ActivityEntry::MqttResponse { topic, success, .. } => {
                        Some(format!("MQTT: {} {}", topic, if *success { "OK" } else { "Failed" }))
                    }
                    ActivityEntry::WatchdogTrigger { reason, .. } => {
                        Some(format!("Watchdog: {}", reason))
                    }
                    ActivityEntry::ConnectionEvent { service, event, .. } => {
                        Some(format!("{}: {}", service, event))
                    }
                };
                if let Some(s) = summary {
                    obj.insert("summary".to_string(), serde_json::Value::String(s));
                }
            }
            val
        })
        .collect();

    Json(serde_json::json!({
        "entries": response_entries,
        "total_count": response_entries.len(),
    })).into_response()
}

/// GET /api/activity/stats - Returns hourly statistics and last activity time
async fn activity_stats(
    State(state): State<HttpState>,
) -> impl IntoResponse {
    let stats = state.activity_log.get_stats_last_hour().await;
    let entries = state.activity_log.get_recent(1).await;

    let last_activity = if entries.is_empty() {
        "N/A".to_string()
    } else {
        let ts = match &entries[0] {
            ActivityEntry::TydomRequest { timestamp, .. }
            | ActivityEntry::TydomResponse { timestamp, .. }
            | ActivityEntry::MqttPublish { timestamp, .. }
            | ActivityEntry::MqttResponse { timestamp, .. }
            | ActivityEntry::WatchdogTrigger { timestamp, .. }
            | ActivityEntry::ConnectionEvent { timestamp, .. } => *timestamp,
        };
        let secs_ago = now() - ts;
        if secs_ago < 60 {
            format!("Il y a {}s", secs_ago)
        } else if secs_ago < 3600 {
            format!("Il y a {}min", secs_ago / 60)
        } else {
            format!("Il y a {}h", secs_ago / 3600)
        }
    };

    Json(serde_json::json!({
        "tydom_requests_last_hour": stats.tydom_requests,
        "tydom_errors_last_hour": stats.tydom_errors,
        "mqtt_publishes_last_hour": stats.mqtt_publishes,
        "watchdog_triggers_last_hour": stats.watchdog_triggers,
        "last_activity": last_activity,
    })).into_response()
}

async fn get_devices_raw(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let devices = state.bridge.snapshot().await;
    let devices_raw: Vec<serde_json::Value> = devices.iter().map(|dev| {
        serde_json::json!({
            "id": dev.mqtt_id(),
            "device_id": dev.device_id(),
            "endpoint_id": dev.endpoint_id(),
            "name": dev.name(),
            "type": format!("{:?}", dev).to_lowercase(),
        })
    }).collect();
    Json(serde_json::json!({ "devices": devices_raw })).into_response()
}

async fn get_connections(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let tydom_mac = state.config.tydom.mac.clone();
    let tydom_mode = match state.config.tydom.mode {
        crate::bridge::ConnectionMode::LocalOnly => "local",
        crate::bridge::ConnectionMode::LocalWithCloudFallback => "auto",
        crate::bridge::ConnectionMode::CloudOnly => "cloud",
    }.to_string();
    let snap = state.bridge.connection_snapshot(tydom_mac, tydom_mode).await;
    let mqtt_connected = state.mqtt_publisher.is_connected().await;

    // Get live alarm HA state from MQTT store (zone-aware)
    let alarm_ha_state = {
        let alarms = state.bridge.mqtt_store.get_alarms().await;
        if let Some(crate::mqtt::MqttDevice::Alarm(ref a)) = alarms.first().cloned() {
            let ha = state.alarm.alarm_view(a).ha_state;
            format!("{} (mode={}, state={})",
                ha,
                a.alarm_mode.as_deref().unwrap_or("?"),
                a.alarm_state.as_deref().unwrap_or("?"))
        } else {
            "non configuré".to_string()
        }
    };

    // Watchdog live state
    let tydom_off_secs = state.bridge.tydom_disconnected_secs();
    let mqtt_off_secs = state.bridge.mqtt_disconnected_secs();
    let tydom_silence_secs = state.bridge.tydom_last_incoming_age_secs();
    let alarm_triggered_secs = {
        state.alarm.get_triggered_info().await.map(|(ts, _)| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            now.saturating_sub(ts)
        })
    };
    let wdc = &state.bridge.watchdog_config;

    // Get uptime information
    let tydom_uptime_secs = state.tydom.tydom_uptime_secs().await.unwrap_or(0);
    let tydom_connected_since = state.tydom.connected_since().await;
    let mqtt_uptime_secs = state.mqtt_publisher.mqtt_uptime_secs().await.unwrap_or(0);
    let mqtt_connected_since = state.mqtt_publisher.connected_since().await;

    // Reconnect counters
    let tydom_reconnect_count = state.bridge.tydom_reconnect_count.load(std::sync::atomic::Ordering::Relaxed);
    let mqtt_reconnect_count = state.bridge.mqtt_reconnect_count.load(std::sync::atomic::Ordering::Relaxed);

    // Flat JSON structure, easy to read from a shell (curl | jq)
    Json(serde_json::json!({
        "tydom_connected": snap.tydom_connected,
        "tydom_last_seen": snap.tydom_last_seen,
        "tydom_last_incoming": snap.tydom_last_incoming,
        "tydom_last_outgoing": snap.tydom_last_outgoing,
        "tydom_mac": snap.tydom_mac,
        "tydom_mode": snap.tydom_mode,
        "tydom_uptime_secs": tydom_uptime_secs,
        "tydom_connected_since": tydom_connected_since,
        "tydom_reconnect_count": tydom_reconnect_count,
        "alarm_mode": snap.alarm_mode,
        "alarm_ha_state": alarm_ha_state,
        "mqtt_connected": mqtt_connected,
        "mqtt_last_publish": snap.mqtt_last_publish,
        "mqtt_uptime_secs": mqtt_uptime_secs,
        "mqtt_connected_since": mqtt_connected_since,
        "mqtt_reconnect_count": mqtt_reconnect_count,
        "watchdog": {
            "config": {
                "tydom_restart_secs": wdc.tydom_restart_secs,
                "mqtt_restart_secs": wdc.mqtt_restart_secs,
                "e2e_probe_interval_secs": wdc.e2e_interval_secs,
                "alarm_recovery_mins": wdc.alarm_recovery_mins,
                "alarm_rearm": wdc.alarm_rearm,
                "alarm_pending_retry_secs": wdc.alarm_pending_retry_secs,
            },
            "state": {
                "tydom_off_secs": tydom_off_secs,
                "mqtt_off_secs": mqtt_off_secs,
                "tydom_last_push_age_secs": tydom_silence_secs,
                "alarm_triggered_secs": alarm_triggered_secs,
            }
        }
    })).into_response()
}

/// MQTT status endpoint
async fn get_mqtt_status(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let mqtt_enabled = state.config.mqtt.enabled;
    let mqtt_connected = if mqtt_enabled {
        state.mqtt_publisher.is_connected().await
    } else {
        false
    };

    Json(serde_json::json!({
        "mqtt_enabled": mqtt_enabled,
        "mqtt_broker": if mqtt_enabled { Some(state.config.mqtt.broker.clone()) } else { None },
        "mqtt_port": if mqtt_enabled { Some(state.config.mqtt.port) } else { None },
        "mqtt_topic_prefix": state.config.mqtt.topic_prefix,
        "mqtt_connected": mqtt_connected,
    })).into_response()
}

/// MQTT devices endpoint - returns devices in tydom2mqtt format
async fn get_mqtt_devices(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let mqtt_devices = state.bridge.mqtt_store.get_all().await;
    let devices_json: Vec<serde_json::Value> = mqtt_devices.iter().map(|dev| {
        match dev {
            crate::mqtt::MqttDevice::Cover(cover) => serde_json::json!({
                "id": cover.mqtt_id,
                "device_id": cover.device_id,
                "endpoint_id": cover.endpoint_id,
                "name": cover.name,
                "type": "cover",
                "position": cover.position,
                "tilt": cover.tilt,
            }),
            crate::mqtt::MqttDevice::Light(light) => serde_json::json!({
                "id": light.mqtt_id,
                "device_id": light.device_id,
                "endpoint_id": light.endpoint_id,
                "name": light.name,
                "type": "light",
                "level": light.level,
                "on_off": light.on_off,
            }),
            crate::mqtt::MqttDevice::Alarm(alarm) => {
                let ha = state.alarm.alarm_view(alarm).ha_state;
                let armed_zones = alarm.armed_zones();
                let zones_home = state.bridge.alarm_config.zones_home.clone();
                let zones_night = state.bridge.alarm_config.zones_night.clone();
                let zone_states: serde_json::Map<String, serde_json::Value> = [
                    ("1", &alarm.zone1_state), ("2", &alarm.zone2_state),
                    ("3", &alarm.zone3_state), ("4", &alarm.zone4_state),
                    ("5", &alarm.zone5_state), ("6", &alarm.zone6_state),
                    ("7", &alarm.zone7_state), ("8", &alarm.zone8_state),
                ].iter()
                    .filter_map(|(k, v)| v.as_deref().map(|s| (k.to_string(), serde_json::Value::String(s.to_string()))))
                    .collect();
                serde_json::json!({
                    "id": alarm.mqtt_id,
                    "device_id": alarm.device_id,
                    "endpoint_id": alarm.endpoint_id,
                    "name": alarm.name,
                    "type": "alarm_control_panel",
                    "ha_state": ha,
                    "alarm_state": alarm.alarm_state,
                    "alarm_mode": alarm.alarm_mode,
                    "alarm_sos": alarm.alarm_sos,
                    "armed_zones": armed_zones,
                    "zone_states": zone_states,
                    "unacked_event": alarm.unacked_event,
                    "zones_home": zones_home,
                    "zones_night": zones_night,
                })
            },
            crate::mqtt::MqttDevice::Switch(sw) => serde_json::json!({
                "id": sw.mqtt_id, "device_id": sw.device_id, "endpoint_id": sw.endpoint_id,
                "name": sw.name, "type": "switch", "on": sw.on,
            }),
            crate::mqtt::MqttDevice::Lock(lock) => serde_json::json!({
                "id": lock.mqtt_id, "device_id": lock.device_id, "endpoint_id": lock.endpoint_id,
                "name": lock.name, "type": "lock", "position": lock.position,
            }),
            crate::mqtt::MqttDevice::Thermostat(t) => serde_json::json!({
                "id": t.mqtt_id, "device_id": t.device_id, "endpoint_id": t.endpoint_id,
                "name": t.name, "type": "climate",
                "current_temperature": t.current_temperature,
                "target_temperature": t.target_temperature,
                "hvac_mode": t.hvac_mode, "thermic_level": t.thermic_level,
            }),
            crate::mqtt::MqttDevice::BinarySensor(s) => serde_json::json!({
                "id": s.mqtt_id, "device_id": s.device_id, "endpoint_id": s.endpoint_id,
                "name": s.name, "type": "binary_sensor",
                "device_class": s.device_class, "active": s.active,
            }),
            crate::mqtt::MqttDevice::Sensor(s) => serde_json::json!({
                "id": s.mqtt_id, "device_id": s.device_id, "endpoint_id": s.endpoint_id,
                "name": s.name, "type": "sensor",
                "device_class": s.device_class, "value": s.value, "unit": s.unit,
            }),
            crate::mqtt::MqttDevice::Weather(w) => serde_json::json!({
                "id": w.mqtt_id, "device_id": w.device_id, "endpoint_id": w.endpoint_id,
                "name": w.name, "type": "weather",
                "temperature": w.temperature, "condition": w.ha_condition(),
            }),
            crate::mqtt::MqttDevice::Scene(s) => serde_json::json!({
                "id": s.mqtt_id, "device_id": s.scenario_id, "endpoint_id": s.scenario_id,
                "name": s.name, "type": "scene",
            }),
            crate::mqtt::MqttDevice::BoxInfo(b) => serde_json::json!({
                "id": b.mqtt_id, "device_id": 0, "endpoint_id": 0,
                "name": b.name, "type": "update",
                "main_version_sw": b.main_version_sw, "update_available": b.update_available,
            }),
            crate::mqtt::MqttDevice::Unknown { device_id, endpoint_id, mqtt_id, name, .. } => serde_json::json!({
                "id": mqtt_id, "device_id": device_id, "endpoint_id": endpoint_id,
                "name": name, "type": "unknown",
            }),
        }
    }).collect();

    Json(serde_json::json!({
        "devices": devices_json,
        "count": devices_json.len(),
    })).into_response()
}

async fn get_devices(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let devices = state.bridge.snapshot().await;
    let device_list: Vec<serde_json::Value> = devices.iter().map(|dev| {
        let dtype = match dev {
            crate::mqtt::MqttDevice::Cover(_) => "cover",
            crate::mqtt::MqttDevice::Light(_) => "light",
            crate::mqtt::MqttDevice::Alarm(_) => "alarm_control_panel",
            crate::mqtt::MqttDevice::Switch(_) => "switch",
            crate::mqtt::MqttDevice::Lock(_) => "lock",
            crate::mqtt::MqttDevice::Thermostat(_) => "climate",
            crate::mqtt::MqttDevice::BinarySensor(_) => "binary_sensor",
            crate::mqtt::MqttDevice::Sensor(_) => "sensor",
            crate::mqtt::MqttDevice::Weather(_) => "weather",
            crate::mqtt::MqttDevice::Scene(_) => "scene",
            crate::mqtt::MqttDevice::BoxInfo(_) => "update",
            crate::mqtt::MqttDevice::Unknown { .. } => "unknown",
        };
        serde_json::json!({
            "id": dev.device_id(),
            "endpoint_id": dev.endpoint_id(),
            "name": dev.name(),
            "type": dtype,
        })
    }).collect();
    Json(serde_json::json!({ "devices": device_list, "count": device_list.len() })).into_response()
}

/// Returns compact device state for live diagnostics polling.
async fn get_devices_state(
    State(state): State<HttpState>
) -> impl IntoResponse {
    let devices = state.bridge.snapshot().await;
    let mut map = serde_json::Map::new();
    for dev in &devices {
        let mut dev_state = serde_json::Map::new();
        dev_state.insert("name".to_string(), serde_json::json!(dev.name()));

        match dev {
            crate::mqtt::MqttDevice::Cover(cover) => {
                dev_state.insert("type".to_string(), serde_json::json!("cover"));
                if let Some(pos) = cover.position {
                    dev_state.insert("position".to_string(), serde_json::json!(pos));
                }
            }
            crate::mqtt::MqttDevice::Light(light) => {
                dev_state.insert("type".to_string(), serde_json::json!("light"));
                if let Some(level) = light.level {
                    dev_state.insert("level".to_string(), serde_json::json!(level));
                }
                if let Some(on) = light.on_off {
                    dev_state.insert("on_off".to_string(), serde_json::json!(on));
                }
            }
            crate::mqtt::MqttDevice::Alarm(alarm) => {
                dev_state.insert("type".to_string(), serde_json::json!("alarm"));
                if let Some(mode) = &alarm.alarm_mode {
                    dev_state.insert("alarm_mode".to_string(), serde_json::json!(mode));
                }
                if let Some(state) = &alarm.alarm_state {
                    dev_state.insert("alarm_state".to_string(), serde_json::json!(state));
                }
            }
            crate::mqtt::MqttDevice::Switch(sw) => {
                dev_state.insert("type".to_string(), serde_json::json!("switch"));
                dev_state.insert("on".to_string(), serde_json::json!(sw.on));
            }
            crate::mqtt::MqttDevice::Lock(lock) => {
                dev_state.insert("type".to_string(), serde_json::json!("lock"));
                dev_state.insert("position".to_string(), serde_json::json!(lock.position));
            }
            crate::mqtt::MqttDevice::Thermostat(t) => {
                dev_state.insert("type".to_string(), serde_json::json!("climate"));
                dev_state.insert("current_temperature".to_string(), serde_json::json!(t.current_temperature));
                dev_state.insert("target_temperature".to_string(), serde_json::json!(t.target_temperature));
                dev_state.insert("hvac_mode".to_string(), serde_json::json!(t.hvac_mode));
            }
            crate::mqtt::MqttDevice::BinarySensor(s) => {
                dev_state.insert("type".to_string(), serde_json::json!("binary_sensor"));
                dev_state.insert("active".to_string(), serde_json::json!(s.active));
            }
            crate::mqtt::MqttDevice::Sensor(s) => {
                dev_state.insert("type".to_string(), serde_json::json!("sensor"));
                dev_state.insert("value".to_string(), serde_json::json!(s.value));
            }
            crate::mqtt::MqttDevice::Weather(w) => {
                dev_state.insert("type".to_string(), serde_json::json!("weather"));
                dev_state.insert("temperature".to_string(), serde_json::json!(w.temperature));
                dev_state.insert("condition".to_string(), serde_json::json!(w.ha_condition()));
            }
            crate::mqtt::MqttDevice::Scene(_) => {
                dev_state.insert("type".to_string(), serde_json::json!("scene"));
            }
            crate::mqtt::MqttDevice::BoxInfo(b) => {
                dev_state.insert("type".to_string(), serde_json::json!("update"));
                dev_state.insert("main_version_sw".to_string(), serde_json::json!(b.main_version_sw));
                dev_state.insert("update_available".to_string(), serde_json::json!(b.update_available));
            }
            crate::mqtt::MqttDevice::Unknown { attributes, .. } => {
                dev_state.insert("type".to_string(), serde_json::json!("unknown"));
                for (k, v) in attributes {
                    dev_state.insert(k.clone(), v.clone());
                }
            }
        }
        map.insert(dev.device_id().to_string(), serde_json::Value::Object(dev_state));
    }
    Json(serde_json::Value::Object(map)).into_response()
}

/// Body of `/api/health`. No authentication, so it carries nothing about the
/// house: the alarm state, the device count and the uptime stay behind
/// `X-Tydom-Auth` (`/api/status`).
fn health_body(tydom_connected: bool, mqtt_connected: bool, timestamp: String) -> serde_json::Value {
    serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "tydom_connected": tydom_connected,
        "mqtt_connected": mqtt_connected,
        "timestamp": timestamp,
    })
}

/// GET /api/health — minimal no-auth status for the Supervisor watchdog, the add-on's
/// own health ping and uptime monitors.
async fn health_check(State(state): State<HttpState>) -> Json<serde_json::Value> {
    let tydom_connected = state.bridge.tydom_connected.load(std::sync::atomic::Ordering::Relaxed);
    let mqtt_connected = state.mqtt_publisher.is_connected().await;
    Json(health_body(tydom_connected, mqtt_connected, now_rfc3339()))
}

async fn get_system_usage(
    State(_state): State<HttpState>,
) -> impl IntoResponse {
    let mut rss = 0u64;
    let mut cpu_time = 0u64;

    // Read RSS from /proc/self/status
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if line.starts_with("VmRSS:") {
                rss = line.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
                break;
            }
        }
    }

    // Read CPU time from /proc/self/stat (14th and 15th fields: utime, stime)
    if let Ok(stat) = std::fs::read_to_string("/proc/self/stat") {
        let fields: Vec<&str> = stat.split_whitespace().collect();
        if fields.len() > 15 {
            let utime: u64 = fields[13].parse().unwrap_or(0);
            let stime: u64 = fields[14].parse().unwrap_or(0);
            cpu_time = utime + stime;
        }
    }

    Json(serde_json::json!({
        "rss_kb": rss,
        "cpu_ticks": cpu_time,
        "uptime_secs": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    })).into_response()
}

/// Returns the current UTC time in a simplified ISO format.
/// Avoids the `chrono` dependency — a static musl build doesn't need the full chrono crate.
fn now_rfc3339() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Simple Unix timestamp as ISO-like string suffices for status/debug endpoints.
    format!("{}", secs)
}

async fn get_alarm_audit(
    State(state): State<HttpState>,
) -> impl IntoResponse {
    let entries = state.bridge.alarm_audit.read_last(100);
    Json(serde_json::json!({ "entries": entries, "count": entries.len() })).into_response()
}


// ── View page (HA ingress) ──────────────────────────────────────────────────

/// The HA ingress proxy (Supervisor) always connects from this address.
const INGRESS_PROXY: std::net::IpAddr = std::net::IpAddr::V4(std::net::Ipv4Addr::new(172, 30, 32, 2));

async fn require_ingress_or_auth(
    State(state): State<HttpState>,
    axum::extract::ConnectInfo(peer): axum::extract::ConnectInfo<std::net::SocketAddr>,
    headers: HeaderMap,
    request: Request,
    next: Next,
) -> Response {
    if peer.ip() == INGRESS_PROXY || peer.ip().is_loopback() {
        return next.run(request).await;
    }
    require_auth(State(state), headers, request, next).await
}

async fn view_page() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
         (axum::http::header::CACHE_CONTROL, "no-cache")],
        include_str!("view.html"),
    )
}

/// Gateway paths read for the page: local to the gateway, no radio traffic.
const GATEWAY_PATHS: &[&str] = &[
    "/info",
    "/configs/gateway/status",
    "/configs/gateway/clock",
    "/configs/gateway/capabilities",
    "/configs/gateway/network/status",
    "/configs/gateway/network/v2/status",
    "/configs/gateway/led",
    "/configs/gateway/update/status",
    "/protocols",
];

async fn gateway_info(state: &HttpState) -> serde_json::Value {
    let mut cache = state.gateway_cache.lock().await;
    if let Some((at, v)) = cache.as_ref() {
        if at.elapsed() < std::time::Duration::from_secs(300) {
            return v.clone();
        }
    }
    let mut out = serde_json::Map::new();
    if state.bridge.tydom_connected.load(std::sync::atomic::Ordering::Relaxed) {
        for p in GATEWAY_PATHS {
            if let Ok(r) = state.tydom.get(p).await {
                if let Some(b) = r.body {
                    out.insert(p.to_string(), b);
                }
            }
        }
    }
    let v = serde_json::Value::Object(out);
    if !v.as_object().map(|o| o.is_empty()).unwrap_or(true) {
        *cache = Some((std::time::Instant::now(), v.clone()));
    }
    v
}

async fn view_data(State(state): State<HttpState>) -> impl IntoResponse {
    let gateway = gateway_info(&state).await;
    let devices: Vec<serde_json::Value> = state.bridge.snapshot().await.iter().map(|d| {
        let mut v = serde_json::to_value(d).unwrap_or_default();
        v["name"] = serde_json::json!(d.name());
        v["mqtt_id"] = serde_json::json!(d.mqtt_id());
        if let crate::mqtt::MqttDevice::Alarm(a) = d {
            v["ha_state"] = serde_json::json!(state.alarm.alarm_view(a).ha_state);
        }
        v
    }).collect();
    let meta_count: usize = state.bridge.meta.read().map(|m| m.iter().map(|e| crate::meta::entities(e).len()).sum()).unwrap_or(0);
    let (mem_available_mb, mem_total_mb) = read_mem_info();
    let rss_kb = std::fs::read_to_string("/proc/self/status").ok().and_then(|s| s.lines()
        .find(|l| l.starts_with("VmRSS:")).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()))
        .unwrap_or(0);
    let relaxed = std::sync::atomic::Ordering::Relaxed;
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "now": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        "bridge": {
            "uptime_secs": state.activity_log.app_uptime_secs(),
            "rss_kb": rss_kb,
            "mem_available_mb": mem_available_mb,
            "mem_total_mb": mem_total_mb,
            "meta_entities": meta_count,
            "force_arm_always": state.alarm.force_arm_always(),
            "degraded": state.alarm.degraded.load(relaxed),
        },
        "tydom": {
            "hosts": state.config.tydom.local_ip,
            "mac": state.config.tydom.mac,
            "connected": state.bridge.tydom_connected.load(relaxed),
            "uptime_secs": state.tydom.tydom_uptime_secs().await.unwrap_or(0),
            "last_push_age_secs": state.bridge.tydom_last_incoming_age_secs(),
            "reconnects": state.bridge.tydom_reconnect_count.load(relaxed),
        },
        "mqtt": {
            "broker": state.config.mqtt.broker,
            "port": state.config.mqtt.port,
            "prefix": state.config.mqtt.topic_prefix,
            "connected": state.mqtt_publisher.is_connected().await,
            "uptime_secs": state.mqtt_publisher.mqtt_uptime_secs().await.unwrap_or(0),
            "reconnects": state.bridge.mqtt_reconnect_count.load(relaxed),
        },
        "alarm": {
            "zones": state.alarm.zone_labels.read().ok()
                .map(|g| g.iter().map(|(id, name)| serde_json::json!({"id": id, "name": name})).collect::<Vec<_>>()),
        },
        "gateway": gateway,
        "devices": devices,
    })).into_response()
}

#[cfg(test)]
mod health_tests {
    use super::health_body;

    #[test]
    fn health_has_no_alarm_or_inventory_data() {
        let v = health_body(true, false, "2026-01-01T00:00:00Z".to_string());
        let obj = v.as_object().expect("object");
        let mut keys: Vec<&str> = obj.keys().map(|k| k.as_str()).collect();
        keys.sort();
        assert_eq!(keys, ["mqtt_connected", "status", "timestamp", "tydom_connected", "version"]);
        assert_eq!(v["status"], "ok");
        assert_eq!(v["tydom_connected"], true);
        assert_eq!(v["mqtt_connected"], false);
        assert!(!v.to_string().contains("alarm"));
    }
}
