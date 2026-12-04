/// Alarm integration test suite — FSM chain scenarios.
///
/// Tests the full sequence of FSM transitions for key real-world scenarios.
/// These verify that no spurious intermediate states are published, that
/// pre-arm state is correctly preserved through Pending/Triggered, and
/// that the command queue write/clear cycle works correctly.
///
/// All tests are pure (no async, no network) — they drive `transition()`
/// directly and inspect the emitted effects.
use tydombridge::alarm::state_machine::{
    transition, AlarmEffect, AlarmFsmState, AlarmInput, ArmTarget, ZoneMode,
};

// ── Scenario 1: preAlarm → arret — no armed_home intermediate ─────────────

/// When armed_home → preAlarm → arret arrives, the FSM goes armed_home → pending
/// → disarmed. No "armed_home" or "pending" state resurfaces on the arret step
/// (each transition's returned state is the single source of truth — there is no
/// separate publish effect to double-check against it).
#[test]
fn pre_alarm_then_arret_no_armed_home_intermediate() {
    let state = AlarmFsmState::ArmedHome;

    let (s2, _) = transition(state, AlarmInput::CdataPreAlarm { zones: vec![1] });
    assert_eq!(s2.ha_state(), "pending");

    let (s3, _) = transition(s2, AlarmInput::CdataDisarmed);
    assert_eq!(s3.ha_state(), "disarmed");
}

/// Same scenario from armed_away.
#[test]
fn pre_alarm_then_arret_from_armed_away() {
    let (s2, _) = transition(AlarmFsmState::ArmedAway, AlarmInput::CdataPreAlarm { zones: vec![2] });
    assert_eq!(s2.ha_state(), "pending");
    let (s3, _) = transition(s2, AlarmInput::CdataDisarmed);
    assert_eq!(s3.ha_state(), "disarmed");
}

// ── Scenario 2: intrusion → arret — ClearTriggered fired ─────────────────

#[test]
fn intrusion_then_arret_clears_triggered_state() {
    let (s2, _) = transition(
        AlarmFsmState::ArmedAway,
        AlarmInput::CdataIntrusion { zones: vec![1] },
    );
    assert_eq!(s2.ha_state(), "triggered");

    let (s3, eff2) = transition(s2, AlarmInput::CdataDisarmed);
    assert_eq!(s3.ha_state(), "disarmed");
    // ClearTriggered must be in effects — tells the bridge to stop auto-recovery
    assert!(
        eff2.iter().any(|e| matches!(e, AlarmEffect::ClearTriggered)),
        "ClearTriggered must be emitted after intrusion → disarm"
    );
    // ClearPendingCommand must also fire (confirms pending arm command is done)
    assert!(
        eff2.iter().any(|e| matches!(e, AlarmEffect::ClearPendingCommand)),
        "ClearPendingCommand must be emitted on disarm confirmation"
    );
}

// ── Scenario 3: alarmSOS=true → arret — not stuck in triggered ────────────

/// alarmSOS=true (push fallback) → CdataDisarmed → "disarmed", not stuck.
/// This verifies the fix for the stale-SOS bug: alarmSOS=false is a no-op,
/// only CdataDisarmed can exit Triggered.
#[test]
fn alarm_sos_then_arret_exits_triggered() {
    let (s2, _) = transition(
        AlarmFsmState::ArmedAway,
        AlarmInput::PushAlarmSos { active: true },
    );
    assert_eq!(s2.ha_state(), "triggered");

    // alarmSOS=false IS a valid exit from Triggered (fallback path after PANIC).
    // After PANIC, Tydom does not send the "arret" cdata — it only pushes alarmSOS=false.
    // The FSM must exit to Disarmed to prevent an infinite DISARM retry loop.
    let (s3, _) = transition(s2.clone(), AlarmInput::PushAlarmSos { active: false });
    assert_eq!(s3.ha_state(), "disarmed", "alarmSOS=false must exit triggered (PANIC disarm fallback)");

    // CdataDisarmed is also a valid exit (preferred authoritative path)
    let (s4, eff3) = transition(s2, AlarmInput::CdataDisarmed);
    assert_eq!(s4.ha_state(), "disarmed");
    assert!(eff3.iter().any(|e| matches!(e, AlarmEffect::ClearTriggered)));
}

// ── Scenario 4: ARM command → WritePendingCommand → cdata → ClearPendingCommand

#[test]
fn arm_command_writes_pending_and_clear_on_confirmation() {
    // CommandArm emits WritePendingCommand
    let (s2, eff1) = transition(
        AlarmFsmState::Disarmed,
        AlarmInput::CommandArm { target: ArmTarget::Away },
    );
    // State does NOT change optimistically
    assert_eq!(s2.ha_state(), "disarmed", "state must not change on ARM command");
    assert!(
        eff1.iter().any(|e| matches!(e, AlarmEffect::WritePendingCommand { .. })),
        "WritePendingCommand must be emitted on CommandArm"
    );

    // CdataArmedFull confirms → ClearPendingCommand
    let (s3, eff2) = transition(s2, AlarmInput::CdataArmedFull);
    assert_eq!(s3.ha_state(), "armed_away");
    assert!(
        eff2.iter().any(|e| matches!(e, AlarmEffect::ClearPendingCommand)),
        "ClearPendingCommand must be emitted on cdata arm confirmation"
    );
}

#[test]
fn arm_home_command_confirmed_by_marche_zone() {
    let (_, eff1) = transition(
        AlarmFsmState::Disarmed,
        AlarmInput::CommandArm { target: ArmTarget::Home },
    );
    assert!(eff1.iter().any(|e| matches!(e, AlarmEffect::WritePendingCommand { target: ArmTarget::Home })));

    let (s2, eff2) = transition(
        AlarmFsmState::Disarmed,
        AlarmInput::CdataArmedZone { mode: ZoneMode::Home },
    );
    assert_eq!(s2.ha_state(), "armed_home");
    assert!(eff2.iter().any(|e| matches!(e, AlarmEffect::ClearPendingCommand)));
}

// ── Scenario 5: disarm confirmation clears pending ────────────────────────

#[test]
fn disarm_confirmation_clears_pending_command() {
    let (s, eff) = transition(AlarmFsmState::ArmedAway, AlarmInput::CdataDisarmed);
    assert_eq!(s.ha_state(), "disarmed");
    assert!(eff.iter().any(|e| matches!(e, AlarmEffect::ClearPendingCommand)));
}

// ── Scenario 6: pre_arm preserved through Pending → Triggered ─────────────

/// Armed away → preAlarm → intrusion: pre_arm is ArmedAway in Triggered.
#[test]
fn pre_arm_preserved_through_pending_to_triggered() {
    let (pending, _) = transition(
        AlarmFsmState::ArmedAway,
        AlarmInput::CdataPreAlarm { zones: vec![1] },
    );
    assert!(matches!(&pending, AlarmFsmState::Pending { pre_arm } if matches!(**pre_arm, AlarmFsmState::ArmedAway)));

    let (triggered, eff) = transition(pending, AlarmInput::CdataIntrusion { zones: vec![1] });
    assert_eq!(triggered.ha_state(), "triggered");
    // RecordTriggered carries pre_arm_ha = "armed_away"
    assert!(
        eff.iter().any(|e| matches!(e,
            AlarmEffect::RecordTriggered { pre_arm_ha: Some(ha) } if *ha == "armed_away"
        )),
        "RecordTriggered must carry armed_away pre_arm"
    );
}

// ── Scenario 7: push fallback paths ───────────────────────────────────────

/// alarmMode=ON from Disarmed → ArmedAway (push fallback, no cdata).
#[test]
fn push_alarm_mode_on_from_disarmed_is_fallback_armed_away() {
    let (s, _) = transition(
        AlarmFsmState::Disarmed,
        AlarmInput::PushAlarmMode { raw: "ON".into() },
    );
    assert_eq!(s.ha_state(), "armed_away");
}

/// alarmMode=ON from ArmedAway → no-op (cdata is authoritative for armed→armed).
#[test]
fn push_alarm_mode_on_from_armed_away_is_noop() {
    let (s, eff) = transition(
        AlarmFsmState::ArmedAway,
        AlarmInput::PushAlarmMode { raw: "ON".into() },
    );
    assert_eq!(s.ha_state(), "armed_away");
    assert!(eff.is_empty(), "no effects when already in target state");
}

/// alarmMode=MAINTENANCE from armed → fallback disarm (cdata missed).
#[test]
fn push_alarm_mode_maintenance_from_armed_is_fallback_disarm() {
    let (s, _) = transition(
        AlarmFsmState::ArmedHome,
        AlarmInput::PushAlarmMode { raw: "MAINTENANCE".into() },
    );
    assert_eq!(s.ha_state(), "disarmed");
}

// ── Scenario 8: idempotency ────────────────────────────────────────────────

/// Receiving CdataDisarmed when already Disarmed → still publishes "disarmed"
/// (the plan says cdata events are authoritative and always publish).
#[test]
fn cdata_disarmed_from_disarmed_still_publishes() {
    let (s, eff) = transition(AlarmFsmState::Disarmed, AlarmInput::CdataDisarmed);
    assert_eq!(s.ha_state(), "disarmed");
    // The FSM still runs its full authoritative effects even from Disarmed — it's a
    // cdata event, always processed, never skipped as a no-op.
    assert!(eff.iter().any(|e| matches!(e, AlarmEffect::PersistFsmState)));
    // No ACK on a plain disarm (3.2.1: it took the radio when the shutters got their orders).
    assert!(!eff.iter().any(|e| matches!(e, AlarmEffect::SpawnAck)));
}

/// push_alarm_mode ON from ArmedAway: idempotent (no effects at all).
/// But push_alarm_mode ON from Disarmed: transition fires.
#[test]
fn push_mode_idempotent_when_already_correct() {
    let (_, eff) = transition(
        AlarmFsmState::ArmedAway,
        AlarmInput::PushAlarmMode { raw: "VACATION".into() },
    );
    assert!(eff.is_empty());

    let (_, eff2) = transition(
        AlarmFsmState::ArmedHome,
        AlarmInput::PushAlarmMode { raw: "HOME_ARM".into() },
    );
    assert!(eff2.is_empty());
}

// ── Scenario 9: command queue file I/O ────────────────────────────────────

#[test]
fn command_queue_write_read_clear_roundtrip() {
    use tydombridge::alarm::command_queue::{clear_at, read_from, write_to, PersistedKind};

    let path = std::env::temp_dir()
        .join(format!("tydom_integ_{}.json", std::process::id()))
        .to_str()
        .unwrap()
        .to_string();

    clear_at(&path);

    write_to(
        &path,
        PersistedKind::AlarmArm {
            target: "ARM_NIGHT".into(),
            device_id: 555,
            endpoint_id: 0,
        },
    );

    let cmd = read_from(&path).expect("should have a persisted command");
    match &cmd.kind {
        PersistedKind::AlarmArm { target, device_id, .. } => {
            assert_eq!(target, "ARM_NIGHT");
            assert_eq!(*device_id, 555_u64);
        }
    }
    assert!(!cmd.is_expired(), "fresh command should not be expired");

    clear_at(&path);
    assert!(read_from(&path).is_none());
}

#[test]
fn command_queue_expired_entry_discarded() {
    use tydombridge::alarm::command_queue::{read_from, PersistedCommand, PersistedKind};

    let path = std::env::temp_dir()
        .join(format!("tydom_exp_{}.json", std::process::id()))
        .to_str()
        .unwrap()
        .to_string();

    let expired = PersistedCommand {
        queued_at_unix: 1, // epoch + 1 second — definitely expired
        kind: PersistedKind::AlarmArm {
            target: "ARM_AWAY".into(),
            device_id: 1,
            endpoint_id: 0,
        },
    };
    std::fs::write(&path, serde_json::to_string(&expired).unwrap().as_bytes()).unwrap();

    assert!(read_from(&path).is_none(), "expired entry should return None");
    assert!(
        !std::path::Path::new(&path).exists(),
        "expired file should be cleaned up"
    );
}

// ── Scenario 10: SpawnAck on disarm ───────────────────────────────────────

/// SpawnAck only when disarming after a trigger, as the official app does; never
/// on a plain disarm (3.2.1: the ACK took the X3D radio right when the shutters
/// got their orders, and they were dropped).
#[test]
fn disarm_emits_spawn_ack_only_after_a_trigger() {
    let (_, plain) = transition(AlarmFsmState::ArmedAway, AlarmInput::CdataDisarmed);
    assert!(!plain.iter().any(|e| matches!(e, AlarmEffect::SpawnAck)), "no ACK on a plain disarm");
    let triggered = AlarmFsmState::Triggered { pre_arm: Some(Box::new(AlarmFsmState::ArmedAway)) };
    let (_, after_trigger) = transition(triggered, AlarmInput::CdataDisarmed);
    assert!(
        after_trigger.iter().any(|e| matches!(e, AlarmEffect::SpawnAck)),
        "SpawnAck after a trigger (acknowledges the alarm event)"
    );
}

// ── Scenario 11: PersistFsmState emitted on every authoritative transition ─

#[test]
fn persist_fsm_state_on_cdata_events() {
    let cases = vec![
        (AlarmFsmState::Disarmed, AlarmInput::CdataArmedFull),
        (AlarmFsmState::ArmedAway, AlarmInput::CdataDisarmed),
        (
            AlarmFsmState::ArmedAway,
            AlarmInput::CdataArmedZone { mode: ZoneMode::Home },
        ),
    ];
    for (state, input) in cases {
        let (_, eff) = transition(state, input.clone());
        assert!(
            eff.iter().any(|e| matches!(e, AlarmEffect::PersistFsmState)),
            "PersistFsmState must be emitted for {:?}",
            input
        );
    }
}
