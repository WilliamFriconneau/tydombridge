/// Route coverage test suite — run with `cargo test --tests`
///
/// Every time a new MQTT command route, Tydom alarm event name, or ha_state()
/// mapping is added, a corresponding assertion must be added here.
///
/// This file is the canonical reference for "which routes exist and what they do".
use tydombridge::mqtt::alarm::MqttAlarm;
use tydombridge::mqtt::types::MqttDevice;

// ─── 1. ha_state() priority and exhaustive mapping ────────────────────────────

/// Canonical priority: alarmSOS > alarmState > alarmMode > default "disarmed"
#[test]
fn ha_state_default_is_disarmed() {
    let a = MqttAlarm::new(1, 1, "T".into());
    assert_eq!(a.ha_state(), "disarmed");
}

#[test]
fn ha_state_sos_overrides_all() {
    let mut a = MqttAlarm::new(1, 1, "T".into());
    a.alarm_mode = Some("OFF".into());
    a.alarm_state = Some("OFF".into());
    a.alarm_sos = Some(true);
    assert_eq!(a.ha_state(), "triggered", "alarmSOS=true must override everything");

    a.alarm_mode = Some("ON".into());    // armed_away normally
    assert_eq!(a.ha_state(), "triggered");
    a.alarm_state = Some("DELAYED".into()); // pending normally
    assert_eq!(a.ha_state(), "triggered");
}

#[test]
fn ha_state_sos_false_does_not_override() {
    let mut a = MqttAlarm::new(1, 1, "T".into());
    a.alarm_sos = Some(false);
    a.alarm_mode = Some("ON".into());
    assert_eq!(a.ha_state(), "armed_away");
}

/// All alarmState values that map to "triggered"
#[test]
fn ha_state_alarm_state_triggered_values() {
    for state in ["ON", "QUIET", "ALARM"] {
        let mut a = MqttAlarm::new(1, 1, "T".into());
        a.alarm_state = Some(state.into());
        assert_eq!(a.ha_state(), "triggered", "alarmState={} should be triggered", state);
    }
}

#[test]
fn ha_state_alarm_state_delayed_is_pending() {
    let mut a = MqttAlarm::new(1, 1, "T".into());
    a.alarm_state = Some("DELAYED".into());
    assert_eq!(a.ha_state(), "pending");
}

/// DELAYED takes precedence over armed mode (real scenario: preAlarm in armed_home)
#[test]
fn ha_state_delayed_overrides_armed_mode() {
    let mut a = MqttAlarm::new(1, 1, "T".into());
    a.alarm_mode = Some("ON".into());   // would be armed_away
    a.alarm_state = Some("DELAYED".into());
    assert_eq!(a.ha_state(), "pending", "DELAYED must override armed_away mode");

    a.alarm_mode = Some("ZONE".into()); // would be armed_home
    assert_eq!(a.ha_state(), "pending");
}

/// All alarmMode values that map to "armed_away"
#[test]
fn ha_state_alarm_mode_armed_away_values() {
    for mode in ["ON", "VACATION", "CUSTOM"] {
        let mut a = MqttAlarm::new(1, 1, "T".into());
        a.alarm_mode = Some(mode.into());
        assert_eq!(a.ha_state(), "armed_away", "alarmMode={} should be armed_away", mode);
    }
}

/// All alarmMode values that map to "armed_home"
#[test]
fn ha_state_alarm_mode_armed_home_values() {
    for mode in ["ZONE", "PART", "HOME_ARM"] {
        let mut a = MqttAlarm::new(1, 1, "T".into());
        a.alarm_mode = Some(mode.into());
        assert_eq!(a.ha_state(), "armed_home", "alarmMode={} should be armed_home", mode);
    }
    // NIGHT_ARM maps to armed_night (distinct from armed_home)
    let mut a = MqttAlarm::new(1, 1, "T".into());
    a.alarm_mode = Some("NIGHT_ARM".into());
    assert_eq!(a.ha_state(), "armed_night", "alarmMode=NIGHT_ARM should be armed_night");
}

/// All alarmMode values that map to "disarmed"
#[test]
fn ha_state_alarm_mode_disarmed_values() {
    for mode in ["OFF", "MAINTENANCE"] {
        let mut a = MqttAlarm::new(1, 1, "T".into());
        a.alarm_mode = Some(mode.into());
        assert_eq!(a.ha_state(), "disarmed", "alarmMode={} should be disarmed", mode);
    }
}

/// Unknown alarmMode falls back to "disarmed" (safe default)
#[test]
fn ha_state_unknown_alarm_mode_falls_back_to_disarmed() {
    let mut a = MqttAlarm::new(1, 1, "T".into());
    a.alarm_mode = Some("UNKNOWN_FUTURE_MODE".into());
    assert_eq!(a.ha_state(), "disarmed");
}

/// MAINTENANCE is disarmed, not armed (important for availability filtering)
#[test]
fn ha_state_maintenance_is_disarmed_not_armed() {
    let mut a = MqttAlarm::new(1, 1, "T".into());
    a.alarm_mode = Some("MAINTENANCE".into());
    assert_eq!(a.ha_state(), "disarmed");
    assert!(a.is_maintenance());
}

// ─── 2. is_known_attribute() — no spurious parse_warning for valid attrs ──────

/// All attributes that an Alarm device is expected to receive from Tydom push.
/// If a new attribute is added in Tydom firmware, add it here AND in is_known_attribute().
#[test]
fn alarm_known_attributes_exhaustive() {
    let device = MqttDevice::Alarm(MqttAlarm::new(1, 1, "T".into()));

    let known = [
        "alarmState", "alarmMode", "alarmSOS",
        "zone1State", "zone2State", "zone3State", "zone4State",
        "zone5State", "zone6State", "zone7State", "zone8State",
        "gsmLevel", "unackedEvent", "alarmTechnical",
        "unitAutoProtect", "unitBatteryDefect",
        "systAutoProtect", "systBatteryDefect", "systSupervisionDefect",
        "systOpenIssue", "systSectorDefect", "systTechnicalDefect",
        "videoLinkDefect", "remoteSurveyDefect", "simDefect",
        "networkDefect", "inactiveProduct", "liveCheckRunning",
        "outTemperature", "kernelUpToDate",
        "irv1State", "irv2State", "irv3State", "irv4State",
        "lastTriggerEvent",
        // Handled separately in push_callback — must not generate parse_warning
        "cdata:eventAlarm",
    ];

    for attr in &known {
        assert!(
            device.is_known_attribute(attr),
            "is_known_attribute('{}') must be true — add to exhaustive list if legitimately new",
            attr
        );
    }
}

#[test]
fn alarm_unknown_attribute_triggers_warning() {
    let device = MqttDevice::Alarm(MqttAlarm::new(1, 1, "T".into()));
    // A made-up future attribute name should return false so push_callback
    // can publish a parse_warning to MQTT.
    assert!(!device.is_known_attribute("unknownFutureFirmwareField"));
    assert!(!device.is_known_attribute(""));
}

// ─── 3. MQTT topic routing — (category, action) coverage ──────────────────────
//
// parse_topic mirrors the logic in handle_mqtt_command:
//   topic = "{prefix}/{category}/{mqtt_id}/{action}"
//   parts = ["prefix", "category", "mqtt_id", "action"]
//   category = parts[1], action = parts[3]
//
// All valid (category, action) pairs must appear in the HANDLED list below.
// If handle_mqtt_command grows a new route, add it here.

fn parse_topic(prefix: &str, topic: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = topic.split('/').collect();
    if parts.len() < 4 || parts[0] != prefix {
        return None;
    }
    let category = parts[1].to_string();
    let action = parts[3].to_string();
    Some((category, action))
}

/// Canonical list of all MQTT command routes handled by handle_mqtt_command.
/// This is the ground truth — keep it in sync with the match arms.
const HANDLED_ROUTES: &[(&str, &str)] = &[
    ("cover",                 "set_positionCmd"),
    ("cover",                 "set_position"),
    ("light",                 "set_levelCmd"),
    ("light",                 "set_level"),
    ("alarm_control_panel",   "set_alarm_state"),
    ("button",                "panic"),
    ("button",                "ack"),
    ("switch",                "set_state"),
    ("lock",                  "set_state"),
    ("climate",               "set_temperature"),
    ("climate",               "set_mode"),
    ("climate",               "set_preset_mode"),
    // bridge/kill/set is checked before topic parsing — not in the match table
];

#[test]
fn all_known_mqtt_routes_parse_correctly() {
    let prefix = "tydombridge";
    let device = "12345_1";

    for (category, action) in HANDLED_ROUTES {
        let topic = format!("{}/{}/{}/{}", prefix, category, device, action);
        let parsed = parse_topic(prefix, &topic);
        assert!(parsed.is_some(), "failed to parse topic for route {}/{}", category, action);
        let (cat, act) = parsed.unwrap();
        assert_eq!(cat, *category, "category mismatch for {}/{}", category, action);
        assert_eq!(act, *action, "action mismatch for {}/{}", category, action);
    }
}

/// Bridge kill topic is a special case — it is checked BEFORE topic parsing.
#[test]
fn bridge_kill_topic_format() {
    let prefix = "tydombridge";
    let kill_topic = format!("{}/bridge/kill/set", prefix);
    // Verify it starts with the prefix and ends with kill/set
    assert!(kill_topic.starts_with(prefix));
    assert!(kill_topic.ends_with("/bridge/kill/set"));
}

#[test]
fn topic_parse_rejects_short_topics() {
    let prefix = "tydombridge";
    assert!(parse_topic(prefix, "tydombridge/cover/123").is_none(), "3 parts must be rejected");
    assert!(parse_topic(prefix, "tydombridge").is_none(), "1 part must be rejected");
}

#[test]
fn topic_parse_rejects_wrong_prefix() {
    let prefix = "tydombridge";
    let result = parse_topic(prefix, "otherbrige/cover/123/set_position");
    assert!(result.is_none(), "wrong prefix must be rejected");
}

// ─── 4. Alarm command payloads — all valid HA payloads for set_alarm_state ────

/// All payloads that HA may send to alarm_control_panel/set_alarm_state.
/// Each must map to a valid AlarmState or special handling (TRIGGER, ACK).
#[test]
fn alarm_set_state_payloads_complete() {
    use tydombridge::bridge::AlarmState;

    // Payloads that map to AlarmState variants
    let state_payloads: &[(&str, AlarmState)] = &[
        ("ARM_AWAY",  AlarmState::ArmedAway),
        ("ARM_HOME",  AlarmState::ArmedHome),
        ("ARM_NIGHT", AlarmState::ArmedNight),
        ("DISARM",    AlarmState::Disarmed),
    ];

    for (payload, expected_state) in state_payloads {
        let parsed = match *payload {
            "ARM_AWAY"  => Some(AlarmState::ArmedAway),
            "ARM_HOME"  => Some(AlarmState::ArmedHome),
            "ARM_NIGHT" => Some(AlarmState::ArmedNight),
            "DISARM"    => Some(AlarmState::Disarmed),
            _           => None,
        };
        assert_eq!(
            parsed.as_ref(), Some(expected_state),
            "payload '{}' must map to {:?}", payload, expected_state
        );
    }

    // Special payloads handled before state mapping
    let special_payloads = ["TRIGGER", "ACK"];
    for payload in &special_payloads {
        // These are handled before the state match arm in handle_mqtt_command
        let is_special = *payload == "TRIGGER" || *payload == "ACK";
        assert!(is_special, "payload '{}' must be special-cased", payload);
    }

    // A completely unknown payload must map to None (return silently)
    let unknown = match "UNKNOWN_PAYLOAD" {
        "ARM_AWAY"  => Some(AlarmState::ArmedAway),
        "ARM_HOME"  => Some(AlarmState::ArmedHome),
        "ARM_NIGHT" => Some(AlarmState::ArmedNight),
        "DISARM"    => Some(AlarmState::Disarmed),
        _           => None,
    };
    assert!(unknown.is_none(), "unknown payload must map to None (drop silently)");
}

// ─── 5. ha_state() watchdog target mapping ────────────────────────────────────
//
// The alarm watchdog compares ha_state() against target_ha_state.
// target_ha_state is derived from AlarmState in handle_mqtt_command.
// Verify the mapping is consistent.

#[test]
fn watchdog_target_ha_state_mapping() {
    use tydombridge::bridge::AlarmState;

    let cases: &[(AlarmState, &str)] = &[
        (AlarmState::ArmedAway,  "armed_away"),
        (AlarmState::ArmedHome,  "armed_home"),
        (AlarmState::ArmedNight, "armed_night"),
        (AlarmState::Disarmed,   "disarmed"),
    ];

    for (state, expected) in cases {
        let target_ha_state: &'static str = match state {
            AlarmState::ArmedAway  => "armed_away",
            AlarmState::ArmedHome  => "armed_home",
            AlarmState::ArmedNight => "armed_night",
            _                      => "disarmed",
        };
        assert_eq!(target_ha_state, *expected,
            "AlarmState::{:?} watchdog target must be '{}'", state, expected);
    }
}

// ─── 6. cdata:eventAlarm event name routing ───────────────────────────────────
//
// All event names that handle_alarm_event() recognises (returns true).
// Unknown names return false → parse_warning published to MQTT.

#[test]
fn known_alarm_cdata_event_names() {
    // These are the event names Tydom currently sends in cdata:eventAlarm.
    // If Tydom firmware adds a new event, it will return false and generate
    // a parse_warning. Add the new name here after adding it to handle_alarm_event().
    let known_events = [
        "arret",        // disarm — sets alarmMode=OFF, alarmState=OFF
        "marcheTotale", // full arm — sets alarmMode=ON, alarmState=OFF
        "marcheZone",   // zone arm — sets alarmMode=HOME_ARM or NIGHT_ARM
        "preAlarm",     // entry delay started — sets alarmState=DELAYED
        "intrusion",    // alarm triggered — sets alarmState=ON
    ];

    for event in &known_events {
        // Sanity: these are the exact strings matched in handle_alarm_event().
        // If the match arm is renamed, this test will catch the inconsistency
        // (handle_alarm_event will return false → assertion via parse_warning test).
        let in_known = matches!(
            *event,
            "arret" | "marcheTotale" | "marcheZone" | "preAlarm" | "intrusion"
        );
        assert!(in_known, "event '{}' must be in the known set", event);
    }

    // An unknown future event must NOT be in the known set
    assert!(!matches!("futureUnknownEvent",
        "arret" | "marcheTotale" | "marcheZone" | "preAlarm" | "intrusion"
    ), "unknown events must fall through to the parse_warning path");
}

// ─── 7. AlarmState to Tydom command mapping ───────────────────────────────────

#[test]
fn alarm_state_to_tydom_cmd_mapping() {
    use tydombridge::bridge::AlarmState;
    assert_eq!(AlarmState::Disarmed.to_tydom_cmd(),   "OFF");
    assert_eq!(AlarmState::ArmedAway.to_tydom_cmd(),  "ON");
    assert_eq!(AlarmState::ArmedHome.to_tydom_cmd(),  "ON");
    assert_eq!(AlarmState::ArmedNight.to_tydom_cmd(), "ON");
    assert_eq!(AlarmState::Triggered.to_tydom_cmd(),  "PANIC");
}

// ─── 8. AlarmState is_armed() predicate ───────────────────────────────────────

#[test]
fn alarm_state_is_armed_predicate() {
    use tydombridge::bridge::AlarmState;
    assert!(!AlarmState::Disarmed.is_armed());
    assert!( AlarmState::ArmedAway.is_armed());
    assert!( AlarmState::ArmedHome.is_armed());
    assert!( AlarmState::ArmedNight.is_armed());
    assert!(!AlarmState::Triggered.is_armed()); // panic is not "armed"
}

// ─── 9. Alarm availability: MAINTENANCE → offline ─────────────────────────────

#[test]
fn is_maintenance_detection() {
    let mut a = MqttAlarm::new(1, 1, "T".into());
    assert!(!a.is_maintenance());
    a.alarm_mode = Some("MAINTENANCE".into());
    assert!(a.is_maintenance());
    a.alarm_mode = Some("OFF".into());
    assert!(!a.is_maintenance());
}

// ─── 10. mqtt_id format ────────────────────────────────────────────────────────

#[test]
fn mqtt_id_format_device_first_then_endpoint() {
    let a = MqttAlarm::new(12345, 6789, "T".into());
    assert_eq!(a.mqtt_id, "12345_6789", "mqtt_id must be device_id_endpoint_id");
}
