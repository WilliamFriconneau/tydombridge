//! Alarm Deterministic Finite Automaton — pure logic layer.
//!
//! No async, no network, no MQTT. Takes an (AlarmFsmState, AlarmInput) pair and
//! returns the next (AlarmFsmState, Vec<AlarmEffect>). All effects are data values
//! that the caller (alarm/mod.rs) applies — Tydom API calls, MQTT publishes, etc.
//!
//! Design goals:
//! - State is the source of truth (not derived from raw attributes)
//! - Transitions are atomic (no intermediate observable state)
//! - Pure function — fully unit-testable without network or async runtime

use serde::{Deserialize, Serialize};

// ── Types ─────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AlarmFsmState {
    Disarmed,
    ArmedAway,
    ArmedHome,
    /// Night arm — distinct from Home; maps to "armed_night" in HA.
    ArmedNight,
    /// Entry delay active — stores pre-arm state so recovery knows what to restore.
    Pending { pre_arm: Box<AlarmFsmState> },
    /// Intrusion / SOS — stores pre-arm state for watchdog auto-recovery.
    Triggered { pre_arm: Option<Box<AlarmFsmState>> },
}

impl AlarmFsmState {
    /// HA alarm_control_panel state string.
    pub fn ha_state(&self) -> &'static str {
        match self {
            Self::Disarmed                     => "disarmed",
            Self::ArmedAway                    => "armed_away",
            Self::ArmedHome  => "armed_home",
            Self::ArmedNight => "armed_night",
            Self::Pending { .. }               => "pending",
            Self::Triggered { .. }             => "triggered",
        }
    }

    pub fn is_armed(&self) -> bool {
        matches!(self, Self::ArmedAway | Self::ArmedHome | Self::ArmedNight)
    }

    pub fn is_triggered(&self) -> bool {
        matches!(self, Self::Triggered { .. })
    }

    /// Returns the pre_arm state if in Pending or Triggered.
    pub fn pre_arm_state(&self) -> Option<&AlarmFsmState> {
        match self {
            Self::Pending { pre_arm }          => Some(pre_arm),
            Self::Triggered { pre_arm: Some(p) } => Some(p),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ZoneMode {
    Home,
    Night,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ArmTarget {
    Away,
    Home,
    Night,
}

impl ArmTarget {
    pub fn ha_state(&self) -> &'static str {
        match self {
            Self::Away  => "armed_away",
            Self::Home  => "armed_home",
            Self::Night => "armed_night",
        }
    }

    pub fn to_fsm_state(&self) -> AlarmFsmState {
        match self {
            Self::Away  => AlarmFsmState::ArmedAway,
            Self::Home  => AlarmFsmState::ArmedHome,
            Self::Night => AlarmFsmState::ArmedNight,
        }
    }
}

/// All possible inputs to the alarm FSM.
#[derive(Debug, Clone)]
pub enum AlarmInput {
    // ── Authoritative: Tydom cdata events ──────────────────────────────────
    CdataDisarmed,                               // "arret"
    CdataArmedFull,                              // "marcheTotale"
    CdataArmedZone { mode: ZoneMode },           // "marcheZone"
    CdataPreAlarm  { zones: Vec<u32> },          // "preAlarm"
    CdataIntrusion { zones: Vec<u32> },          // "intrusion"
    CdataUnknown   { name: String },             // future events → parse_warning

    // ── Fallback: Tydom data push attributes ────────────────────────────────
    // Used when cdata event was not received (connection hiccup, firmware diff).
    // Only drive a transition if current state differs from implied state.
    PushAlarmState { raw: String },   // "ON"/"ALARM"/"QUIET" | "DELAYED" | "OFF"
    PushAlarmMode  { raw: String },   // "ON"|"VAC"|"CUSTOM" | "ZONE"|"PART"|"HOME_ARM"|"NIGHT_ARM" | "OFF"|"MAINTENANCE"
    PushAlarmSos   { active: bool },  // true → Triggered override, false → no-op

    // ── MQTT commands from HA ────────────────────────────────────────────────
    CommandArm    { target: ArmTarget },
    CommandDisarm,
    CommandTrigger,                              // PANIC
    CommandAck,
}

/// Effects that the caller must apply (no side effects inside this module).
#[derive(Debug, Clone, PartialEq)]
pub enum AlarmEffect {
    // MQTT
    PublishMqttEvent { kind: &'static str, description: String, extra: serde_json::Value },

    // Persistence
    PersistFsmState,
    WritePendingCommand { target: ArmTarget },
    ClearPendingCommand,

    // Audit
    AppendAudit { source: &'static str, event: &'static str, description: String },

    // Housekeeping
    SpawnAck,
    RecordTriggered { pre_arm_ha: Option<&'static str> },
    ClearTriggered,
}

// ── Pure transition function ───────────────────────────────────────────────

/// Core DFA transition: given current state and input, return (next_state, effects).
///
/// This is a pure function — no I/O, no async. Effects are returned as data;
/// the caller (AlarmWorkarounds) maps them to actual Tydom/MQTT/audit calls.
pub fn transition(state: AlarmFsmState, input: AlarmInput) -> (AlarmFsmState, Vec<AlarmEffect>) {
    match input {

        // ── Authoritative cdata events ─────────────────────────────────────

        AlarmInput::CdataDisarmed => {
            let was_triggered = state.is_triggered();
            let new_state = AlarmFsmState::Disarmed;
            let mut effects = vec![
                AlarmEffect::AppendAudit {
                    source: "tydom_event",
                    event: "arret",
                    description: "Alarme désarmée (événement Tydom)".into(),
                },
                AlarmEffect::PublishMqttEvent {
                    kind: "alarm_event",
                    description: "Alarme désarmée (événement Tydom)".into(),
                    extra: serde_json::json!({ "event": "arret" }),
                },
                AlarmEffect::PersistFsmState,
                AlarmEffect::ClearPendingCommand,
            ];
            // Acknowledge only after a trigger: an ACK on every disarm goes over the
            // radio right when the shutters get their orders, and they were dropped
            // (2026-11-09: ackEventCmd answered NO_ACK 10 s later, shutter orders
            // accepted but not executed). The official app does not ACK on disarm.
            if was_triggered {
                effects.push(AlarmEffect::SpawnAck);
                effects.push(AlarmEffect::ClearTriggered);
            }
            (new_state, effects)
        }

        AlarmInput::CdataArmedFull => {
            let was_triggered = state.is_triggered();
            let new_state = AlarmFsmState::ArmedAway;
            let mut effects = vec![
                AlarmEffect::AppendAudit {
                    source: "tydom_event",
                    event: "marcheTotale",
                    description: "Alarme armée (totale)".into(),
                },
                AlarmEffect::PublishMqttEvent {
                    kind: "alarm_event",
                    description: "Alarme armée (totale)".into(),
                    extra: serde_json::json!({ "event": "marcheTotale" }),
                },
                AlarmEffect::PersistFsmState,
                AlarmEffect::ClearPendingCommand,
            ];
            if was_triggered {
                effects.push(AlarmEffect::ClearTriggered);
            }
            (new_state, effects)
        }

        AlarmInput::CdataArmedZone { mode } => {
            let was_triggered = state.is_triggered();
            let (new_state, event_str, desc) = match mode {
                ZoneMode::Home  => (AlarmFsmState::ArmedHome,  "marcheZone:HOME",  "Alarme armée (partielle HOME)"),
                ZoneMode::Night => (AlarmFsmState::ArmedNight, "marcheZone:NIGHT", "Alarme armée (partielle NIGHT)"),
            };
            let mut effects = vec![
                AlarmEffect::AppendAudit {
                    source: "tydom_event",
                    event: event_str,
                    description: desc.into(),
                },
                AlarmEffect::PublishMqttEvent {
                    kind: "alarm_event",
                    description: desc.into(),
                    extra: serde_json::json!({ "event": "marcheZone" }),
                },
                AlarmEffect::PersistFsmState,
                AlarmEffect::ClearPendingCommand,
            ];
            if was_triggered {
                effects.push(AlarmEffect::ClearTriggered);
            }
            (new_state, effects)
        }

        AlarmInput::CdataPreAlarm { zones } => {
            match state {
                // Idempotent: already in Pending or Triggered — no-op
                AlarmFsmState::Pending { .. } | AlarmFsmState::Triggered { .. } => {
                    (state, vec![])
                }
                // Armed → Pending with pre_arm stored
                s @ (AlarmFsmState::ArmedAway | AlarmFsmState::ArmedHome | AlarmFsmState::ArmedNight) => {
                    let desc = format!("⚠️ Pré-alarme détectée par la CENTRALE (capteur physique) — zones: {:?}", zones);
                    let new_state = AlarmFsmState::Pending { pre_arm: Box::new(s) };
                    let effects = vec![
                        AlarmEffect::AppendAudit {
                            source: "tydom_event",
                            event: "preAlarm",
                            description: desc.clone(),
                        },
                        AlarmEffect::PublishMqttEvent {
                            kind: "alarm_event",
                            description: desc,
                            extra: serde_json::json!({ "event": "preAlarm", "zones": zones }),
                        },
                        AlarmEffect::PersistFsmState,
                    ];
                    (new_state, effects)
                }
                // Disarmed → treat as a spurious preAlarm (log warning, no state change)
                s => (s, vec![
                    AlarmEffect::AppendAudit {
                        source: "tydom_event",
                        event: "preAlarm_unexpected",
                        description: "preAlarm reçu en état désarmé — ignoré".into(),
                    },
                ]),
            }
        }

        AlarmInput::CdataIntrusion { zones } => {
            match state {
                // Already triggered — update event (keep same pre_arm)
                AlarmFsmState::Triggered { pre_arm } => {
                    let desc = format!("🚨 Alarme déclenchée par la CENTRALE (capteur physique — intrusion, mise à jour) — zones: {:?}", zones);
                    let pre_arm_ha = pre_arm.as_deref().map(|s| s.ha_state());
                    let new_state = AlarmFsmState::Triggered { pre_arm };
                    let effects = vec![
                        AlarmEffect::AppendAudit {
                            source: "tydom_event",
                            event: "intrusion",
                            description: desc.clone(),
                        },
                        AlarmEffect::PublishMqttEvent {
                            kind: "alarm_event",
                            description: desc,
                            extra: serde_json::json!({ "event": "intrusion", "zones": zones }),
                        },
                        AlarmEffect::RecordTriggered { pre_arm_ha },
                    ];
                    (new_state, effects)
                }
                // Any non-triggered → Triggered with pre_arm captured.
                // Pending { pre_arm } → unwrap to the real armed state (not "pending").
                s => {
                    let (pre_arm_ha, pre_arm): (Option<&'static str>, Option<Box<AlarmFsmState>>) =
                        match s {
                            AlarmFsmState::Disarmed => (None, None),
                            AlarmFsmState::Pending { pre_arm } => {
                                // Intrusion during entry delay: recover to the armed state,
                                // not to "pending" — the Pending wrapper is a transient delay.
                                (Some(pre_arm.ha_state()), Some(pre_arm))
                            }
                            other => (Some(other.ha_state()), Some(Box::new(other))),
                        };
                    let desc = format!("🚨 Alarme déclenchée par la CENTRALE (capteur physique — intrusion) — zones: {:?}", zones);
                    let new_state = AlarmFsmState::Triggered { pre_arm };
                    let effects = vec![
                        AlarmEffect::AppendAudit {
                            source: "tydom_event",
                            event: "intrusion",
                            description: desc.clone(),
                        },
                        AlarmEffect::PublishMqttEvent {
                            kind: "alarm_event",
                            description: desc,
                            extra: serde_json::json!({ "event": "intrusion", "zones": zones }),
                        },
                        AlarmEffect::RecordTriggered { pre_arm_ha },
                        AlarmEffect::PersistFsmState,
                    ];
                    (new_state, effects)
                }
            }
        }

        AlarmInput::CdataUnknown { name } => {
            let effects = vec![
                AlarmEffect::AppendAudit {
                    source: "tydom_event",
                    event: "unknown_event",
                    description: format!("Événement alarme inconnu '{}'", name),
                },
                AlarmEffect::PublishMqttEvent {
                    kind: "parse_warning",
                    description: format!("Événement alarme inconnu '{}' — possible nouveau type de déclenchement Tydom", name),
                    extra: serde_json::json!({ "unknown_event": name }),
                },
            ];
            (state, effects)
        }

        // ── Fallback data push attributes ──────────────────────────────────

        AlarmInput::PushAlarmSos { active: true } => {
            match state {
                // Already triggered — idempotent, just record
                AlarmFsmState::Triggered { pre_arm } => {
                    let pre_arm_ha = pre_arm.as_deref().map(|s| s.ha_state());
                    let new_state = AlarmFsmState::Triggered { pre_arm };
                    let effects = vec![
                        AlarmEffect::RecordTriggered { pre_arm_ha },
                        AlarmEffect::AppendAudit {
                            source: "tydom_push",
                            event: "alarm_sos_flag_active",
                            description: "alarmSOS=true (déjà triggered — idempotent)".into(),
                        },
                    ];
                    (new_state, effects)
                }
                // Any non-triggered → Triggered
                s => {
                    let pre_arm_ha: Option<&'static str> = match &s {
                        AlarmFsmState::Disarmed => None,
                        other => Some(other.ha_state()),
                    };
                    let pre_arm: Option<Box<AlarmFsmState>> = match s {
                        AlarmFsmState::Disarmed => None,
                        other => Some(Box::new(other)),
                    };
                    let new_state = AlarmFsmState::Triggered { pre_arm };
                    let effects = vec![
                        AlarmEffect::AppendAudit {
                            source: "tydom_push",
                            event: "alarm_sos_flag_active",
                            // alarmSOS is Tydom's generic "alarm actively sounding" flag —
                            // NOT specific to a physical panic-button press (it also fires
                            // alongside ordinary cdata:eventAlarm "intrusion" for normal
                            // sensor triggers). The real cause lives in last_trigger_event
                            // (cdata: event name + zones), not in this flag — don't assert
                            // a panic press the bridge cannot actually confirm.
                            description: "🚨 Alarme active (alarmSOS=true) — voir last_trigger_event pour la cause réelle".into(),
                        },
                        AlarmEffect::RecordTriggered { pre_arm_ha },
                        AlarmEffect::PersistFsmState,
                    ];
                    (new_state, effects)
                }
            }
        }

        AlarmInput::PushAlarmSos { active: false } => {
            match state {
                // alarmSOS cleared while triggered → fallback exit to Disarmed.
                // After a PANIC, Tydom does not send the "arret" cdata event on disarm —
                // it only pushes alarmSOS=false + alarmMode=OFF data attributes.
                // Without this branch the FSM stays stuck in Triggered forever.
                AlarmFsmState::Triggered { .. } => {
                    let effects = vec![
                        AlarmEffect::AppendAudit {
                            source: "tydom_push",
                            event: "alarmSOS_cleared_disarmed",
                            description: "alarmSOS=false en état triggered → disarmed (fallback — arret cdata non reçu après PANIC)".into(),
                        },
                        AlarmEffect::ClearTriggered,
                        AlarmEffect::SpawnAck,
                        AlarmEffect::PersistFsmState,
                    ];
                    (AlarmFsmState::Disarmed, effects)
                }
                // In any other state: no-op (SOS already clear, nothing to do)
                s => (s, vec![]),
            }
        }

        AlarmInput::PushAlarmState { raw } => {
            match raw.as_str() {
                "ON" | "ALARM" | "QUIET" => {
                    // Fallback triggered path (no cdata received)
                    match state {
                        AlarmFsmState::Triggered { pre_arm } => {
                            // Already triggered — idempotent
                            let pre_arm_ha = pre_arm.as_deref().map(|s| s.ha_state());
                            let effects = vec![
                                AlarmEffect::RecordTriggered { pre_arm_ha },
                            ];
                            (AlarmFsmState::Triggered { pre_arm }, effects)
                        }
                        s => {
                            let pre_arm_ha: Option<&'static str> = match &s {
                                AlarmFsmState::Disarmed => None,
                                other => Some(other.ha_state()),
                            };
                            let pre_arm: Option<Box<AlarmFsmState>> = match s {
                                AlarmFsmState::Disarmed => None,
                                other => Some(Box::new(other)),
                            };
                            let desc = format!("🚨 alarmState={} → triggered (push direct, sans eventAlarm)", raw);
                            let new_state = AlarmFsmState::Triggered { pre_arm };
                            let effects = vec![
                                AlarmEffect::AppendAudit {
                                    source: "tydom_push",
                                    event: "alarmState_triggered",
                                    description: desc.clone(),
                                },
                                AlarmEffect::PublishMqttEvent {
                                    kind: "alarm_event",
                                    description: desc,
                                    extra: serde_json::json!({
                                        "event": "triggered_data_push",
                                        "alarmState": raw,
                                    }),
                                },
                                AlarmEffect::RecordTriggered { pre_arm_ha },
                                AlarmEffect::PersistFsmState,
                            ];
                            (new_state, effects)
                        }
                    }
                }
                "DELAYED" => {
                    // Entry delay — only meaningful when currently armed
                    match state {
                        s @ (AlarmFsmState::ArmedAway | AlarmFsmState::ArmedHome | AlarmFsmState::ArmedNight) => {
                            let new_state = AlarmFsmState::Pending { pre_arm: Box::new(s) };
                            let effects = vec![
                                AlarmEffect::PersistFsmState,
                            ];
                            (new_state, effects)
                        }
                        // Disarmed or already Triggered → no-op
                        s => (s, vec![]),
                    }
                }
                _ => {
                    // "OFF" and anything else → no-op (wait for cdata or mode push)
                    (state, vec![])
                }
            }
        }

        // Tydom is the source of truth — always follow alarmMode pushes.
        // The FSM maps Tydom's raw mode values to HA states and deduplicates.
        // It does NOT gate transitions based on expected sequences.
        AlarmInput::PushAlarmMode { raw } => {
            match raw.as_str() {
                "ON" | "VACATION" | "CUSTOM" => match state {
                    AlarmFsmState::ArmedAway => (state, vec![]),  // idempotent
                    // During Triggered/Pending, alarmMode reflects the pre-trigger mode (the alarm
                    // was armed when it triggered). This value arrives on every refresh_all and must
                    // NOT exit the active alarm state. Only alarmMode=OFF exits Triggered.
                    AlarmFsmState::Triggered { .. } | AlarmFsmState::Pending { .. } => (state, vec![]),
                    _ => {
                        let effects = vec![
                            AlarmEffect::PersistFsmState,
                            AlarmEffect::ClearPendingCommand,
                            AlarmEffect::AppendAudit {
                                source: "tydom_push",
                                event: "alarmMode_armed_away",
                                description: format!("alarmMode={} → armed_away", raw),
                            },
                        ];
                        (AlarmFsmState::ArmedAway, effects)
                    }
                },

                "ZONE" | "PART" | "HOME_ARM" => match state {
                    AlarmFsmState::ArmedHome => (state, vec![]),  // idempotent
                    // Same reasoning: pre-trigger mode must not exit Triggered/Pending.
                    AlarmFsmState::Triggered { .. } | AlarmFsmState::Pending { .. } => (state, vec![]),
                    _ => {
                        let effects = vec![
                            AlarmEffect::PersistFsmState,
                            AlarmEffect::ClearPendingCommand,
                            AlarmEffect::AppendAudit {
                                source: "tydom_push",
                                event: "alarmMode_armed_home",
                                description: format!("alarmMode={} → armed_home", raw),
                            },
                        ];
                        (AlarmFsmState::ArmedHome, effects)
                    }
                },

                "NIGHT_ARM" => match state {
                    AlarmFsmState::ArmedNight => (state, vec![]),  // idempotent
                    // Same reasoning: pre-trigger mode must not exit Triggered/Pending.
                    AlarmFsmState::Triggered { .. } | AlarmFsmState::Pending { .. } => (state, vec![]),
                    _ => {
                        let effects = vec![
                            AlarmEffect::PersistFsmState,
                            AlarmEffect::ClearPendingCommand,
                            AlarmEffect::AppendAudit {
                                source: "tydom_push",
                                event: "alarmMode_armed_night",
                                description: format!("alarmMode={} → armed_night", raw),
                            },
                        ];
                        (AlarmFsmState::ArmedNight, effects)
                    }
                },

                "OFF" | "MAINTENANCE" => match state {
                    AlarmFsmState::Disarmed => (state, vec![]),  // already disarmed
                    // Triggered: alarmMode=OFF confirms the alarm was disarmed by Tydom.
                    // After PANIC, Tydom sends alarmMode=OFF (not arret cdata) — exit here
                    // so the watchdog doesn't loop DISARM forever.
                    AlarmFsmState::Triggered { .. } => {
                        let effects = vec![
                            AlarmEffect::AppendAudit {
                                source: "tydom_push",
                                event: "alarmMode_OFF_exit_triggered",
                                description: format!("alarmMode={} reçu en triggered → disarmed (fallback — arret cdata non reçu)", raw),
                            },
                            AlarmEffect::ClearTriggered,
                            AlarmEffect::SpawnAck,
                            AlarmEffect::PersistFsmState,
                        ];
                        (AlarmFsmState::Disarmed, effects)
                    }
                    // Armed or Pending: fallback disarm (cdata missed)
                    _ => {
                        let effects = vec![
                            AlarmEffect::PersistFsmState,
                            AlarmEffect::AppendAudit {
                                source: "tydom_push",
                                event: "alarmMode_disarmed_fallback",
                                description: format!("alarmMode={} → disarmed (fallback, cdata manqué?)", raw),
                            },
                        ];
                        (AlarmFsmState::Disarmed, effects)
                    }
                },

                _ => (state, vec![]),  // unknown mode → no-op
            }
        }

        // ── MQTT commands from HA ──────────────────────────────────────────

        AlarmInput::CommandArm { target } => {
            let effects = vec![
                AlarmEffect::WritePendingCommand { target },
                AlarmEffect::AppendAudit {
                    source: "mqtt_cmd",
                    event: "ARM",
                    description: format!("Commande ARM {:?} envoyée à Tydom", target),
                },
            ];
            // State unchanged — Tydom confirmation (cdata/push) drives the state.
            // The real alarmCmd/zoneCmd send + 2s/5s watchdog are in command_router.
            (state, effects)
        }

        AlarmInput::CommandDisarm => {
            let effects = vec![
                // Clear disk command_queue immediately on DISARM command receipt.
                // Without this, a disk ARM_* entry (written by the preceding CommandArm)
                // survives if the bridge crashes in the 1-3s window between alarmCmd=OFF
                // HTTP 200 and the cdata:arret push — causing a spurious re-arm on restart.
                // Safe: if DISARM transport fails, in-memory PendingCommand handles the retry.
                AlarmEffect::ClearPendingCommand,
                AlarmEffect::AppendAudit {
                    source: "mqtt_cmd",
                    event: "DISARM",
                    description: "Commande DISARM envoyée à Tydom".into(),
                },
            ];
            (state, effects)
        }

        AlarmInput::CommandTrigger => {
            let effects = vec![
                AlarmEffect::AppendAudit {
                    source: "mqtt_cmd",
                    event: "PANIC",
                    description: "🚨 Commande PANIC envoyée à Tydom".into(),
                },
            ];
            (state, effects)
        }

        AlarmInput::CommandAck => {
            let effects = vec![
                AlarmEffect::AppendAudit {
                    source: "mqtt_cmd",
                    event: "ACK",
                    description: "Commande ACK envoyée à Tydom".into(),
                },
            ];
            (state, effects)
        }
    }
}

// ── Tests ──────────────────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn disarmed() -> AlarmFsmState { AlarmFsmState::Disarmed }
    fn armed_away() -> AlarmFsmState { AlarmFsmState::ArmedAway }
    fn armed_home() -> AlarmFsmState { AlarmFsmState::ArmedHome }
    fn armed_night() -> AlarmFsmState { AlarmFsmState::ArmedNight }
    fn pending_away() -> AlarmFsmState { AlarmFsmState::Pending { pre_arm: Box::new(armed_away()) } }
    fn triggered_away() -> AlarmFsmState { AlarmFsmState::Triggered { pre_arm: Some(Box::new(armed_away())) } }
    fn triggered_disarmed() -> AlarmFsmState { AlarmFsmState::Triggered { pre_arm: None } }

    fn has_effect(effects: &[AlarmEffect], check: impl Fn(&AlarmEffect) -> bool) -> bool {
        effects.iter().any(check)
    }

    // ── ha_state() ────────────────────────────────────────────────────────

    #[test]
    fn ha_state_all_variants() {
        assert_eq!(disarmed().ha_state(), "disarmed");
        assert_eq!(armed_away().ha_state(), "armed_away");
        assert_eq!(armed_home().ha_state(), "armed_home");
        assert_eq!(armed_night().ha_state(), "armed_night");
        assert_eq!(pending_away().ha_state(), "pending");
        assert_eq!(triggered_away().ha_state(), "triggered");
        assert_eq!(triggered_disarmed().ha_state(), "triggered");
    }

    #[test]
    fn is_armed_predicate() {
        assert!(!disarmed().is_armed());
        assert!(armed_away().is_armed());
        assert!(armed_home().is_armed());
        assert!(armed_night().is_armed());
        assert!(!pending_away().is_armed());
        assert!(!triggered_away().is_armed());
    }

    // ── CdataDisarmed ─────────────────────────────────────────────────────

    #[test]
    fn cdata_disarmed_from_armed_away() {
        let (state, effects) = transition(armed_away(), AlarmInput::CdataDisarmed);
        assert_eq!(state, disarmed());
        assert!(!has_effect(&effects, |e| matches!(e, AlarmEffect::SpawnAck)), "no ACK on a plain disarm");
        assert!(!has_effect(&effects, |e| matches!(e, AlarmEffect::ClearTriggered)));
    }

    #[test]
    fn cdata_disarmed_from_triggered_clears_triggered() {
        let (state, effects) = transition(triggered_away(), AlarmInput::CdataDisarmed);
        assert_eq!(state, disarmed());
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::ClearTriggered)));
    }

    #[test]
    fn cdata_disarmed_from_disarmed_is_idempotent() {
        let (state, _) = transition(disarmed(), AlarmInput::CdataDisarmed);
        assert_eq!(state, disarmed());
    }

    #[test]
    fn cdata_disarmed_from_pending() {
        let (state, _) = transition(pending_away(), AlarmInput::CdataDisarmed);
        assert_eq!(state, disarmed());
    }

    // ── CdataArmedFull ────────────────────────────────────────────────────

    #[test]
    fn cdata_armed_full_from_disarmed() {
        let (state, _) = transition(disarmed(), AlarmInput::CdataArmedFull);
        assert_eq!(state, armed_away());
    }

    #[test]
    fn cdata_armed_full_from_triggered_clears() {
        let (state, effects) = transition(triggered_away(), AlarmInput::CdataArmedFull);
        assert_eq!(state, armed_away());
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::ClearTriggered)));
    }

    // ── CdataArmedZone ────────────────────────────────────────────────────

    #[test]
    fn cdata_armed_zone_home() {
        let (state, _) = transition(disarmed(), AlarmInput::CdataArmedZone { mode: ZoneMode::Home });
        assert_eq!(state, armed_home());
    }

    #[test]
    fn cdata_armed_zone_night() {
        let (state, _) = transition(disarmed(), AlarmInput::CdataArmedZone { mode: ZoneMode::Night });
        assert_eq!(state, armed_night());
    }

    // ── CdataPreAlarm ─────────────────────────────────────────────────────

    #[test]
    fn cdata_pre_alarm_from_armed_away() {
        let (state, _) = transition(armed_away(), AlarmInput::CdataPreAlarm { zones: vec![1, 2] });
        assert!(matches!(state, AlarmFsmState::Pending { pre_arm } if *pre_arm == armed_away()));
    }

    #[test]
    fn cdata_pre_alarm_from_armed_home() {
        let (state, _) = transition(armed_home(), AlarmInput::CdataPreAlarm { zones: vec![] });
        assert!(matches!(state, AlarmFsmState::Pending { pre_arm } if *pre_arm == armed_home()));
    }

    #[test]
    fn cdata_pre_alarm_from_armed_night() {
        let (state, _) = transition(armed_night(), AlarmInput::CdataPreAlarm { zones: vec![] });
        assert!(matches!(state, AlarmFsmState::Pending { pre_arm } if *pre_arm == armed_night()));
    }

    #[test]
    fn cdata_pre_alarm_from_pending_is_noop() {
        let (state, effects) = transition(pending_away(), AlarmInput::CdataPreAlarm { zones: vec![] });
        assert!(matches!(state, AlarmFsmState::Pending { .. }));
        assert!(effects.is_empty());
    }

    #[test]
    fn cdata_pre_alarm_from_triggered_is_noop() {
        let (state, effects) = transition(triggered_away(), AlarmInput::CdataPreAlarm { zones: vec![] });
        assert!(state.is_triggered());
        assert!(effects.is_empty());
    }

    #[test]
    fn cdata_pre_alarm_from_disarmed_is_logged() {
        let (state, effects) = transition(disarmed(), AlarmInput::CdataPreAlarm { zones: vec![] });
        assert_eq!(state, disarmed()); // no state change
        assert!(!effects.is_empty()); // but logged
    }

    // ── CdataIntrusion ────────────────────────────────────────────────────

    #[test]
    fn cdata_intrusion_from_armed_away() {
        let (state, effects) = transition(armed_away(), AlarmInput::CdataIntrusion { zones: vec![1] });
        assert!(matches!(&state, AlarmFsmState::Triggered { pre_arm: Some(p) } if **p == armed_away()));
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::RecordTriggered { pre_arm_ha: Some("armed_away") })));
    }

    #[test]
    fn cdata_intrusion_from_disarmed() {
        let (state, effects) = transition(disarmed(), AlarmInput::CdataIntrusion { zones: vec![] });
        assert!(matches!(&state, AlarmFsmState::Triggered { pre_arm: None }));
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::RecordTriggered { pre_arm_ha: None })));
    }

    #[test]
    fn cdata_intrusion_from_triggered_is_update_only() {
        let (state, effects) = transition(triggered_away(), AlarmInput::CdataIntrusion { zones: vec![2] });
        assert!(state.is_triggered());
        assert!(!has_effect(&effects, |e| matches!(e, AlarmEffect::PersistFsmState))); // no persist
    }

    #[test]
    fn cdata_intrusion_from_pending() {
        let (state, effects) = transition(pending_away(), AlarmInput::CdataIntrusion { zones: vec![1] });
        // Pending { pre_arm: ArmedAway } → Triggered { pre_arm: ArmedAway }
        // The Pending wrapper is unwrapped: recovery should re-arm to ArmedAway, not "pending".
        assert!(matches!(&state, AlarmFsmState::Triggered { pre_arm: Some(p) } if **p == armed_away()));
        // RecordTriggered should carry "armed_away", not "pending"
        assert!(has_effect(&effects, |e| matches!(e,
            AlarmEffect::RecordTriggered { pre_arm_ha: Some(ha) } if *ha == "armed_away"
        )));
    }

    // ── CdataUnknown ─────────────────────────────────────────────────────

    #[test]
    fn cdata_unknown_is_noop_with_parse_warning() {
        let (state, effects) = transition(armed_away(), AlarmInput::CdataUnknown { name: "futureEvent".into() });
        assert_eq!(state, armed_away()); // unchanged
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::PublishMqttEvent { kind: "parse_warning", .. })));
    }

    // ── PushAlarmSos ─────────────────────────────────────────────────────

    #[test]
    fn push_alarm_sos_true_from_armed() {
        let (state, _) = transition(armed_away(), AlarmInput::PushAlarmSos { active: true });
        assert!(state.is_triggered());
    }

    #[test]
    fn push_alarm_sos_true_from_triggered_is_idempotent() {
        let (state, _) = transition(triggered_away(), AlarmInput::PushAlarmSos { active: true });
        assert!(state.is_triggered());
    }

    #[test]
    fn push_alarm_sos_false_from_triggered_exits_to_disarmed() {
        // After PANIC, Tydom sends alarmSOS=false on disarm (no arret cdata).
        // The FSM must exit Triggered and publish disarmed.
        let (state, effects) = transition(triggered_away(), AlarmInput::PushAlarmSos { active: false });
        assert_eq!(state, disarmed());
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::ClearTriggered)));
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::SpawnAck)));
    }

    #[test]
    fn push_alarm_sos_false_from_other_states_is_noop() {
        for initial in [disarmed(), armed_away()] {
            let (state, effects) = transition(initial.clone(), AlarmInput::PushAlarmSos { active: false });
            assert_eq!(state, initial);
            assert!(effects.is_empty());
        }
    }

    // ── PushAlarmState ────────────────────────────────────────────────────

    #[test]
    fn push_alarm_state_triggered_values() {
        for raw in ["ON", "ALARM", "QUIET"] {
            let (state, _) = transition(armed_away(), AlarmInput::PushAlarmState { raw: raw.into() });
            assert!(state.is_triggered(), "alarmState={} must trigger", raw);
        }
    }

    #[test]
    fn push_alarm_state_triggered_from_already_triggered_is_idempotent() {
        let (state, _) = transition(triggered_away(), AlarmInput::PushAlarmState { raw: "ON".into() });
        assert!(state.is_triggered());
    }

    #[test]
    fn push_alarm_state_delayed_from_armed() {
        for initial in [armed_away(), armed_home(), armed_night()] {
            let (state, _) = transition(initial, AlarmInput::PushAlarmState { raw: "DELAYED".into() });
            assert!(matches!(state, AlarmFsmState::Pending { .. }));
        }
    }

    #[test]
    fn push_alarm_state_delayed_from_disarmed_is_noop() {
        let (state, effects) = transition(disarmed(), AlarmInput::PushAlarmState { raw: "DELAYED".into() });
        assert_eq!(state, disarmed());
        assert!(effects.is_empty());
    }

    #[test]
    fn push_alarm_state_off_is_always_noop() {
        let (state, effects) = transition(armed_away(), AlarmInput::PushAlarmState { raw: "OFF".into() });
        assert_eq!(state, armed_away());
        assert!(effects.is_empty());
    }

    // ── PushAlarmMode ─────────────────────────────────────────────────────

    #[test]
    fn push_alarm_mode_on_from_disarmed() {
        let (state, _) = transition(disarmed(), AlarmInput::PushAlarmMode { raw: "ON".into() });
        assert_eq!(state, armed_away());
    }

    #[test]
    fn push_alarm_mode_on_always_follows_tydom() {
        // Tydom is the source of truth — alarmMode=ON always means armed_away,
        // regardless of what the FSM currently thinks.
        for initial in [disarmed(), armed_home(), armed_night()] {
            let (state, _) = transition(initial.clone(), AlarmInput::PushAlarmMode { raw: "ON".into() });
            assert_eq!(state, armed_away());
        }
        // Idempotent when already armed_away
        let (state, effects) = transition(armed_away(), AlarmInput::PushAlarmMode { raw: "ON".into() });
        assert_eq!(state, armed_away());
        assert!(effects.is_empty());
    }

    #[test]
    fn push_alarm_mode_zone_from_disarmed() {
        for raw in ["ZONE", "PART", "HOME_ARM"] {
            let (state, _) = transition(disarmed(), AlarmInput::PushAlarmMode { raw: raw.into() });
            assert_eq!(state, armed_home(), "mode={}", raw);
        }
    }

    #[test]
    fn push_alarm_mode_night_arm_from_disarmed() {
        let (state, _) = transition(disarmed(), AlarmInput::PushAlarmMode { raw: "NIGHT_ARM".into() });
        assert_eq!(state, armed_night());
    }

    #[test]
    fn push_alarm_mode_off_from_armed_is_fallback_disarm() {
        for initial in [armed_away(), armed_home(), armed_night(), pending_away()] {
            let (state, _) = transition(initial, AlarmInput::PushAlarmMode { raw: "OFF".into() });
            assert_eq!(state, disarmed());
        }
    }

    #[test]
    fn push_alarm_mode_off_from_disarmed_is_noop() {
        let (state, effects) = transition(disarmed(), AlarmInput::PushAlarmMode { raw: "OFF".into() });
        assert_eq!(state, disarmed());
        assert!(effects.is_empty());
    }

    #[test]
    fn push_alarm_mode_off_from_triggered_exits_to_disarmed() {
        // alarmMode=OFF is Tydom's fallback disarm confirmation after PANIC.
        // The FSM must exit Triggered (not wait forever for arret cdata).
        let (state, effects) = transition(triggered_away(), AlarmInput::PushAlarmMode { raw: "OFF".into() });
        assert_eq!(state, disarmed());
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::ClearTriggered)));
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::SpawnAck)));
    }

    // ── CommandArm ────────────────────────────────────────────────────────

    #[test]
    fn command_arm_does_not_change_state() {
        // Optimistic publish forbidden: the command never changes FSM state — only a
        // Tydom confirmation push does. The real send lives in command_router.
        for initial in [disarmed(), armed_away(), triggered_away()] {
            let (state, effects) = transition(initial.clone(), AlarmInput::CommandArm { target: ArmTarget::Away });
            assert_eq!(state, initial);
            // Live effect: persists the pending ARM for post-reconnect replay.
            assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::WritePendingCommand { .. })));
        }
    }

    #[test]
    fn command_arm_writes_pending() {
        let (_, effects) = transition(disarmed(), AlarmInput::CommandArm { target: ArmTarget::Away });
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::WritePendingCommand { .. })));
    }

    // ── CommandDisarm ─────────────────────────────────────────────────────

    #[test]
    fn command_disarm_does_not_change_state() {
        let (state, effects) = transition(armed_away(), AlarmInput::CommandDisarm);
        assert_eq!(state, armed_away());
        // Live effect: clears the disk pending queue so no spurious re-arm on crash.
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::ClearPendingCommand)));
    }

    #[test]
    fn command_disarm_clears_pending_command_immediately() {
        // Safety: if bridge crashes between alarmCmd=OFF HTTP 200 and cdata:arret push,
        // the disk command_queue (written by the preceding CommandArm) must already be
        // cleared — otherwise the bridge re-arms on restart when the user intended to disarm.
        for state in [armed_away(), armed_home(), armed_night()] {
            let (_, effects) = transition(state, AlarmInput::CommandDisarm);
            assert!(
                has_effect(&effects, |e| matches!(e, AlarmEffect::ClearPendingCommand)),
                "CommandDisarm must produce ClearPendingCommand to prevent spurious re-arm after crash"
            );
        }
    }

    // ── CommandTrigger ────────────────────────────────────────────────────

    #[test]
    fn command_trigger_no_state_change() {
        let (state, effects) = transition(armed_away(), AlarmInput::CommandTrigger);
        assert_eq!(state, armed_away());
        // Live effect: audit trail. The real PANIC send is in command_router.
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::AppendAudit { event: "PANIC", .. })));
    }

    // ── CommandAck ────────────────────────────────────────────────────────

    #[test]
    fn command_ack_no_state_change() {
        let (state, effects) = transition(disarmed(), AlarmInput::CommandAck);
        assert_eq!(state, disarmed());
        // Live effect: audit trail. The real ACK send is in command_router.
        assert!(has_effect(&effects, |e| matches!(e, AlarmEffect::AppendAudit { event: "ACK", .. })));
    }

    // ── ArmTarget helpers ─────────────────────────────────────────────────

    #[test]
    fn arm_target_ha_state_mapping() {
        assert_eq!(ArmTarget::Away.ha_state(),  "armed_away");
        assert_eq!(ArmTarget::Home.ha_state(),  "armed_home");
        assert_eq!(ArmTarget::Night.ha_state(), "armed_night");
    }

    #[test]
    fn arm_target_to_fsm_state() {
        assert_eq!(ArmTarget::Away.to_fsm_state(),  armed_away());
        assert_eq!(ArmTarget::Home.to_fsm_state(),  armed_home());
        assert_eq!(ArmTarget::Night.to_fsm_state(), armed_night());
    }

    // ── Pre-arm preservation ──────────────────────────────────────────────

    #[test]
    fn pre_arm_preserved_through_pending_to_triggered() {
        // ArmedHome → Pending{ArmedHome} → Triggered{ArmedHome}
        // Pending is unwrapped: the real armed state (ArmedHome) is stored in Triggered,
        // so auto-recovery can re-arm to armed_home, not back to "pending".
        let (pending, _) = transition(armed_home(), AlarmInput::CdataPreAlarm { zones: vec![] });
        let (triggered, effects) = transition(pending, AlarmInput::CdataIntrusion { zones: vec![1] });
        assert!(matches!(&triggered, AlarmFsmState::Triggered { pre_arm: Some(p) }
            if matches!(p.as_ref(), AlarmFsmState::ArmedHome)));
        // RecordTriggered carries "armed_home"
        assert!(has_effect(&effects, |e| matches!(e,
            AlarmEffect::RecordTriggered { pre_arm_ha: Some(ha) } if *ha == "armed_home"
        )));
    }

    #[test]
    fn pre_arm_state_accessor() {
        let s = AlarmFsmState::Pending { pre_arm: Box::new(armed_away()) };
        assert_eq!(s.pre_arm_state(), Some(&armed_away()));
        assert_eq!(armed_away().pre_arm_state(), None);
    }

    // ── VACATION, CUSTOM alarmMode values ─────────────────────────────────

    #[test]
    fn push_alarm_mode_vacation_custom_from_disarmed() {
        for raw in ["VACATION", "CUSTOM"] {
            let (state, _) = transition(disarmed(), AlarmInput::PushAlarmMode { raw: raw.into() });
            assert_eq!(state, armed_away(), "mode={}", raw);
        }
    }

    // ── PushAlarmMode must NOT exit Triggered/Pending on arm values ──────────
    // alarmMode reflects the pre-trigger arm mode and is sent on every refresh_all.
    // Accepting it would cause the FSM to oscillate Triggered→ArmedAway every 30s.
    // Only alarmMode=OFF exits Triggered state (that IS a real disarm confirmation).

    #[test]
    fn push_alarm_mode_arm_values_do_not_exit_triggered() {
        let triggered = AlarmFsmState::Triggered { pre_arm: Some(Box::new(armed_away())) };
        for raw in ["ON", "VACATION", "CUSTOM", "ZONE", "PART", "HOME_ARM", "NIGHT_ARM"] {
            let (state, effects) = transition(triggered.clone(), AlarmInput::PushAlarmMode { raw: raw.into() });
            assert!(matches!(state, AlarmFsmState::Triggered { .. }),
                "alarmMode={} should NOT exit Triggered state (got {:?})", raw, state);
            assert!(effects.is_empty(), "alarmMode={} from Triggered should emit no effects", raw);
        }
    }

    #[test]
    fn push_alarm_mode_arm_values_do_not_exit_pending() {
        let pending = AlarmFsmState::Pending { pre_arm: Box::new(armed_away()) };
        for raw in ["ON", "ZONE", "HOME_ARM", "NIGHT_ARM"] {
            let (state, effects) = transition(pending.clone(), AlarmInput::PushAlarmMode { raw: raw.into() });
            assert!(matches!(state, AlarmFsmState::Pending { .. }),
                "alarmMode={} should NOT exit Pending state (got {:?})", raw, state);
            assert!(effects.is_empty(), "alarmMode={} from Pending should emit no effects", raw);
        }
    }

    #[test]
    fn push_alarm_mode_off_still_exits_triggered() {
        // Confirm the disarm-from-triggered path still works (guard against regression).
        let triggered = AlarmFsmState::Triggered { pre_arm: Some(Box::new(armed_away())) };
        let (state, effects) = transition(triggered, AlarmInput::PushAlarmMode { raw: "OFF".into() });
        assert_eq!(state, disarmed(), "alarmMode=OFF must exit Triggered (real disarm signal)");
        assert!(effects.iter().any(|e| matches!(e, AlarmEffect::ClearTriggered)));
    }

    // ── MAINTENANCE → disarmed ────────────────────────────────────────────

    #[test]
    fn push_alarm_mode_maintenance_from_armed_is_fallback_disarm() {
        let (state, _) = transition(armed_away(), AlarmInput::PushAlarmMode { raw: "MAINTENANCE".into() });
        assert_eq!(state, disarmed());
    }
}
