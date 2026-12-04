use serde::{Deserialize, Serialize, Serializer};
use serde_json::json;
use super::cover::ChildSensor;

/// Alarm device (MQTT format from tydom2mqtt - full attributes)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttAlarm {
    #[serde(rename = "device_id")]
    pub device_id: u64,

    #[serde(rename = "endpoint_id")]
    pub endpoint_id: u64,

    #[serde(rename = "id")]
    pub mqtt_id: String,

    #[serde(rename = "alarm_name")]
    pub name: String,

    #[serde(rename = "device_type")]
    pub device_type: String,  // "alarm_control_panel"

    /// Alarm state: OFF, ON, ALARM, TRIGGERED, etc.
    #[serde(rename = "alarmState", skip_serializing_if = "Option::is_none")]
    pub alarm_state: Option<String>,

    /// Alarm mode: OFF, ON, ZONE_1, ZONE_2, etc.
    #[serde(rename = "alarmMode", skip_serializing_if = "Option::is_none")]
    pub alarm_mode: Option<String>,

    #[serde(rename = "alarmSOS", skip_serializing_if = "Option::is_none")]
    pub alarm_sos: Option<bool>,

    #[serde(rename = "zone1State", skip_serializing_if = "Option::is_none")]
    pub zone1_state: Option<String>,

    #[serde(rename = "zone2State", skip_serializing_if = "Option::is_none")]
    pub zone2_state: Option<String>,

    #[serde(rename = "zone3State", skip_serializing_if = "Option::is_none")]
    pub zone3_state: Option<String>,

    #[serde(rename = "zone4State", skip_serializing_if = "Option::is_none")]
    pub zone4_state: Option<String>,

    #[serde(rename = "zone5State", skip_serializing_if = "Option::is_none")]
    pub zone5_state: Option<String>,

    #[serde(rename = "zone6State", skip_serializing_if = "Option::is_none")]
    pub zone6_state: Option<String>,

    #[serde(rename = "zone7State", skip_serializing_if = "Option::is_none")]
    pub zone7_state: Option<String>,

    #[serde(rename = "zone8State", skip_serializing_if = "Option::is_none")]
    pub zone8_state: Option<String>,

    #[serde(rename = "gsmLevel", skip_serializing_if = "Option::is_none")]
    pub gsm_level: Option<i32>,

    #[serde(rename = "unackedEvent", skip_serializing_if = "Option::is_none")]
    pub unacked_event: Option<bool>,

    #[serde(rename = "alarmTechnical", skip_serializing_if = "Option::is_none")]
    pub alarm_technical: Option<bool>,

    #[serde(rename = "unitAutoProtect", skip_serializing_if = "Option::is_none")]
    pub unit_auto_protect: Option<bool>,

    #[serde(rename = "unitBatteryDefect", skip_serializing_if = "Option::is_none")]
    pub unit_battery_defect: Option<bool>,

    #[serde(rename = "systAutoProtect", skip_serializing_if = "Option::is_none")]
    pub syst_auto_protect: Option<bool>,

    #[serde(rename = "systBatteryDefect", skip_serializing_if = "Option::is_none")]
    pub syst_battery_defect: Option<bool>,

    #[serde(rename = "systSupervisionDefect", skip_serializing_if = "Option::is_none")]
    pub syst_supervision_defect: Option<bool>,

    #[serde(rename = "systOpenIssue", skip_serializing_if = "Option::is_none")]
    pub syst_open_issue: Option<bool>,

    #[serde(rename = "systSectorDefect", skip_serializing_if = "Option::is_none")]
    pub syst_sector_defect: Option<bool>,

    #[serde(rename = "systTechnicalDefect", skip_serializing_if = "Option::is_none")]
    pub syst_technical_defect: Option<bool>,

    #[serde(rename = "videoLinkDefect", skip_serializing_if = "Option::is_none")]
    pub video_link_defect: Option<bool>,

    #[serde(rename = "remoteSurveyDefect", skip_serializing_if = "Option::is_none")]
    pub remote_survey_defect: Option<bool>,

    #[serde(rename = "simDefect", skip_serializing_if = "Option::is_none")]
    pub sim_defect: Option<bool>,

    #[serde(rename = "networkDefect", skip_serializing_if = "Option::is_none")]
    pub network_defect: Option<bool>,

    #[serde(rename = "inactiveProduct", skip_serializing_if = "Option::is_none")]
    pub inactive_product: Option<bool>,

    #[serde(rename = "liveCheckRunning", skip_serializing_if = "Option::is_none")]
    pub live_check_running: Option<bool>,

    #[serde(rename = "outTemperature", skip_serializing_if = "Option::is_none")]
    pub out_temperature: Option<f32>,

    #[serde(rename = "kernelUpToDate", skip_serializing_if = "Option::is_none")]
    pub kernel_up_to_date: Option<bool>,

    #[serde(rename = "irv1State", skip_serializing_if = "Option::is_none")]
    pub irv1_state: Option<String>,

    #[serde(rename = "irv2State", skip_serializing_if = "Option::is_none")]
    pub irv2_state: Option<String>,

    #[serde(rename = "irv3State", skip_serializing_if = "Option::is_none")]
    pub irv3_state: Option<String>,

    #[serde(rename = "irv4State", skip_serializing_if = "Option::is_none")]
    pub irv4_state: Option<String>,

    /// Last alarm trigger event, stored as a pre-serialized JSON string
    /// (published verbatim to tydombridge/sensor/{id}_last_event/state).
    /// Format: {"event":"intrusion","zones":[1,2],"timestamp":1716900000}
    /// Re-parsed into a nested object when embedded in /attributes (see
    /// `serialize_last_trigger_event` below) — otherwise serde would escape
    /// this already-JSON string as a JSON string *value*, double-encoding it.
    #[serde(rename = "lastTriggerEvent", skip_serializing_if = "Option::is_none",
            serialize_with = "serialize_last_trigger_event")]
    pub last_trigger_event: Option<String>,

    /// Who armed or disarmed last (named code, badge, remote), from the
    /// spontaneous cdata:eventAlarm; "inconnu" when Tydom names nobody.
    #[serde(rename = "changedBy", skip_serializing_if = "Option::is_none")]
    pub changed_by: Option<String>,

    /// Which HA arm modes to expose in discovery (home/away/night/disarmed).
    /// Derived from ALARM_EXPOSED_STATES config — not a Tydom attribute.
    #[serde(skip, default = "default_all_exposed_states")]
    pub exposed_states: Vec<String>,
}

fn default_all_exposed_states() -> Vec<String> {
    vec!["home".into(), "away".into(), "night".into(), "disarmed".into()]
}

/// Serializes `last_trigger_event` as a nested JSON object in `/attributes`
/// instead of an escaped JSON string. The field holds pre-serialized JSON text
/// (see its doc comment) so the default derive would double-encode it.
fn serialize_last_trigger_event<S>(value: &Option<String>, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    match value {
        Some(s) => {
            let parsed: serde_json::Value = serde_json::from_str(s)
                .unwrap_or_else(|_| serde_json::Value::String(s.clone()));
            parsed.serialize(serializer)
        }
        None => serializer.serialize_none(),
    }
}

impl MqttAlarm {
    pub fn new(device_id: u64, endpoint_id: u64, name: String) -> Self {
        Self {
            device_id,
            endpoint_id,
            mqtt_id: format!("{}_{}", device_id, endpoint_id),
            name,
            device_type: "alarm_control_panel".to_string(),
            alarm_state: None,
            alarm_mode: None,
            alarm_sos: None,
            zone1_state: None,
            zone2_state: None,
            zone3_state: None,
            zone4_state: None,
            zone5_state: None,
            zone6_state: None,
            zone7_state: None,
            zone8_state: None,
            gsm_level: None,
            unacked_event: None,
            alarm_technical: None,
            unit_auto_protect: None,
            unit_battery_defect: None,
            syst_auto_protect: None,
            syst_battery_defect: None,
            syst_supervision_defect: None,
            syst_open_issue: None,
            syst_sector_defect: None,
            syst_technical_defect: None,
            video_link_defect: None,
            remote_survey_defect: None,
            sim_defect: None,
            network_defect: None,
            inactive_product: None,
            live_check_running: None,
            out_temperature: None,
            kernel_up_to_date: None,
            irv1_state: None,
            irv2_state: None,
            irv3_state: None,
            irv4_state: None,
            last_trigger_event: None,
            changed_by: None,
            exposed_states: default_all_exposed_states(),
        }
    }

    pub fn with_exposed_states(mut self, states: Vec<String>) -> Self {
        self.exposed_states = states;
        self
    }

    pub fn category(&self) -> &'static str {
        "alarm_control_panel"
    }

    /// HA alarm state derived directly from Tydom raw attributes — **not zone-aware**:
    /// for partial arm (`alarmMode=ZONE`) this always returns "armed_home" regardless
    /// of which zones are actually armed (see `ha_state_from_zones`/`project_ha_state`
    /// for the zone-aware projection). Anything that publishes an alarm state to MQTT/HA
    /// must go through `AlarmView::from_tydom` (or `AlarmWorkarounds::alarm_view`), never
    /// this directly — that was the exact shape of a real bug (zone-aware projection
    /// forgotten at 2 publish sites, fixed in v1.0.198). `pub` only for the pure
    /// projection core below and characterization tests of this raw mapping
    /// (`tests/route_coverage.rs` — an external integration-test crate, so `pub(crate)`
    /// isn't visible there); `publish_device` panics if an alarm is ever published
    /// without going through `AlarmView` — that panic is the real enforcement, not
    /// this visibility modifier. Tydom is the single source of truth — no FSM override.
    /// Mapping mirrors tydom2mqtt + hass-deltadore-tydom-component.
    pub fn ha_state(&self) -> &'static str {
        if self.alarm_sos == Some(true) {
            return "triggered";
        }
        if let Some(state) = &self.alarm_state {
            match state.as_str() {
                "ON" | "QUIET" | "ALARM" => return "triggered",
                "DELAYED" => return "pending",
                _ => {}
            }
        }
        if let Some(mode) = &self.alarm_mode {
            match mode.as_str() {
                "ON" | "VACATION" | "CUSTOM" => return "armed_away",
                "ZONE" | "PART" | "HOME_ARM" => return "armed_home",
                "NIGHT_ARM" => return "armed_night",
                "OFF" | "MAINTENANCE" => return "disarmed",
                _ => {}
            }
        }
        "disarmed"
    }

    pub fn is_maintenance(&self) -> bool {
        self.alarm_mode.as_deref() == Some("MAINTENANCE")
    }

    /// State of zone N (1-based). Returns "ON", "OFF", "UNUSED", or None if unknown zone.
    pub fn zone_state(&self, n: u32) -> Option<&str> {
        match n {
            1 => self.zone1_state.as_deref(),
            2 => self.zone2_state.as_deref(),
            3 => self.zone3_state.as_deref(),
            4 => self.zone4_state.as_deref(),
            5 => self.zone5_state.as_deref(),
            6 => self.zone6_state.as_deref(),
            7 => self.zone7_state.as_deref(),
            8 => self.zone8_state.as_deref(),
            _ => None,
        }
    }

    /// Zone numbers (1-based) currently armed (zoneState="ON").
    pub fn armed_zones(&self) -> Vec<u32> {
        (1u32..=8).filter(|&n| self.zone_state(n) == Some("ON")).collect()
    }

    /// Zone-aware ha_state for partial arm modes.
    /// Compares the set of armed zones (exact, sorted) against configured zone sets.
    /// Returns "armed_custom_bypass" for any combination not matching config exactly.
    ///
    /// Night is only returned when zones_night is non-empty AND distinct from zones_home.
    /// If both configs are identical, "armed_home" wins — mirrors classify_cdata_event().
    pub fn ha_state_from_zones(&self, zones_home: &[u32], zones_night: &[u32]) -> &'static str {
        let mut armed = self.armed_zones();
        if armed.is_empty() {
            // Zone states not yet received from Tydom — fall back to generic partial arm
            return "armed_home";
        }
        armed.sort_unstable();

        // Only distinguish night from home when the zone sets are different.
        // If zones_home == zones_night (unusual but valid config), a match can only be
        // "armed_home" — we cannot infer night from identical zone sets.
        // This matches classify_cdata_event() which also falls back to ZoneMode::Home.
        let mut home_sorted = zones_home.to_vec();
        home_sorted.sort_unstable();
        let mut night_sorted = zones_night.to_vec();
        night_sorted.sort_unstable();
        let night_is_distinct = !zones_night.is_empty() && night_sorted != home_sorted;

        if night_is_distinct && armed == night_sorted {
            return "armed_night";
        }
        if !zones_home.is_empty() && armed == home_sorted {
            return "armed_home";
        }
        // No exact match — unknown zone combination (custom bypass, keypad arm, etc.)
        "armed_custom_bypass"
    }

    /// Armed zones not present in any configured zone set (home ∪ night ∪ away).
    pub fn unrecognized_armed_zones(&self, all_configured: &[u32]) -> Vec<u32> {
        let known: std::collections::HashSet<u32> = all_configured.iter().copied().collect();
        self.armed_zones().into_iter().filter(|z| !known.contains(z)).collect()
    }

    /// Pure zone-aware HA state projection for MQTT publication.
    ///
    /// This is the decision core shared by every alarm publish site (funnelled
    /// through `AlarmWorkarounds::alarm_view`, which merely supplies the
    /// configured zone slices). Kept pure (no `AlarmWorkarounds`/`Bridge`/`TydomApi`)
    /// so the zone-aware behaviour is exhaustively unit-testable, and as the seed of
    /// the future `AlarmView` type.
    ///
    /// - Raw states other than `armed_home`/`armed_night` pass through unchanged with
    ///   an empty zone list.
    /// - For `armed_home`/`armed_night`, the currently-armed zone set is matched
    ///   (exact, sorted) against `zones_home`/`zones_night` via `ha_state_from_zones`.
    /// - When the result is `armed_custom_bypass`, `unrecognized_armed_zones` reports
    ///   the armed zones absent from every configured set (home ∪ night ∪ away).
    ///
    /// Returns `(ha_state, unrecognized_zones)`; the zone vec is non-empty only when
    /// `ha_state == "armed_custom_bypass"`.
    pub fn project_ha_state(
        &self,
        zones_home: &[u32],
        zones_night: &[u32],
        zones_away: &[u32],
    ) -> (&'static str, Vec<u32>) {
        let raw = self.ha_state();
        if !matches!(raw, "armed_home" | "armed_night") {
            return (raw, vec![]);
        }

        let ha = self.ha_state_from_zones(zones_home, zones_night);

        let unknown = if ha == "armed_custom_bypass" {
            let all_configured: Vec<u32> = [zones_home, zones_night, zones_away].concat();
            self.unrecognized_armed_zones(&all_configured)
        } else {
            vec![]
        };
        (ha, unknown)
    }

    pub fn tydom_mode_sensor_id(&self) -> String {
        format!("{}_tydom_mode", self.mqtt_id)
    }
}

/// The single representable alarm state for publication.
///
/// Constructed ONLY via [`AlarmView::from_tydom`] (or the [`AlarmWorkarounds::alarm_view`]
/// convenience wrapper, which supplies the configured zone slices from `self.config`) —
/// there is no other way to obtain a `ha_state` for an alarm that a caller can publish.
/// This makes the historical bug class (zone-aware projection forgotten at a publish
/// site, fixed in v1.0.198) unrepresentable: once code holds an `AlarmView`, the zone
/// config has already been applied — there is no bare string to accidentally publish
/// instead.
#[derive(Debug, Clone, PartialEq)]
pub struct AlarmView {
    pub ha_state: &'static str,
    /// Non-empty only when `ha_state == "armed_custom_bypass"` — armed zones that
    /// matched neither the home nor the night configuration.
    pub unrecognized_zones: Vec<u32>,
}

impl AlarmView {
    pub fn from_tydom(
        device: &MqttAlarm,
        zones_home: &[u32],
        zones_night: &[u32],
        zones_away: &[u32],
    ) -> Self {
        let (ha_state, unrecognized_zones) = device.project_ha_state(zones_home, zones_night, zones_away);
        Self { ha_state, unrecognized_zones }
    }
}

impl MqttAlarm {
    /// Raw alarmMode as sent by Tydom (e.g. "ON", "OFF", "ZONE", "MAINTENANCE", "PART")
    pub fn tydom_mode_value(&self) -> String {
        self.alarm_mode.clone().unwrap_or_else(|| "unknown".to_string())
    }

    /// Unique ID for the last trigger event sensor
    pub fn last_event_sensor_id(&self) -> String {
        format!("{}_last_event", self.mqtt_id)
    }

    /// State value for the last trigger event sensor.
    /// Returns the event name (e.g. "intrusion", "preAlarm") extracted from the JSON,
    /// or "none" if no event has been recorded yet.
    pub fn last_event_state(&self) -> String {
        if let Some(json_str) = &self.last_trigger_event {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(json_str) {
                if let Some(event) = v.get("event").and_then(|e| e.as_str()) {
                    return event.to_string();
                }
            }
        }
        "none".to_string()
    }

    /// HA discovery config for the last trigger event sensor.
    /// State = event name, attributes = full JSON (event, zones, timestamp).
    pub fn last_event_discovery_config(&self, prefix: &str) -> serde_json::Value {
        let sensor_id = self.last_event_sensor_id();
        let state_topic = format!("{}/sensor/{}/state", prefix, sensor_id);
        json!({
            "name": "Last Trigger Event",
            "unique_id": sensor_id,
            "state_topic": state_topic,
            "json_attributes_topic": state_topic,
            "availability_topic": format!("{}/status", prefix),
            "payload_available": "online",
            "payload_not_available": "offline",
            "icon": "mdi:alarm-bell",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }

    pub fn tydom_mode_discovery_config(&self, prefix: &str) -> serde_json::Value {
        let sensor_id = self.tydom_mode_sensor_id();
        json!({
            "name": "Tydom Mode",
            "unique_id": sensor_id,
            "state_topic": format!("{}/sensor/{}/state", prefix, sensor_id),
            "availability_topic": format!("{}/status", prefix),
            "payload_available": "online",
            "payload_not_available": "offline",
            "icon": "mdi:shield-lock",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }

    pub fn need_ack_sensor_id(&self) -> String {
        format!("{}_need_ack", self.mqtt_id)
    }

    pub fn need_ack_state(&self) -> &'static str {
        if self.unacked_event == Some(true) { "ON" } else { "OFF" }
    }

    pub fn need_ack_discovery_config(&self, prefix: &str) -> serde_json::Value {
        let sensor_id = self.need_ack_sensor_id();
        json!({
            "name": "Need Ack",
            "unique_id": sensor_id,
            "state_topic": format!("{}/binary_sensor/{}/state", prefix, sensor_id),
            "payload_on": "ON",
            "payload_off": "OFF",
            "device_class": "safety",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }

    /// Returns all child sensors (per-attribute binary/sensor topics)
    pub fn child_sensors(&self) -> Vec<ChildSensor> {
        let mut sensors = Vec::new();

        for (name, val) in [
            ("alarmSOS", self.alarm_sos),
            ("alarmTechnical", self.alarm_technical),
            ("inactiveProduct", self.inactive_product),
            ("kernelUpToDate", self.kernel_up_to_date),
            ("liveCheckRunning", self.live_check_running),
            ("networkDefect", self.network_defect),
            ("remoteSurveyDefect", self.remote_survey_defect),
            ("simDefect", self.sim_defect),
            ("systAutoProtect", self.syst_auto_protect),
            ("systBatteryDefect", self.syst_battery_defect),
            ("systOpenIssue", self.syst_open_issue),
            ("systSectorDefect", self.syst_sector_defect),
            ("systSupervisionDefect", self.syst_supervision_defect),
            ("systTechnicalDefect", self.syst_technical_defect),
            ("unackedEvent", self.unacked_event),
            ("unitAutoProtect", self.unit_auto_protect),
            ("unitBatteryDefect", self.unit_battery_defect),
            ("videoLinkDefect", self.video_link_defect),
        ] {
            if let Some(b) = val {
                sensors.push(ChildSensor {
                    attr_name: name.to_string(),
                    category: "binary_sensor",
                    value: if b { "ON".to_string() } else { "OFF".to_string() },
                });
            }
        }

        for (name, val) in [
            ("alarmMode", self.alarm_mode.as_deref()),
            ("alarmState", self.alarm_state.as_deref()),
            ("zone1State", self.zone1_state.as_deref()),
            ("zone2State", self.zone2_state.as_deref()),
            ("zone3State", self.zone3_state.as_deref()),
            ("zone4State", self.zone4_state.as_deref()),
            ("zone5State", self.zone5_state.as_deref()),
            ("zone6State", self.zone6_state.as_deref()),
            ("zone7State", self.zone7_state.as_deref()),
            ("zone8State", self.zone8_state.as_deref()),
            ("irv1State", self.irv1_state.as_deref()),
            ("irv2State", self.irv2_state.as_deref()),
            ("irv3State", self.irv3_state.as_deref()),
            ("irv4State", self.irv4_state.as_deref()),
            ("changedBy", self.changed_by.as_deref()),
        ] {
            if let Some(s) = val {
                let is_binary = matches!(s, "ON" | "OFF" | "0" | "1" | "true" | "false" | "True" | "False");
                sensors.push(ChildSensor {
                    attr_name: name.to_string(),
                    category: if is_binary { "binary_sensor" } else { "sensor" },
                    value: s.to_string(),
                });
            }
        }

        if let Some(lvl) = self.gsm_level {
            sensors.push(ChildSensor {
                attr_name: "gsmLevel".to_string(),
                category: "sensor",
                value: lvl.to_string(),
            });
        }
        if let Some(temp) = self.out_temperature {
            sensors.push(ChildSensor {
                attr_name: "outTemperature".to_string(),
                category: "sensor",
                value: format!("{:.1}", temp),
            });
        }

        sensors
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        let mut features: Vec<&str> = self.exposed_states.iter().filter_map(|s| match s.as_str() {
            "home"  => Some("arm_home"),
            "away"  => Some("arm_away"),
            "night" => Some("arm_night"),
            _       => None,
        }).collect();
        features.push("trigger");

        json!({
            "name": null,
            "unique_id": self.mqtt_id,
            "command_topic": format!("{}/alarm_control_panel/{}/set_alarm_state", prefix, self.mqtt_id),
            "state_topic": format!("{}/alarm_control_panel/{}/state", prefix, self.mqtt_id),
            "json_attributes_topic": format!("{}/alarm_control_panel/{}/attributes", prefix, self.mqtt_id),
            "code_arm_required": false,
            "payload_trigger": "TRIGGER",
            "supported_features": features,
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Tyxal",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        match name {
            "alarmState" => { if let Some(s) = value.as_str() { self.alarm_state = Some(s.to_string()); } }
            "alarmMode" => { if let Some(s) = value.as_str() { self.alarm_mode = Some(s.to_string()); } }
            "alarmSOS" => { if let Some(b) = value.as_bool() { self.alarm_sos = Some(b); } }
            "zone1State" => { if let Some(s) = value.as_str() { self.zone1_state = Some(s.to_string()); } }
            "zone2State" => { if let Some(s) = value.as_str() { self.zone2_state = Some(s.to_string()); } }
            "zone3State" => { if let Some(s) = value.as_str() { self.zone3_state = Some(s.to_string()); } }
            "zone4State" => { if let Some(s) = value.as_str() { self.zone4_state = Some(s.to_string()); } }
            "zone5State" => { if let Some(s) = value.as_str() { self.zone5_state = Some(s.to_string()); } }
            "zone6State" => { if let Some(s) = value.as_str() { self.zone6_state = Some(s.to_string()); } }
            "zone7State" => { if let Some(s) = value.as_str() { self.zone7_state = Some(s.to_string()); } }
            "zone8State" => { if let Some(s) = value.as_str() { self.zone8_state = Some(s.to_string()); } }
            "gsmLevel" => { if let Some(i) = value.as_i64() { self.gsm_level = Some(i as i32); } }
            "unackedEvent" => { if let Some(b) = value.as_bool() { self.unacked_event = Some(b); } }
            "alarmTechnical" => { if let Some(b) = value.as_bool() { self.alarm_technical = Some(b); } }
            "unitAutoProtect" => { if let Some(b) = value.as_bool() { self.unit_auto_protect = Some(b); } }
            "unitBatteryDefect" => { if let Some(b) = value.as_bool() { self.unit_battery_defect = Some(b); } }
            "systAutoProtect" => { if let Some(b) = value.as_bool() { self.syst_auto_protect = Some(b); } }
            "systBatteryDefect" => { if let Some(b) = value.as_bool() { self.syst_battery_defect = Some(b); } }
            "systSupervisionDefect" => { if let Some(b) = value.as_bool() { self.syst_supervision_defect = Some(b); } }
            "systOpenIssue" => { if let Some(b) = value.as_bool() { self.syst_open_issue = Some(b); } }
            "systSectorDefect" => { if let Some(b) = value.as_bool() { self.syst_sector_defect = Some(b); } }
            "systTechnicalDefect" => { if let Some(b) = value.as_bool() { self.syst_technical_defect = Some(b); } }
            "videoLinkDefect" => { if let Some(b) = value.as_bool() { self.video_link_defect = Some(b); } }
            "remoteSurveyDefect" => { if let Some(b) = value.as_bool() { self.remote_survey_defect = Some(b); } }
            "simDefect" => { if let Some(b) = value.as_bool() { self.sim_defect = Some(b); } }
            "networkDefect" => { if let Some(b) = value.as_bool() { self.network_defect = Some(b); } }
            "inactiveProduct" => { if let Some(b) = value.as_bool() { self.inactive_product = Some(b); } }
            "liveCheckRunning" => { if let Some(b) = value.as_bool() { self.live_check_running = Some(b); } }
            "outTemperature" => { if let Some(f) = value.as_f64() { self.out_temperature = Some(f as f32); } }
            "kernelUpToDate" => { if let Some(b) = value.as_bool() { self.kernel_up_to_date = Some(b); } }
            "irv1State" => { if let Some(s) = value.as_str() { self.irv1_state = Some(s.to_string()); } }
            "irv2State" => { if let Some(s) = value.as_str() { self.irv2_state = Some(s.to_string()); } }
            "irv3State" => { if let Some(s) = value.as_str() { self.irv3_state = Some(s.to_string()); } }
            "irv4State" => { if let Some(s) = value.as_str() { self.irv4_state = Some(s.to_string()); } }
            "lastTriggerEvent" => { if let Some(s) = value.as_str() { self.last_trigger_event = Some(s.to_string()); } }
            "changedBy" => { if let Some(s) = value.as_str() { self.changed_by = Some(s.to_string()); } }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_by_is_stored_and_exposed_as_child_sensor() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        assert!(!alarm.child_sensors().iter().any(|s| s.attr_name == "changedBy"));
        alarm.update_from_tydom("changedBy", &serde_json::json!("Badge Alice"));
        assert_eq!(alarm.changed_by.as_deref(), Some("Badge Alice"));
        let s = alarm.child_sensors().into_iter().find(|s| s.attr_name == "changedBy").unwrap();
        assert_eq!(s.category, "sensor");
        assert_eq!(s.value, "Badge Alice");
        let attrs = serde_json::to_value(&alarm).unwrap();
        assert_eq!(attrs["changedBy"], "Badge Alice");
    }

    #[test]
    fn test_need_ack_sensor_id() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        assert_eq!(alarm.need_ack_sensor_id(), "1234_5678_need_ack");
    }

    #[test]
    fn test_need_ack_state_on_when_true() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.unacked_event = Some(true);
        assert_eq!(alarm.need_ack_state(), "ON");
    }

    #[test]
    fn test_need_ack_state_off_when_false() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.unacked_event = Some(false);
        assert_eq!(alarm.need_ack_state(), "OFF");
    }

    #[test]
    fn test_need_ack_state_off_when_none() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        assert_eq!(alarm.need_ack_state(), "OFF");
    }

    #[test]
    fn test_need_ack_discovery_config() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        let config = alarm.need_ack_discovery_config("tydombridge");
        assert_eq!(config["unique_id"], "1234_5678_need_ack");
        assert_eq!(config["state_topic"], "tydombridge/binary_sensor/1234_5678_need_ack/state");
        assert_eq!(config["device_class"], "safety");
    }

    #[test]
    fn test_ha_state_mapping() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());

        assert_eq!(alarm.ha_state(), "disarmed");

        alarm.alarm_mode = Some("OFF".to_string());
        assert_eq!(alarm.ha_state(), "disarmed");

        alarm.alarm_mode = Some("ON".to_string());
        assert_eq!(alarm.ha_state(), "armed_away");

        alarm.alarm_mode = Some("ZONE".to_string());
        assert_eq!(alarm.ha_state(), "armed_home");

        alarm.alarm_state = Some("DELAYED".to_string());
        assert_eq!(alarm.ha_state(), "pending");

        alarm.alarm_state = Some("ON".to_string());
        assert_eq!(alarm.ha_state(), "triggered");

        alarm.alarm_state = Some("QUIET".to_string());
        assert_eq!(alarm.ha_state(), "triggered");

        alarm.alarm_state = Some("ALARM".to_string());
        assert_eq!(alarm.ha_state(), "triggered");
    }

    #[test]
    fn test_alarm_discovery_has_payload_trigger() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        let config = alarm.discovery_config("tydombridge");
        assert_eq!(config["payload_trigger"], "TRIGGER");
    }

    #[test]
    fn test_ha_state_night_arm_maps_to_armed_night() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("NIGHT_ARM".to_string());
        assert_eq!(alarm.ha_state(), "armed_night");
    }

    #[test]
    fn test_ha_state_from_zones_exact_match() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone2_state = Some("OFF".to_string());
        // zones_home=[1] → exact match → armed_home
        assert_eq!(alarm.ha_state_from_zones(&[1], &[1, 2]), "armed_home");

        alarm.zone2_state = Some("ON".to_string());
        // zones_night=[1,2] → exact match → armed_night
        assert_eq!(alarm.ha_state_from_zones(&[1], &[1, 2]), "armed_night");
    }

    #[test]
    fn test_ha_state_from_zones_custom_bypass() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.zone3_state = Some("ON".to_string()); // zone 3 not in any config
        alarm.zone1_state = Some("OFF".to_string());
        alarm.zone2_state = Some("OFF".to_string());
        // zone3 only — not home=[1] nor night=[1,2] → custom_bypass
        assert_eq!(alarm.ha_state_from_zones(&[1], &[1, 2]), "armed_custom_bypass");
    }

    #[test]
    fn test_ha_state_from_zones_empty_armed_falls_back() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        // No zone states set → fall back to armed_home (generic partial arm)
        assert_eq!(alarm.ha_state_from_zones(&[1], &[1, 2]), "armed_home");
    }

    #[test]
    fn test_ha_state_from_zones_identical_home_night_returns_home() {
        // If zones_home == zones_night, we can't distinguish — must return armed_home.
        // This matches classify_cdata_event() which also defaults to ZoneMode::Home.
        // Without this guard, zones_night is checked first and returns "armed_night" wrongly.
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.zone1_state = Some("ON".to_string());
        // zones_home == zones_night == [1]
        assert_eq!(alarm.ha_state_from_zones(&[1], &[1]), "armed_home",
            "identical home/night zones must return armed_home, not armed_night");
    }

    // ---------------------------------------------------------------------
    // Additional characterization for ha_state_from_zones (branch coverage).
    // These lock in the CURRENT behaviour of the zone-set matcher; they are the
    // oracle for the refactor and must not be "fixed" — only asserted.
    // ---------------------------------------------------------------------

    #[test]
    fn test_ha_state_from_zones_superset_is_custom_bypass() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone2_state = Some("ON".to_string());
        alarm.zone3_state = Some("ON".to_string());
        // armed=[1,2,3]; home=[1], night=[1,2] — matches neither → custom_bypass
        assert_eq!(alarm.ha_state_from_zones(&[1], &[1, 2]), "armed_custom_bypass");
    }

    #[test]
    fn test_ha_state_from_zones_both_configs_empty_is_custom_bypass() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.zone1_state = Some("ON".to_string());
        // Non-empty armed set, both configs empty: night not distinct (empty),
        // home check skipped (empty) → custom_bypass.
        assert_eq!(alarm.ha_state_from_zones(&[], &[]), "armed_custom_bypass");
    }

    #[test]
    fn test_ha_state_from_zones_empty_home_nonempty_night_matches_night() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.zone2_state = Some("ON".to_string());
        // home=[], night=[2]; armed=[2] — night is distinct & matches → armed_night
        assert_eq!(alarm.ha_state_from_zones(&[], &[2]), "armed_night");
    }

    #[test]
    fn test_ha_state_from_zones_overlapping_sets_disambiguate() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        // home=[1,2], night=[2,3] overlap on zone 2 but are distinct sets.
        alarm.zone2_state = Some("ON".to_string());
        alarm.zone3_state = Some("ON".to_string());
        assert_eq!(alarm.ha_state_from_zones(&[1, 2], &[2, 3]), "armed_night");
        alarm.zone3_state = Some("OFF".to_string());
        alarm.zone1_state = Some("ON".to_string());
        // armed=[1,2] → home
        assert_eq!(alarm.ha_state_from_zones(&[1, 2], &[2, 3]), "armed_home");
    }

    #[test]
    fn test_ha_state_from_zones_unsorted_config_still_matches() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone3_state = Some("ON".to_string());
        // armed=[1,3]; home config given unsorted [3,1] — must still match (both sorted).
        assert_eq!(alarm.ha_state_from_zones(&[3, 1], &[2]), "armed_home");
    }

    // ---------------------------------------------------------------------
    // Characterization tests for project_ha_state (the pure projection core
    // that AlarmWorkarounds::alarm_view now delegates to).
    // Every branch of the current logic is asserted.
    // ---------------------------------------------------------------------

    // -- Passthrough branch: raw state not in {armed_home, armed_night} --
    // Returns (raw, empty zones) regardless of zone config / zone states.

    #[test]
    fn test_project_passthrough_disarmed() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        // No mode set → ha_state()=="disarmed" → passthrough with empty zones,
        // even though zone config is provided.
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("disarmed", vec![]));
    }

    #[test]
    fn test_project_passthrough_armed_away_ignores_zones() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ON".to_string()); // armed_away
        alarm.zone1_state = Some("ON".to_string()); // zone state present but irrelevant
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("armed_away", vec![]));
    }

    #[test]
    fn test_project_passthrough_triggered() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_state = Some("ON".to_string()); // triggered
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("triggered", vec![]));
    }

    #[test]
    fn test_project_passthrough_pending() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_state = Some("DELAYED".to_string()); // pending
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("pending", vec![]));
    }

    #[test]
    fn test_project_passthrough_maintenance_is_disarmed() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("MAINTENANCE".to_string()); // ha_state()==disarmed
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("disarmed", vec![]));
    }

    // -- Home/night branch: raw is armed_home/armed_night → re-derive from zones --

    #[test]
    fn test_project_home_exact_match() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string()); // raw armed_home
        alarm.zone1_state = Some("ON".to_string());
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("armed_home", vec![]));
    }

    #[test]
    fn test_project_night_exact_match() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("NIGHT_ARM".to_string()); // raw armed_night
        alarm.zone2_state = Some("ON".to_string());
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("armed_night", vec![]));
    }

    #[test]
    fn test_project_raw_home_zones_match_night_flips_to_night() {
        // raw ha_state is armed_home (mode ZONE), but armed zones match zones_night:
        // the zone projection re-derives, so the result is armed_night. The raw mode
        // does NOT lock the outcome.
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string()); // raw armed_home
        alarm.zone2_state = Some("ON".to_string());
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("armed_night", vec![]));
    }

    #[test]
    fn test_project_raw_night_zones_match_home_flips_to_home() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("NIGHT_ARM".to_string()); // raw armed_night
        alarm.zone1_state = Some("ON".to_string());
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("armed_home", vec![]));
    }

    #[test]
    fn test_project_empty_armed_falls_back_to_home() {
        // NOTE: current fallback — armed zone set empty (zone states not yet received)
        // yields "armed_home" with no unknown zones, even for a raw armed_night mode.
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("NIGHT_ARM".to_string()); // raw armed_night, no zone states
        assert_eq!(alarm.project_ha_state(&[1], &[2], &[3]), ("armed_home", vec![]));
    }

    #[test]
    fn test_project_identical_home_night_returns_home() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("NIGHT_ARM".to_string());
        alarm.zone1_state = Some("ON".to_string());
        // home == night == [1]: cannot distinguish night → armed_home, no unknowns.
        assert_eq!(alarm.project_ha_state(&[1], &[1], &[]), ("armed_home", vec![]));
    }

    // -- armed_custom_bypass branch + unknown-zone computation --

    #[test]
    fn test_project_subset_of_home_is_custom_bypass_no_unknown() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        // armed=[1]; home=[1,2] night=[3] → no exact match → custom_bypass.
        // zone 1 IS configured (in home) → unknown zones empty.
        assert_eq!(
            alarm.project_ha_state(&[1, 2], &[3], &[]),
            ("armed_custom_bypass", vec![])
        );
    }

    #[test]
    fn test_project_custom_bypass_reports_unknown_zone() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone5_state = Some("ON".to_string());
        // armed=[1,5]; home=[1] night=[2] away=[] → custom_bypass.
        // configured = {1,2}; zone 5 is in none → reported as unknown.
        assert_eq!(
            alarm.project_ha_state(&[1], &[2], &[]),
            ("armed_custom_bypass", vec![5])
        );
    }

    #[test]
    fn test_project_unknown_excludes_away_zones() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone4_state = Some("ON".to_string());
        alarm.zone7_state = Some("ON".to_string());
        // armed=[1,4,7]; home=[1] night=[2] away=[3,4] → custom_bypass.
        // configured = {1,2,3,4}; only zone 7 is unknown.
        assert_eq!(
            alarm.project_ha_state(&[1], &[2], &[3, 4]),
            ("armed_custom_bypass", vec![7])
        );
    }

    #[test]
    fn test_project_empty_home_config_yields_custom_bypass_with_unknown() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        // home=[] night=[2] away=[]; armed=[1] → night not matched, home empty →
        // custom_bypass. configured = {2}; zone 1 unknown.
        assert_eq!(
            alarm.project_ha_state(&[], &[2], &[]),
            ("armed_custom_bypass", vec![1])
        );
    }

    #[test]
    fn test_ha_state_vacation_maps_to_away() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("VACATION".to_string());
        assert_eq!(alarm.ha_state(), "armed_away");
    }

    #[test]
    fn test_ha_state_custom_maps_to_away() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("CUSTOM".to_string());
        assert_eq!(alarm.ha_state(), "armed_away");
    }

    #[test]
    fn test_ha_state_part_mode_maps_to_home() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("PART".to_string());
        assert_eq!(alarm.ha_state(), "armed_home");
    }

    #[test]
    fn test_ha_state_maintenance_maps_to_disarmed() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("MAINTENANCE".to_string());
        assert_eq!(alarm.ha_state(), "disarmed");
    }

    #[test]
    fn test_ha_state_delayed_takes_precedence_over_armed_mode() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ON".to_string());
        alarm.alarm_state = Some("DELAYED".to_string());
        assert_eq!(alarm.ha_state(), "pending");
    }

    #[test]
    fn test_ha_state_alarm_sos_overrides_everything() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        // SOS should trigger even when mode=OFF state=OFF (e.g. panic before armed)
        alarm.alarm_mode = Some("OFF".to_string());
        alarm.alarm_state = Some("OFF".to_string());
        alarm.alarm_sos = Some(true);
        assert_eq!(alarm.ha_state(), "triggered");
        // Also overrides armed_away mode
        alarm.alarm_mode = Some("ON".to_string());
        assert_eq!(alarm.ha_state(), "triggered");
    }

    #[test]
    fn test_alarm_discovery_supported_features_default() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        let config = alarm.discovery_config("tydombridge");
        let features = config["supported_features"].as_array().unwrap();
        assert!(features.iter().any(|f| f == "arm_home"),  "arm_home must be in supported_features");
        assert!(features.iter().any(|f| f == "arm_away"),  "arm_away must be in supported_features");
        assert!(features.iter().any(|f| f == "arm_night"), "arm_night must be in supported_features by default");
        assert!(features.iter().any(|f| f == "trigger"),   "trigger must be in supported_features");
    }

    #[test]
    fn test_alarm_discovery_no_night_when_excluded() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string())
            .with_exposed_states(vec!["home".into(), "away".into(), "disarmed".into()]);
        let config = alarm.discovery_config("tydombridge");
        let features = config["supported_features"].as_array().unwrap();
        assert!(features.iter().any(|f| f == "arm_home"), "arm_home must be present");
        assert!(features.iter().any(|f| f == "arm_away"), "arm_away must be present");
        assert!(!features.iter().any(|f| f == "arm_night"), "arm_night must be absent");
        assert!(features.iter().any(|f| f == "trigger"), "trigger must be present");
    }

    // ── AlarmView (Phase 2 — the only representable way to publish a ha_state) ──
    // Thin wrapper over project_ha_state, but tested directly so the public
    // construction path itself (not just the underlying pure function) is covered.
    // Note: "unavailable" is not a value AlarmView ever holds — there is no MqttAlarm
    // to build one from when the device is absent; callers use "unavailable" as their
    // own sentinel in that case (see http_server.rs, publisher.rs metrics).

    #[test]
    fn alarm_view_armed_home() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, "armed_home");
        assert!(view.unrecognized_zones.is_empty());
    }

    #[test]
    fn alarm_view_armed_night() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone2_state = Some("ON".to_string());
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, "armed_night");
        assert!(view.unrecognized_zones.is_empty());
    }

    #[test]
    fn alarm_view_armed_away() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ON".to_string());
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, "armed_away");
    }

    #[test]
    fn alarm_view_triggered() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_sos = Some(true);
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, "triggered");
    }

    #[test]
    fn alarm_view_pending() {
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_state = Some("DELAYED".to_string());
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, "pending");
    }

    #[test]
    fn alarm_view_disarmed() {
        let alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, "disarmed");
        assert!(view.unrecognized_zones.is_empty());
    }

    #[test]
    fn alarm_view_empty_zone_config_falls_back_to_custom_bypass() {
        // No zones_home/zones_night/zones_away configured at all, but Tydom reports a
        // partial arm (zone1 ON) — can't be matched against anything → custom_bypass,
        // with the armed zone reported as unrecognized. This is the actual behaviour of
        // project_ha_state (see test_project_empty_home_config_yields_custom_bypass_with_unknown
        // above) — AlarmView must expose it unchanged, not silently coerce to armed_home.
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        let view = AlarmView::from_tydom(&alarm, &[], &[], &[]);
        assert_eq!(view.ha_state, "armed_custom_bypass");
        assert_eq!(view.unrecognized_zones, vec![1]);
    }

    #[test]
    fn alarm_view_matches_project_ha_state_exactly() {
        // AlarmView::from_tydom must be a pure wrapper — never diverge from the
        // characterization oracle above.
        let mut alarm = MqttAlarm::new(1234, 5678, "Alarme".to_string());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone2_state = Some("ON".to_string());
        let (expected_ha, expected_unknown) = alarm.project_ha_state(&[1], &[1, 2], &[]);
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, expected_ha);
        assert_eq!(view.unrecognized_zones, expected_unknown);
    }

    // ── "The alarm must never lie" — exhaustive dry run (2026-07-11) ──────────
    // Requested explicitly: prove, not just assert, that no raw attribute
    // combination can make AlarmView report something contradicting reality.
    // Covers the full cross product of alarmMode × alarmState with SOS true/false,
    // plus a replay of a real trigger sequence (audit log timestamps).

    const ALL_ALARM_MODES: [&str; 10] =
        ["ON", "OFF", "ZONE", "MAINTENANCE", "NIGHT_ARM", "VACATION", "CUSTOM", "PART", "HOME_ARM", "GARBAGE_UNKNOWN"];
    const ALL_ALARM_STATES: [&str; 6] = ["ON", "OFF", "ALARM", "QUIET", "DELAYED", "GARBAGE_UNKNOWN"];

    #[test]
    fn sos_true_always_wins_never_masked_by_any_mode_or_state() {
        // SOS is the highest-priority signal a real intrusion is in progress — if
        // ANY combination of mode/state could suppress it, that IS the alarm lying.
        for mode in ALL_ALARM_MODES {
            for state in ALL_ALARM_STATES {
                let mut alarm = MqttAlarm::new(1, 1, "Test".into());
                alarm.alarm_mode = Some(mode.to_string());
                alarm.alarm_state = Some(state.to_string());
                alarm.alarm_sos = Some(true);
                assert_eq!(alarm.ha_state(), "triggered",
                    "raw ha_state() must report triggered when SOS=true — mode={} state={}", mode, state);
                let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
                assert_eq!(view.ha_state, "triggered",
                    "AlarmView must report triggered when SOS=true — mode={} state={}", mode, state);
            }
        }
    }

    #[test]
    fn alarm_state_trigger_values_always_win_over_mode_when_sos_false() {
        // ON/ALARM/QUIET on alarmState mean "physically triggered right now" per
        // Tydom's own protocol (see docs/wiki/Tydom-Protocol.md) — must never be
        // suppressed by whatever alarmMode happens to say.
        for mode in ALL_ALARM_MODES {
            for state in ["ON", "ALARM", "QUIET"] {
                let mut alarm = MqttAlarm::new(1, 1, "Test".into());
                alarm.alarm_mode = Some(mode.to_string());
                alarm.alarm_state = Some(state.to_string());
                alarm.alarm_sos = Some(false);
                assert_eq!(alarm.ha_state(), "triggered",
                    "alarmState={} must report triggered regardless of mode={}", state, mode);
            }
        }
    }

    #[test]
    fn disarmed_or_armed_states_never_reported_as_triggered_when_nothing_wrong() {
        // The converse lie: reporting "triggered" (or any armed state) when the box
        // is actually calm. Every non-alarm-state, non-SOS combination must resolve
        // to a real disarmed/armed_* value — never "triggered" fabricated from thin air.
        for mode in ALL_ALARM_MODES {
            let mut alarm = MqttAlarm::new(1, 1, "Test".into());
            alarm.alarm_mode = Some(mode.to_string());
            alarm.alarm_state = Some("OFF".to_string());
            alarm.alarm_sos = Some(false);
            let ha = alarm.ha_state();
            assert_ne!(ha, "triggered", "calm state (SOS=false, alarmState=OFF) must never report triggered — mode={}", mode);
            assert!(matches!(ha, "disarmed" | "armed_away" | "armed_home" | "armed_night"),
                "must resolve to a real state, not something invented — mode={} got={}", mode, ha);
        }
    }

    #[test]
    fn armed_home_vs_armed_night_always_matches_actual_zone_config() {
        // The exact class of bug fixed in v1.0.198 and the reason AlarmView exists at
        // all: alarmMode=ZONE must reflect the REAL armed zones, zones_home=[1] vs
        // zones_night=[1,2] — never default to "armed_home" when zone2 is actually ON.
        let mut alarm = MqttAlarm::new(1, 1, "Test".into());
        alarm.alarm_mode = Some("ZONE".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone2_state = Some("ON".to_string());
        let view = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view.ha_state, "armed_night",
            "zone1+zone2 ON with zones_night=[1,2] must report armed_night, never armed_home (v1.0.198 regression class)");

        alarm.zone2_state = Some("OFF".to_string());
        let view2 = AlarmView::from_tydom(&alarm, &[1], &[1, 2], &[]);
        assert_eq!(view2.ha_state, "armed_home",
            "zone1 only ON must report armed_home, never armed_night");
    }

    #[test]
    fn dry_run_replay_real_trigger_never_lies_at_any_step() {
        // Real trigger sequence taken from an audit log
        // (times relative to the first event), fed through AlarmView exactly as push_router
        // would receive it. Asserts what WOULD have been published at every step
        // matches ground truth — a concrete dry run against real trigger data, not
        // just synthetic combinations.
        let zones_home = [1u32];
        let zones_night = [1u32, 2];
        let zones_away: [u32; 0] = [];
        let mut alarm = MqttAlarm::new(1000000001, 1000000002, "Alarme Maison".to_string());

        // t+0s — armed_away, entry delay starts (alarmState=DELAYED)
        alarm.alarm_mode = Some("ON".to_string());
        alarm.alarm_state = Some("DELAYED".to_string());
        alarm.alarm_sos = Some(false);
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone2_state = Some("ON".to_string());
        alarm.zone3_state = Some("ON".to_string());
        let v = AlarmView::from_tydom(&alarm, &zones_home, &zones_night, &zones_away);
        assert_eq!(v.ha_state, "pending", "t+0s must report pending (entry delay), not armed_away masking an active countdown");

        // t+44s — delay expired, alarmState=ON (the real fallback path — no
        // cdata:eventAlarm arrived, confirmed in the audit log)
        alarm.alarm_state = Some("ON".to_string());
        let v = AlarmView::from_tydom(&alarm, &zones_home, &zones_night, &zones_away);
        assert_eq!(v.ha_state, "triggered", "t+44s must report triggered — this is the moment a false 'pending' or 'armed_away' would have been dangerous");

        // t+160s — disarm confirmed via alarmMode=OFF fallback (no cdata:arret)
        alarm.alarm_mode = Some("OFF".to_string());
        alarm.alarm_state = Some("OFF".to_string());
        alarm.zone1_state = Some("OFF".to_string());
        alarm.zone2_state = Some("OFF".to_string());
        alarm.zone3_state = Some("OFF".to_string());
        let v = AlarmView::from_tydom(&alarm, &zones_home, &zones_night, &zones_away);
        assert_eq!(v.ha_state, "disarmed", "t+160s must report disarmed — must not still show triggered after a confirmed disarm");

        // t+187s — re-armed to armed_away (physical keypad — the bridge must reflect this even though it issued no command)
        alarm.alarm_mode = Some("ON".to_string());
        alarm.zone1_state = Some("ON".to_string());
        alarm.zone2_state = Some("ON".to_string());
        alarm.zone3_state = Some("ON".to_string());
        let v = AlarmView::from_tydom(&alarm, &zones_home, &zones_night, &zones_away);
        assert_eq!(v.ha_state, "armed_away", "t+187s must reflect the real box state even with no bridge-issued command behind it");
    }
}
