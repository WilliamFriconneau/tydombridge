//! Fake-Tydom test kit — real captured-frame corpus + message-level harness + replay tests.
//!
//! This module is **test-only** (`#![cfg(test)]`) and **additive** — it introduces no
//! production behaviour. It is the safety net for the FSM/connection-actor refactor:
//! it replays REAL Tydom frames (captured on TYXAL+ hardware, 2026-06-26 / 2026-06-29 —
//! see `docs/wiki/Tydom-Protocol.md`)
//! through the production parsing / projection / classification / DFA logic and asserts
//! the outcome against ground truth, without any socket / TLS / WebSocket.
//!
//! Three layers:
//!  1. **Corpus** — real device identifiers, the full alarm attribute set, per-state
//!     attribute payloads, the cdata:eventAlarm names, and wire-frame builders that emit
//!     the EXACT HTTP-over-WebSocket strings the client parser expects.
//!  2. **`FakeTydom`** — a tiny state machine encoding the hardware behaviour matrix
//!     (refresh_all idle, zoneCmd ADDS zones, zoneCmd ignored when alarmMode=ON, …). Given
//!     a request it produces the 200-OK response frame plus the async push frames that the
//!     real box would emit for that command.
//!  3. **Replay tests** — drive corpus frames + FakeTydom output through
//!     `TydomApi::parse_http_message_s`, `MqttAlarm::project_ha_state`,
//!     `AlarmWorkarounds::classify_cdata_event`, and `state_machine::transition`.

#![cfg(test)]

use serde_json::{json, Value};

use crate::mqtt::alarm::MqttAlarm;
use crate::tydom::client::TydomApi;

// ════════════════════════════════════════════════════════════════════════════
// 1. CORPUS — real captured identifiers & configuration
// ════════════════════════════════════════════════════════════════════════════

/// TYXAL+ alarm device id used by the corpus (placeholder value).
pub const DEVICE_ID: u64 = 1000000001;
/// TYXAL+ alarm endpoint id used by the corpus (placeholder value).
pub const ENDPOINT_ID: u64 = 1000000002;

/// Config used during the captures: `zones_home=[1]`.
pub fn zones_home() -> Vec<u32> {
    vec![1]
}
/// Config used during the captures: `zones_night=[1,2]`.
pub fn zones_night() -> Vec<u32> {
    vec![1, 2]
}
/// Config used during the captures: `zones_away=[]` (full arm via `alarmCmd=ON`).
pub fn zones_away() -> Vec<u32> {
    vec![]
}

/// The cdata:eventAlarm event names observed on every arm/disarm/trigger.
pub const CDATA_EVENT_NAMES: [&str; 5] =
    ["marcheTotale", "marcheZone", "arret", "preAlarm", "intrusion"];

/// The complete alarm attribute set captured on EVERY Tydom push
/// (a captured `armed_home` snapshot:
/// `alarmMode=ZONE`, `zone1=ON`). Returned as `(name, value)` pairs exactly as
/// `MqttAlarm::update_from_tydom` consumes them.
pub fn full_alarm_attrs() -> Vec<(&'static str, Value)> {
    vec![
        ("alarmState", json!("OFF")),
        ("alarmMode", json!("ZONE")),
        ("alarmSOS", json!(false)),
        ("zone1State", json!("ON")),
        ("zone2State", json!("OFF")),
        ("zone3State", json!("OFF")),
        ("zone4State", json!("UNUSED")),
        ("zone5State", json!("UNUSED")),
        ("zone6State", json!("UNUSED")),
        ("zone7State", json!("UNUSED")),
        ("zone8State", json!("UNUSED")),
        ("gsmLevel", json!(0)),
        ("unackedEvent", json!(false)),
        ("alarmTechnical", json!(false)),
        ("unitAutoProtect", json!(false)),
        ("unitBatteryDefect", json!(false)),
        ("systAutoProtect", json!(false)),
        ("systBatteryDefect", json!(false)),
        ("systSupervisionDefect", json!(false)),
        ("systOpenIssue", json!(false)),
        ("systSectorDefect", json!(false)),
        ("systTechnicalDefect", json!(false)),
        ("videoLinkDefect", json!(false)),
        ("remoteSurveyDefect", json!(false)),
        ("simDefect", json!(false)),
        ("networkDefect", json!(false)),
        ("inactiveProduct", json!(false)),
        ("liveCheckRunning", json!(false)),
        ("outTemperature", json!(33.0)),
        ("kernelUpToDate", json!(true)),
        ("irv1State", json!("UNAVAILABLE")),
        ("irv2State", json!("UNAVAILABLE")),
        ("irv3State", json!("UNAVAILABLE")),
        ("irv4State", json!("UNAVAILABLE")),
    ]
}

/// State-transition push payloads captured for each HA state.
/// These are the *changed* attributes the box pushes after each command
/// (matching the JSON snippets in the captures file).
pub mod state_push {
    use super::{json, Value};

    /// `ARM_HOME` (from disarmed): `zoneCmd=[1]` → `alarmMode=ZONE`, `zone1=ON`.
    pub fn arm_home() -> Vec<(&'static str, Value)> {
        vec![
            ("alarmMode", json!("ZONE")),
            ("zone1State", json!("ON")),
            ("zone2State", json!("OFF")),
            ("zone3State", json!("OFF")),
        ]
    }
    /// `ARM_NIGHT` (from disarmed): `zoneCmd=[1,2]` → `alarmMode=ZONE`, `zone1=ON`, `zone2=ON`.
    pub fn arm_night() -> Vec<(&'static str, Value)> {
        vec![
            ("alarmMode", json!("ZONE")),
            ("zone1State", json!("ON")),
            ("zone2State", json!("ON")),
            ("zone3State", json!("OFF")),
        ]
    }
    /// `ARM_AWAY`: `alarmCmd=ON` → `alarmMode=ON`, all non-UNUSED zones ON.
    pub fn arm_away() -> Vec<(&'static str, Value)> {
        vec![
            ("alarmMode", json!("ON")),
            ("zone1State", json!("ON")),
            ("zone2State", json!("ON")),
            ("zone3State", json!("ON")),
        ]
    }
    /// `DISARM`: `alarmCmd=OFF` → `alarmMode=OFF`, all zones OFF.
    pub fn disarm() -> Vec<(&'static str, Value)> {
        vec![
            ("alarmMode", json!("OFF")),
            ("zone1State", json!("OFF")),
            ("zone2State", json!("OFF")),
            ("zone3State", json!("OFF")),
        ]
    }
    /// `TRIGGER` (PANIC / intrusion): `alarmSOS=true`.
    pub fn trigger() -> Vec<(&'static str, Value)> {
        vec![("alarmSOS", json!(true))]
    }
}

// ────────────────────────────────────────────────────────────────────────────
// Wire-frame builders — emit the EXACT HTTP-over-WebSocket strings the client
// parser consumes. Format matches `TydomApi::build_raw_message` (local mode, no
// STX prefix) and the Tydom push/response shapes decoded from the captures.
// ────────────────────────────────────────────────────────────────────────────

/// Serialize `(name, value)` attribute pairs into the `[{"name":..,"value":..}]`
/// JSON body that a Tydom device-data push carries.
fn attrs_to_data_body(attrs: &[(&str, Value)]) -> String {
    let arr: Vec<Value> = attrs
        .iter()
        .map(|(n, v)| json!({ "name": n, "value": v }))
        .collect();
    Value::Array(arr).to_string()
}

/// A single-endpoint device-state PUSH frame:
/// `PUT /devices/{dev}/endpoints/{ep}/data HTTP/1.1` + `[{"name":..,"value":..}]` body.
/// This is the shape `handle_push_notification` routes via `parse_data_url`.
pub fn data_push_frame(device_id: u64, endpoint_id: u64, attrs: &[(&str, Value)]) -> String {
    let body = attrs_to_data_body(attrs);
    let url = format!("/devices/{}/endpoints/{}/data", device_id, endpoint_id);
    request_frame("PUT", &url, None, &body)
}

/// A `cdata:eventAlarm` PUSH frame (Format A):
/// `PUT /devices/{dev}/endpoints/{ep}/cdata?name=eventAlarm HTTP/1.1` with body
/// `[{"name":"eventAlarm","values":{"event":{"name":<event>,"zones":[{"id":..}]}}}]`.
///
/// `zone_ids_0based` are RAW Tydom zone ids (0-based) — `push_router` normalizes them
/// to 1-based (`id + 1`). Pass `&[]` for whole-alarm events (marcheTotale / arret).
pub fn event_alarm_frame(
    device_id: u64,
    endpoint_id: u64,
    event_name: &str,
    zone_ids_0based: &[u64],
) -> String {
    let zones: Vec<Value> = zone_ids_0based.iter().map(|id| json!({ "id": id })).collect();
    let body = json!([{
        "name": "eventAlarm",
        "values": { "event": { "name": event_name, "zones": zones } }
    }])
    .to_string();
    let url = format!(
        "/devices/{}/endpoints/{}/cdata?name=eventAlarm",
        device_id, endpoint_id
    );
    request_frame("PUT", &url, None, &body)
}

/// A generic HTTP-over-WS REQUEST frame (what Tydom pushes, and what the client sends),
/// mirroring `TydomApi::build_raw_message` for local (non-remote) connections.
pub fn request_frame(method: &str, url: &str, transac_id: Option<&str>, body: &str) -> String {
    let tid = transac_id.unwrap_or("");
    format!(
        "{method} {url} HTTP/1.1\r\n\
         Content-Type: application/json; charset=UTF-8\r\n\
         Content-Length: {len}\r\n\
         Transac-Id: {tid}\r\n\
         \r\n{body}",
        method = method,
        url = url,
        len = body.len(),
        tid = tid,
        body = body,
    )
}

/// A Tydom RESPONSE frame: `HTTP/1.1 {status} OK\r\nTransac-Id: {id}\r\n\r\n{body}`.
pub fn response_frame(status: u16, transac_id: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status} OK\r\nServer: Tydom-001A2B3C4D5E\r\nTransac-Id: {tid}\r\n\r\n{body}",
        status = status,
        tid = transac_id,
        body = body,
    )
}

// ════════════════════════════════════════════════════════════════════════════
// 2. FAKE-TYDOM — message-level behaviour model (no socket/TLS/WS)
// ════════════════════════════════════════════════════════════════════════════

/// A high-level command the bridge issues to the alarm endpoint.
/// Mirrors exactly what `TydomApi::put_alarm_cdata` / `refresh_all` produce on the wire.
#[derive(Debug, Clone)]
pub enum FakeCmd {
    /// `POST /refresh/all` — keepalive; the real box pushes NOTHING when nothing changed.
    RefreshAll,
    /// `alarmCmd=ON` — full arm (all configured zones).
    ArmAway,
    /// `zoneCmd=ON zones=[...]` — partial arm (ADDS the listed zones to any already armed).
    ArmZones(Vec<u32>),
    /// `alarmCmd=OFF` — disarm.
    Disarm,
    /// `alarmCmd=PANIC` — trigger.
    Panic,
    /// `ackEventCmd` — acknowledge events (no state change, no push).
    Ack,
}

/// The frames produced by one request/response cycle: the immediate 200-OK response,
/// then the (possibly empty) sequence of async push frames the box emits afterwards.
#[derive(Debug, Clone)]
pub struct FakeInteraction {
    pub response: String,
    pub pushes: Vec<String>,
}

/// A tiny model of the TYXAL+ hardware behaviour matrix, sufficient to emit faithful
/// wire frames for reconnection / command tests — WITHOUT any real socket. Encodes the
/// "faits matériels" from the refactor plan's INVARIANTS section.
#[derive(Debug, Clone)]
pub struct FakeTydom {
    device_id: u64,
    endpoint_id: u64,
    /// `"OFF"` | `"ZONE"` (partial) | `"ON"` (full).
    mode: String,
    /// 1-based zone armed flags (index 0 == zone1).
    zones: [bool; 8],
    sos: bool,
    transac: u64,
}

impl FakeTydom {
    /// A freshly-disarmed box using the captured device/endpoint ids.
    pub fn disarmed() -> Self {
        Self {
            device_id: DEVICE_ID,
            endpoint_id: ENDPOINT_ID,
            mode: "OFF".to_string(),
            zones: [false; 8],
            sos: false,
            transac: 0,
        }
    }

    fn next_tid(&mut self) -> String {
        self.transac += 1;
        format!("fake-{}", self.transac)
    }

    /// Current armed-zone state as the `(name, value)` push payload the box would emit.
    fn zone_data_attrs(&self) -> Vec<(&'static str, Value)> {
        let names = [
            "zone1State",
            "zone2State",
            "zone3State",
            "zone4State",
            "zone5State",
            "zone6State",
            "zone7State",
            "zone8State",
        ];
        let mut out: Vec<(&'static str, Value)> = vec![("alarmMode", json!(self.mode))];
        for (i, name) in names.iter().enumerate() {
            out.push((name, json!(if self.zones[i] { "ON" } else { "OFF" })));
        }
        out
    }

    /// The 0-based raw zone ids currently armed (for cdata:eventAlarm frames).
    fn armed_zone_ids_0based(&self) -> Vec<u64> {
        (0..8).filter(|&i| self.zones[i]).map(|i| i as u64).collect()
    }

    /// Apply a command, mutating internal state per the hardware rules, and return the
    /// response + async push frames. This is the heart of the fake: the rules here ARE
    /// the documented hardware invariants.
    pub fn apply(&mut self, cmd: FakeCmd) -> FakeInteraction {
        let tid = self.next_tid();
        let response = response_frame(200, &tid, "");
        let mut pushes = Vec::new();

        match cmd {
            // refresh_all NEVER pushes when nothing changed (tested 2026-07-04).
            FakeCmd::RefreshAll | FakeCmd::Ack => {}

            FakeCmd::ArmAway => {
                self.mode = "ON".to_string();
                self.zones = [true, true, true, false, false, false, false, false];
                self.sos = false;
                pushes.push(data_push_frame(
                    self.device_id,
                    self.endpoint_id,
                    &self.zone_data_attrs(),
                ));
                pushes.push(event_alarm_frame(
                    self.device_id,
                    self.endpoint_id,
                    "marcheTotale",
                    &[],
                ));
            }

            FakeCmd::ArmZones(req) => {
                // When alarmMode=ON (full arm), the firmware SILENTLY IGNORES zoneCmd:
                // returns 200 OK, makes no state change, pushes nothing.
                if self.mode == "ON" {
                    // no-op — silent 200, no push
                } else {
                    // zoneCmd ADDS the listed zones (does NOT replace). From disarmed
                    // (all OFF) this is equivalent to "set exactly these zones".
                    for z in &req {
                        if (1..=8).contains(z) {
                            self.zones[(*z - 1) as usize] = true;
                        }
                    }
                    self.mode = "ZONE".to_string();
                    pushes.push(data_push_frame(
                        self.device_id,
                        self.endpoint_id,
                        &self.zone_data_attrs(),
                    ));
                    pushes.push(event_alarm_frame(
                        self.device_id,
                        self.endpoint_id,
                        "marcheZone",
                        &self.armed_zone_ids_0based(),
                    ));
                }
            }

            FakeCmd::Disarm => {
                self.mode = "OFF".to_string();
                self.zones = [false; 8];
                self.sos = false;
                pushes.push(data_push_frame(
                    self.device_id,
                    self.endpoint_id,
                    &self.zone_data_attrs(),
                ));
                pushes.push(event_alarm_frame(
                    self.device_id,
                    self.endpoint_id,
                    "arret",
                    &[],
                ));
            }

            FakeCmd::Panic => {
                self.sos = true;
                pushes.push(data_push_frame(
                    self.device_id,
                    self.endpoint_id,
                    &[("alarmSOS", json!(true))],
                ));
                pushes.push(event_alarm_frame(
                    self.device_id,
                    self.endpoint_id,
                    "intrusion",
                    &self.armed_zone_ids_0based(),
                ));
            }
        }

        FakeInteraction { response, pushes }
    }
}

// ════════════════════════════════════════════════════════════════════════════
// 3. REPLAY TESTS
// ════════════════════════════════════════════════════════════════════════════

// ── Shared helpers ──────────────────────────────────────────────────────────

/// Build an `MqttAlarm` and feed it a `(name, value)` attribute list exactly as the
/// bridge's device-push path does via `update_from_tydom`.
fn alarm_from_attrs(attrs: &[(&str, Value)]) -> MqttAlarm {
    let mut a = MqttAlarm::new(DEVICE_ID, ENDPOINT_ID, "Alarme".to_string());
    for (name, value) in attrs {
        a.update_from_tydom(name, value);
    }
    a
}

/// Construct a light, real `AlarmWorkarounds` (no network) with the captured zone config,
/// so `classify_cdata_event` can be exercised against the real classifier.
fn make_alarm_workarounds() -> crate::alarm::AlarmWorkarounds {
    use crate::bridge::config::{AlarmBridgeMode, AlarmConfig, TydomClientConfig, WatchdogConfig};
    use crate::bridge::Bridge;
    use std::sync::Arc;

    let alarm_config = AlarmConfig {
        name: "Alarme".to_string(),
        pin: "000000".to_string(),
        bridge_mode: AlarmBridgeMode::Proxy,
        zones_home: Some(zones_home()),
        zones_night: Some(zones_night()),
        zones_away: Some(zones_away()),
        auto_acknowledge: true,
        force_arm: true,
        force_arm_always: false,
            maintenance_code: String::new(),
        exposed_states: vec![
            "home".into(),
            "away".into(),
            "night".into(),
            "disarmed".into(),
        ],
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
        std::env::temp_dir().join("tydom_testkit_activity.json"),
    ));
    let tydom = Arc::new(TydomApi::new(tydom_cfg, activity));
    crate::alarm::AlarmWorkarounds::new(bridge, tydom, alarm_config)
}

/// Replay a parsed cdata:eventAlarm body's event name + zones the SAME way `push_router`
/// does (1-based normalization), returning `(event_name, zones_1based)`.
fn extract_event_alarm(body_json: &Value) -> (String, Vec<u32>) {
    let values = &body_json.as_array().unwrap()[0]["values"];
    let name = values["event"]["name"].as_str().unwrap().to_string();
    let zones: Vec<u32> = values["event"]["zones"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|z| z.get("id").and_then(|id| id.as_u64()).map(|i| i as u32 + 1))
                .collect()
        })
        .unwrap_or_default();
    (name, zones)
}

/// Parse a push frame, assert it's a cdata:eventAlarm, and return `(event_name, zones)`.
fn event_from_frame(frame: &str) -> (String, Vec<u32>) {
    let msg = TydomApi::parse_http_message_s(frame, false).expect("parse");
    assert_eq!(msg.headers.get(":method").map(String::as_str), Some("PUT"));
    assert!(msg.headers.get(":path").unwrap().contains("/cdata?name=eventAlarm"));
    let body: Value = serde_json::from_str(&msg.body).expect("body json");
    extract_event_alarm(&body)
}

/// Parse a data-push frame and return the `(name, value)` pairs the callback would emit.
fn data_from_frame(frame: &str) -> Vec<(String, Value)> {
    let msg = TydomApi::parse_http_message_s(frame, false).expect("parse");
    let body: Value = serde_json::from_str(&msg.body).expect("body json");
    body.as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["name"].as_str().unwrap().to_string(),
                item["value"].clone(),
            )
        })
        .collect()
}

use crate::alarm::state_machine::{transition, AlarmFsmState, AlarmInput};

// ── 3a. Parser replay on real wire frames ───────────────────────────────────

#[test]
fn parse_data_push_frame_yields_method_path_transac_body() {
    let frame = data_push_frame(DEVICE_ID, ENDPOINT_ID, &state_push::arm_night());
    let msg = TydomApi::parse_http_message_s(&frame, false).expect("parse");
    assert_eq!(msg.headers.get(":method").map(String::as_str), Some("PUT"));
    assert_eq!(
        msg.headers.get(":path").map(String::as_str),
        Some("/devices/1000000001/endpoints/1000000002/data")
    );
    assert_eq!(msg.status, 200);
    let body: Value = serde_json::from_str(&msg.body).expect("body json");
    assert!(body.is_array());
    // zone2 = ON is present in the ARM_NIGHT payload
    let has_zone2_on = body
        .as_array()
        .unwrap()
        .iter()
        .any(|i| i["name"] == "zone2State" && i["value"] == "ON");
    assert!(has_zone2_on, "ARM_NIGHT frame must carry zone2State=ON");
}

#[test]
fn parse_request_frame_extracts_transac_id() {
    let frame = request_frame("PUT", "/devices/1/endpoints/0/data", Some("abc123"), "[]");
    let msg = TydomApi::parse_http_message_s(&frame, false).expect("parse");
    assert_eq!(msg.transac_id.as_deref(), Some("abc123"));
}

#[test]
fn parse_response_frame_status_and_transac() {
    let frame = response_frame(200, "tid-42", "{}");
    let msg = TydomApi::parse_http_message_s(&frame, false).expect("parse");
    assert_eq!(msg.status, 200);
    assert_eq!(msg.transac_id.as_deref(), Some("tid-42"));
    // A response frame has no :method (it's an HTTP response, not a request)
    assert!(!msg.headers.contains_key(":method"));
}

#[test]
fn parse_event_alarm_frame_extracts_name_and_zones() {
    // ARM_NIGHT marcheZone with raw zones [0,1] → 1-based [1,2]
    let frame = event_alarm_frame(DEVICE_ID, ENDPOINT_ID, "marcheZone", &[0, 1]);
    let (name, zones) = event_from_frame(&frame);
    assert_eq!(name, "marcheZone");
    assert_eq!(zones, vec![1, 2]);
}

// ── 3b. Projection replay: real attribute JSON → ha_state / project_ha_state ─

#[test]
fn project_full_attrs_snapshot_is_armed_home() {
    // The captured full attribute set is an armed_home snapshot (alarmMode=ZONE, zone1=ON).
    let alarm = alarm_from_attrs(&full_alarm_attrs());
    assert_eq!(alarm.ha_state(), "armed_home");
    assert_eq!(
        alarm.project_ha_state(&zones_home(), &zones_night(), &zones_away()),
        ("armed_home", vec![])
    );
}

#[test]
fn project_each_captured_state() {
    let cfg_h = zones_home();
    let cfg_n = zones_night();
    let cfg_a = zones_away();

    let disarmed = alarm_from_attrs(&state_push::disarm());
    assert_eq!(disarmed.project_ha_state(&cfg_h, &cfg_n, &cfg_a).0, "disarmed");

    let home = alarm_from_attrs(&state_push::arm_home());
    assert_eq!(home.project_ha_state(&cfg_h, &cfg_n, &cfg_a).0, "armed_home");

    let night = alarm_from_attrs(&state_push::arm_night());
    assert_eq!(night.project_ha_state(&cfg_h, &cfg_n, &cfg_a).0, "armed_night");

    let away = alarm_from_attrs(&state_push::arm_away());
    assert_eq!(away.project_ha_state(&cfg_h, &cfg_n, &cfg_a).0, "armed_away");

    // TRIGGER: alarmSOS=true overrides everything → triggered
    let mut triggered = alarm_from_attrs(&state_push::arm_away());
    for (n, v) in &state_push::trigger() {
        triggered.update_from_tydom(n, v);
    }
    assert_eq!(triggered.project_ha_state(&cfg_h, &cfg_n, &cfg_a).0, "triggered");
}

// ── 3c. DFA replay of the real captured event sequences ─────────────────────

/// The highest-value test: replay the REAL cdata:eventAlarm sequence observed on
/// hardware through the pure DFA and assert every state matches ground truth.
///
/// disarmed → marcheZone(home) → marcheZone(night) → marcheTotale(away) → arret.
#[test]
fn dfa_replay_arm_disarm_sequence_matches_hardware() {
    use crate::alarm::state_machine::ZoneMode;

    let mut state = AlarmFsmState::Disarmed;

    let (s, _) = transition(state, AlarmInput::CdataArmedZone { mode: ZoneMode::Home });
    state = s;
    assert_eq!(state.ha_state(), "armed_home");

    let (s, _) = transition(state, AlarmInput::CdataArmedZone { mode: ZoneMode::Night });
    state = s;
    assert_eq!(state.ha_state(), "armed_night");

    let (s, _) = transition(state, AlarmInput::CdataArmedFull);
    state = s;
    assert_eq!(state.ha_state(), "armed_away");

    let (s, _) = transition(state, AlarmInput::CdataDisarmed);
    state = s;
    assert_eq!(state.ha_state(), "disarmed");
}

/// Trigger paths replay: intrusion, preAlarm, and the alarmSOS push fallback.
#[test]
fn dfa_replay_trigger_paths_match_hardware() {
    // Path 1: armed_home → intrusion → triggered → arret → disarmed
    let (s, _) = transition(AlarmFsmState::ArmedHome, AlarmInput::CdataIntrusion { zones: vec![1] });
    assert_eq!(s.ha_state(), "triggered");
    let (s, eff) = transition(s, AlarmInput::CdataDisarmed);
    assert_eq!(s.ha_state(), "disarmed");
    assert!(eff.iter().any(|e| matches!(e, crate::alarm::AlarmEffect::ClearTriggered)));

    // Path 2: armed_away → preAlarm → pending → intrusion → triggered
    let (s, _) = transition(AlarmFsmState::ArmedAway, AlarmInput::CdataPreAlarm { zones: vec![2] });
    assert_eq!(s.ha_state(), "pending");
    let (s, _) = transition(s, AlarmInput::CdataIntrusion { zones: vec![2] });
    assert_eq!(s.ha_state(), "triggered");

    // Path 3: alarmSOS push fallback (PANIC) → triggered, then alarmMode=OFF → disarmed
    let (s, _) = transition(AlarmFsmState::ArmedHome, AlarmInput::PushAlarmSos { active: true });
    assert_eq!(s.ha_state(), "triggered");
    let (s, _) = transition(s, AlarmInput::PushAlarmMode { raw: "OFF".into() });
    assert_eq!(s.ha_state(), "disarmed");
}

// ── 3d. classify_cdata_event replay against the REAL classifier ─────────────

// These tests build a real (light) `AlarmWorkarounds`; `Bridge::new` uses `tokio::spawn`,
// so they run on a Tokio runtime via `#[tokio::test]`.
#[tokio::test]
async fn classify_marchezone_home_vs_night_with_real_config() {
    let alarm = make_alarm_workarounds();

    // marcheZone with zones=[1] under config home=[1], night=[1,2] → Home
    let input = alarm.classify_cdata_event("marcheZone", vec![1]).unwrap();
    let (state, _) = transition(AlarmFsmState::Disarmed, input);
    assert_eq!(state.ha_state(), "armed_home");

    // marcheZone with zones=[1,2] → Night
    let input = alarm.classify_cdata_event("marcheZone", vec![1, 2]).unwrap();
    let (state, _) = transition(AlarmFsmState::Disarmed, input);
    assert_eq!(state.ha_state(), "armed_night");

    // marcheTotale → armed_away; arret → disarmed
    let input = alarm.classify_cdata_event("marcheTotale", vec![]).unwrap();
    let (state, _) = transition(AlarmFsmState::Disarmed, input);
    assert_eq!(state.ha_state(), "armed_away");

    let input = alarm.classify_cdata_event("arret", vec![]).unwrap();
    let (state, _) = transition(AlarmFsmState::ArmedAway, input);
    assert_eq!(state.ha_state(), "disarmed");
}

#[tokio::test]
async fn classify_unknown_event_is_parse_warning() {
    let alarm = make_alarm_workarounds();
    let input = alarm.classify_cdata_event("futureQuirk", vec![]).unwrap();
    assert!(matches!(input, AlarmInput::CdataUnknown { .. }));
}

// ── 3e. Full FakeTydom → parser → classify → DFA end-to-end ─────────────────

/// Drive a FakeTydom command, take its emitted push frames, parse them with the
/// production parser, classify with the real config, feed the DFA, and assert the
/// resulting HA state — an end-to-end replay with NO socket.
fn drive_scenario(fake: &mut FakeTydom, cmd: FakeCmd, start: AlarmFsmState) -> AlarmFsmState {
    let alarm = make_alarm_workarounds();
    let interaction = fake.apply(cmd);

    // Response frame always parses as a 200.
    let resp = TydomApi::parse_http_message_s(&interaction.response, false).expect("resp parse");
    assert_eq!(resp.status, 200);

    let mut state = start;
    for frame in &interaction.pushes {
        let msg = TydomApi::parse_http_message_s(frame, false).expect("push parse");
        let path = msg.headers.get(":path").cloned().unwrap_or_default();
        if path.contains("/cdata?name=eventAlarm") {
            let (name, zones) = event_from_frame(frame);
            if let Some(input) = alarm.classify_cdata_event(&name, zones) {
                let (s, _) = transition(state, input);
                state = s;
            }
        }
        // data-push frames update MqttAlarm attrs; the DFA is driven by the cdata events
        // here (the authoritative path). We still assert the data frame parses cleanly.
        else if path.ends_with("/data") {
            let _ = data_from_frame(frame);
        }
    }
    state
}

#[tokio::test]
async fn e2e_fake_arm_night_from_disarmed() {
    let mut fake = FakeTydom::disarmed();
    let state = drive_scenario(&mut fake, FakeCmd::ArmZones(vec![1, 2]), AlarmFsmState::Disarmed);
    assert_eq!(state.ha_state(), "armed_night");
}

#[tokio::test]
async fn e2e_fake_arm_home_from_disarmed() {
    let mut fake = FakeTydom::disarmed();
    let state = drive_scenario(&mut fake, FakeCmd::ArmZones(vec![1]), AlarmFsmState::Disarmed);
    assert_eq!(state.ha_state(), "armed_home");
}

#[tokio::test]
async fn e2e_fake_arm_away_then_disarm() {
    let mut fake = FakeTydom::disarmed();
    let s = drive_scenario(&mut fake, FakeCmd::ArmAway, AlarmFsmState::Disarmed);
    assert_eq!(s.ha_state(), "armed_away");
    let s = drive_scenario(&mut fake, FakeCmd::Disarm, s);
    assert_eq!(s.ha_state(), "disarmed");
}

#[tokio::test]
async fn e2e_fake_panic_then_disarm() {
    let mut fake = FakeTydom::disarmed();
    let s = drive_scenario(&mut fake, FakeCmd::ArmZones(vec![1]), AlarmFsmState::Disarmed);
    assert_eq!(s.ha_state(), "armed_home");
    // PANIC emits a cdata:eventAlarm intrusion → triggered.
    let s = drive_scenario(&mut fake, FakeCmd::Panic, s);
    assert_eq!(s.ha_state(), "triggered");
    let s = drive_scenario(&mut fake, FakeCmd::Disarm, s);
    assert_eq!(s.ha_state(), "disarmed");
}

/// Every captured cdata:eventAlarm name classifies to a NON-`None` FSM input, and only
/// unknown names produce `CdataUnknown`. Guards against a silent classifier regression.
#[tokio::test]
async fn all_captured_event_names_classify() {
    let alarm = make_alarm_workarounds();
    for name in CDATA_EVENT_NAMES {
        let input = alarm
            .classify_cdata_event(name, vec![1])
            .unwrap_or_else(|| panic!("event {} must classify", name));
        assert!(
            !matches!(input, AlarmInput::CdataUnknown { .. }),
            "captured event {} must be a known FSM input",
            name
        );
    }
}

// ── 3f. Hardware invariants encoded in FakeTydom ────────────────────────────

#[test]
fn invariant_refresh_all_produces_no_push() {
    let mut fake = FakeTydom::disarmed();
    let it = fake.apply(FakeCmd::RefreshAll);
    assert!(it.pushes.is_empty(), "refresh_all must not push when nothing changed");
    // and still a valid 200 response
    let msg = TydomApi::parse_http_message_s(&it.response, false).unwrap();
    assert_eq!(msg.status, 200);
}

#[test]
fn invariant_ack_produces_no_push() {
    let mut fake = FakeTydom::disarmed();
    let it = fake.apply(FakeCmd::Ack);
    assert!(it.pushes.is_empty(), "ackEventCmd must not push a state change");
    let msg = TydomApi::parse_http_message_s(&it.response, false).unwrap();
    assert_eq!(msg.status, 200);
}

#[test]
fn invariant_zonecmd_adds_zones_not_replaces() {
    let mut fake = FakeTydom::disarmed();
    // Arm night (zones 1,2)
    let _ = fake.apply(FakeCmd::ArmZones(vec![1, 2]));
    // Now send zoneCmd [1] — hardware ADDS, does not remove zone2 → stays armed_night.
    let it = fake.apply(FakeCmd::ArmZones(vec![1]));
    let (name, zones) = event_from_frame(&it.pushes[1]);
    assert_eq!(name, "marcheZone");
    assert_eq!(zones, vec![1, 2], "zoneCmd[1] from night must keep zone2 (adds, not replaces)");
}

#[test]
fn invariant_zonecmd_ignored_when_alarm_mode_on() {
    let mut fake = FakeTydom::disarmed();
    // Full arm (alarmMode=ON)
    let _ = fake.apply(FakeCmd::ArmAway);
    // zoneCmd is silently ignored when alarmMode=ON: 200 OK, no push.
    let it = fake.apply(FakeCmd::ArmZones(vec![1]));
    assert!(
        it.pushes.is_empty(),
        "zoneCmd must be silently ignored (no push) when alarmMode=ON"
    );
    let msg = TydomApi::parse_http_message_s(&it.response, false).unwrap();
    assert_eq!(msg.status, 200, "still returns 200 OK");
}

#[test]
fn invariant_night_to_home_impossible_directly() {
    // From armed_night, zoneCmd[1] cannot reduce to armed_home (zone2 stays ON) —
    // the transition requires a full disarm + re-arm (handled by the bridge watchdog).
    let mut fake = FakeTydom::disarmed();
    let _ = fake.apply(FakeCmd::ArmZones(vec![1, 2])); // night
    let it = fake.apply(FakeCmd::ArmZones(vec![1])); // attempt home
    let (_, zones) = event_from_frame(&it.pushes[1]);
    assert_ne!(zones, vec![1], "NIGHT→HOME direct is impossible (zone2 not removed)");

    // But disarm → re-arm home works.
    let _ = fake.apply(FakeCmd::Disarm);
    let it = fake.apply(FakeCmd::ArmZones(vec![1]));
    let (_, zones) = event_from_frame(&it.pushes[1]);
    assert_eq!(zones, vec![1], "disarm+rearm reaches armed_home");
}

// ── 3g. Chunked / UTF-8 decode path (v1.0.195 regression) ───────────────────

/// Positive path: a chunked body with an accented French device name split at a
/// NORMAL byte boundary decodes to the exact content, accents intact.
#[test]
fn chunked_decode_accented_name_normal_boundary() {
    let content = r#"[{"name":"Grande Pièce Été"}]"#;
    let bytes = content.as_bytes();
    let mid = 10; // safe ASCII boundary (inside "Grande")
    assert!(content.is_char_boundary(mid));
    let (a, b) = content.split_at(mid);
    let framed = format!(
        "{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        a.len(),
        a,
        b.len(),
        b
    );
    let _ = bytes; // documents the source content
    let decoded = TydomApi::clean_tydom_body_s(&framed);
    assert_eq!(decoded, content, "accented name must survive chunk reassembly");
}

/// Regression for the v1.0.195 panic: a chunk size that lands MID multi-byte UTF-8
/// character. In production the raw WS bytes go through `from_utf8_lossy` before
/// `clean_tydom_body_s`; a chunk boundary that split an `é` (0xC3 0xA9) leaves lone
/// bytes that lossy-decode to multi-byte U+FFFD, so the chunk-declared size no longer
/// aligns to a char boundary. The old string-slicing decoder panicked here; the
/// byte-based decoder must not.
#[test]
fn chunked_decode_split_multibyte_char_no_panic() {
    // Original Tydom frame bytes with a chunk boundary INSIDE the first 'é' of "Été".
    let part1: &[u8] = b"[{\"name\":\"B\xC3"; // ends on the first byte of 'é'
    let part2: &[u8] = b"\xA9b\xC3\xA9\"}]"; // resumes on the second byte of 'é'

    let mut raw: Vec<u8> = Vec::new();
    raw.extend_from_slice(format!("{:x}\r\n", part1.len()).as_bytes());
    raw.extend_from_slice(part1);
    raw.extend_from_slice(b"\r\n");
    raw.extend_from_slice(format!("{:x}\r\n", part2.len()).as_bytes());
    raw.extend_from_slice(part2);
    raw.extend_from_slice(b"\r\n0\r\n\r\n");

    // The message pump converts binary WS frames via from_utf8_lossy BEFORE decoding.
    let body_str = String::from_utf8_lossy(&raw).to_string();

    // Must not panic (old code did on the non-char-boundary slice).
    let decoded = TydomApi::clean_tydom_body_s(&body_str);
    assert!(decoded.contains("name"), "decoded body must still contain the JSON key");
}
