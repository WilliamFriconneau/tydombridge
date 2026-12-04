//! Moving the panel from its current state to the one asked, step by step,
//! each step waiting for the gateway's answer.
//!
//! What the Tyxal+ does (tests of 2026-11-09 on the real panel, see
//! docs/wiki/Alarme-Protocole.md):
//! - every `alarmCmd` / `zoneCmd` / `ackEventCmd` / `authentCmd` is answered on
//!   `PUT /devices/cdata` with `result` ACK or DENIED within about 0.6 s, then an
//!   `eventAlarm` (`arret`, `marcheZone`, `marcheTotale`, `arretZone`,
//!   `refusMiseEnMarche`) about 1 s later;
//! - `zoneCmd ON` adds zones, `zoneCmd OFF` removes zones, from a partial arm
//!   AND from a full arm (`alarmMode=ON`): no transition needs a full disarm;
//! - a plain `ON` is DENIED only for zones holding a product with a defect
//!   (low battery…); `FORCED_ON` is accepted;
//! - a repeated order does nothing but beep.
//!
//! So a transition is: add the missing zones, then remove the extra ones (the
//! house is never less protected in between), or `alarmCmd` for full arm and
//! disarm. An arm order goes out plain (or `FORCED_ON` with `force_arm_always`);
//! if refused, once `FORCED_ON`; if still refused, the events are acknowledged
//! and `FORCED_ON` is sent one last time. An order from HA arms the panel.

use super::AlarmWorkarounds;
use crate::bridge::AlarmState;
use crate::mqtt::MqttPublisher;
use log::{info, warn};
use std::sync::Arc;
use std::time::Duration;

/// How long to wait for the gateway's answer to one command.
pub const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// One command of a transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// `alarmCmd OFF`.
    Disarm,
    /// `alarmCmd ON` (full arm).
    ArmAll,
    /// `zoneCmd ON` for these zones (1-based).
    AddZones(Vec<u32>),
    /// `zoneCmd OFF` for these zones.
    RemoveZones(Vec<u32>),
}

/// What the panel shows now.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PanelNow {
    /// `alarmMode`: OFF, ON, ZONE, PART, MAINTENANCE, TEST.
    pub mode: String,
    /// Zones whose `zoneNState` is ON.
    pub on: Vec<u32>,
    /// Zones whose `zoneNState` is not UNUSED.
    pub used: Vec<u32>,
}

/// What is asked: disarm, full arm, or exactly these zones.
#[derive(Debug, Clone, PartialEq)]
pub enum Target {
    Disarmed,
    Full,
    Zones(Vec<u32>),
}

/// The commands that lead from `now` to `target`. Empty = already there.
pub fn plan(now: &PanelNow, target: &Target) -> Vec<Step> {
    let mode = now.mode.as_str();
    let off = mode == "OFF" && now.on.is_empty();
    match target {
        Target::Disarmed => if off { vec![] } else { vec![Step::Disarm] },
        Target::Full => match mode {
            "ON" => vec![],
            "OFF" | "ZONE" | "PART" | "" => vec![Step::ArmAll],
            // Maintenance or test mode: leave it first.
            _ => vec![Step::Disarm, Step::ArmAll],
        },
        Target::Zones(t) => {
            // Maintenance or test mode: leave it first.
            if !matches!(mode, "OFF" | "ON" | "ZONE" | "PART" | "") {
                let mut steps = vec![Step::Disarm];
                steps.push(Step::AddZones(t.clone()));
                return steps;
            }
            let current: Vec<u32> = if mode == "ON" { now.used.clone() } else { now.on.clone() };
            let add: Vec<u32> = t.iter().copied().filter(|z| !current.contains(z)).collect();
            let remove: Vec<u32> = current.iter().copied().filter(|z| !t.contains(z)).collect();
            let mut steps = Vec::new();
            if !add.is_empty() {
                steps.push(Step::AddZones(add));
            }
            if !remove.is_empty() {
                steps.push(Step::RemoveZones(remove));
            }
            steps
        }
    }
}

/// Why a transition stopped.
#[derive(Debug)]
pub enum Outcome {
    /// The panel shows the target state.
    Done { forced: bool },
    /// A newer command took over.
    Superseded,
    /// The panel refused, or never got there.
    Failed(String),
    /// The order never reached the gateway (connection): worth a retry.
    NotSent(String),
}

/// Clears `arm_in_progress` on every exit path.
struct InProgress(Arc<std::sync::atomic::AtomicBool>);
impl Drop for InProgress {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::SeqCst);
    }
}

impl AlarmWorkarounds {
    /// Ask the gateway to push every state again (after an order).
    pub async fn refresh_after_order(&self) -> Result<(), String> {
        self.tydom.refresh_all().await.map_err(|e| e.to_string())
    }

    /// What the panel shows now, from the store.
    pub async fn panel_now(&self, device_id: u64, endpoint_id: u64) -> PanelNow {
        match self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await {
            Some(crate::mqtt::MqttDevice::Alarm(a)) => PanelNow {
                mode: a.alarm_mode.clone().unwrap_or_default(),
                on: (1..=8).filter(|z| a.zone_state(*z) == Some("ON")).collect(),
                used: (1..=8).filter(|z| matches!(a.zone_state(*z), Some(s) if s != "UNUSED")).collect(),
            },
            _ => PanelNow::default(),
        }
    }

    pub fn target_of(&self, state: AlarmState) -> Target {
        match state {
            AlarmState::Disarmed => Target::Disarmed,
            s => match self.get_zones_for_state(s) {
                Some(z) => Target::Zones(z),
                None => Target::Full,
            },
        }
    }

    /// Send one cdata command and wait for its answer. `Err` = not sent.
    pub(crate) async fn send_and_wait(
        &self,
        device_id: u64,
        endpoint_id: u64,
        cmd: &str,
        value: Option<&str>,
        zones: Option<Vec<u32>>,
        gen: u64,
    ) -> Result<Option<String>, String> {
        let mut answers = self.subscribe_cmd_results();
        let url = format!("/devices/{}/endpoints/{}/cdata?name={}", device_id, endpoint_id, cmd);
        let mut body = serde_json::Map::new();
        // Maintenance wants a higher code than arming (see AlarmConfig::maintenance_code).
        let pin = if value == Some("MAINTENANCE") && !self.config.maintenance_code.is_empty() {
            &self.config.maintenance_code
        } else {
            &self.config.pin
        };
        body.insert("pwd".into(), serde_json::json!(pin));
        if let Some(v) = value {
            body.insert("value".into(), serde_json::json!(v));
        }
        if let Some(z) = &zones {
            body.insert("zones".into(), serde_json::json!(z));
        }
        self.mark_radio_busy();
        info!("Alarm[{}]: {} {} {}", device_id, cmd, value.unwrap_or(""),
              zones.as_ref().map(|z| format!("{:?}", z)).unwrap_or_default());
        self.bridge.record_tydom_outgoing();
        self.tydom.put(&url, serde_json::Value::Object(body)).await.map_err(|e| e.to_string())?;
        let deadline = tokio::time::Instant::now() + ANSWER_WAIT;
        loop {
            match tokio::time::timeout_at(deadline, answers.recv()).await {
                Ok(Ok(r)) => {
                    self.mark_radio_busy();
                    info!("Alarm[{}]: {} answered {}", device_id, cmd, r);
                    return Ok(if self.current_cmd_gen() == gen { Some(r) } else { None });
                }
                Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
                _ => {
                    warn!("Alarm[{}]: {} — no answer in {:?}", device_id, cmd, ANSWER_WAIT);
                    self.bridge.alarm_audit.append("bridge", "no_answer",
                        &format!("{} sans réponse de la centrale en {:?}", cmd, ANSWER_WAIT),
                        serde_json::json!({ "device_id": device_id, "cmd": cmd }));
                    return Ok(None);
                }
            }
        }
    }

    /// One arm command (`alarmCmd` or `zoneCmd`), obeyed: plain (or forced
    /// straight away), then FORCED_ON, then ACK + FORCED_ON. Returns whether
    /// FORCED_ON was used, or why it failed.
    async fn arm_obeyed(
        &self,
        device_id: u64,
        endpoint_id: u64,
        zones: Option<Vec<u32>>,
        gen: u64,
    ) -> Result<bool, Outcome> {
        let cmd = if zones.is_some() { "zoneCmd" } else { "alarmCmd" };
        let first = if self.force_arm_always() { "FORCED_ON" } else { "ON" };
        let ans = self.send_and_wait(device_id, endpoint_id, cmd, Some(first), zones.clone(), gen).await
            .map_err(Outcome::NotSent)?;
        if self.current_cmd_gen() != gen { return Err(Outcome::Superseded); }
        match ans.as_deref() {
            Some("ACK") => return Ok(first == "FORCED_ON"),
            Some("DENIED") | None => {}
            Some(other) => return Err(Outcome::Failed(format!("{} refusé ({})", cmd, other))),
        }
        if ans.is_none() {
            // No answer: the order may have been taken. Never force a panel that moved.
            if self.panel_left_disarmed() { return Ok(first == "FORCED_ON"); }
        }
        if !self.force_arm_enabled() {
            return Err(Outcome::Failed("la centrale refuse et l'armement forcé est désactivé".into()));
        }
        if first != "FORCED_ON" {
            let ans = self.send_and_wait(device_id, endpoint_id, cmd, Some("FORCED_ON"), zones.clone(), gen).await
                .map_err(Outcome::NotSent)?;
            if self.current_cmd_gen() != gen { return Err(Outcome::Superseded); }
            if ans.as_deref() == Some("ACK") { return Ok(true); }
        }
        // Still refused: acknowledge the panel's events, then force one last time.
        warn!("Alarm[{}]: FORCED_ON refused — acknowledging events, then FORCED_ON again", device_id);
        self.bridge.alarm_audit.append("bridge", "forced_on_refused",
            &format!("{} FORCED_ON refusé : acquittement des événements puis nouvel essai", cmd),
            serde_json::json!({ "device_id": device_id, "cmd": cmd }));
        let _ = self.send_and_wait(device_id, endpoint_id, "ackEventCmd", None, None, gen).await;
        let ans = self.send_and_wait(device_id, endpoint_id, cmd, Some("FORCED_ON"), zones, gen).await
            .map_err(Outcome::NotSent)?;
        if self.current_cmd_gen() != gen { return Err(Outcome::Superseded); }
        match ans.as_deref() {
            Some("ACK") | None => Ok(true),
            Some(other) => Err(Outcome::Failed(format!("{} FORCED_ON refusé ({})", cmd, other))),
        }
    }

    /// Run the whole transition to `target_state`. Never sends more than the
    /// plan's commands plus at most three per arm step.
    pub async fn run_transition(
        &self,
        device_id: u64,
        endpoint_id: u64,
        target_state: AlarmState,
        gen: u64,
        publisher: Option<&Arc<MqttPublisher>>,
    ) -> Outcome {
        self.arm_in_progress.store(true, std::sync::atomic::Ordering::SeqCst);
        let _guard = InProgress(self.arm_in_progress.clone());
        // Hide the panel's transient "disarmed" from HA while arming (see MqttPublisher).
        let arming = target_state.is_armed();
        if arming {
            self.bridge.alarm_arming.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let _arming_guard = InProgress(if arming { self.bridge.alarm_arming.clone() } else { Arc::new(std::sync::atomic::AtomicBool::new(false)) });
        let now = self.panel_now(device_id, endpoint_id).await;
        let target = self.target_of(target_state);
        let steps = plan(&now, &target);
        info!("Alarm[{}]: {:?} from mode={} zones={:?} → {:?}", device_id, target_state, now.mode, now.on, steps);

        // After a trigger, the panel wants its events acknowledged before arming.
        let unacked = matches!(self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await,
            Some(crate::mqtt::MqttDevice::Alarm(ref a)) if a.unacked_event == Some(true) || a.ha_state() == "triggered");
        if target_state.is_armed() && unacked && self.config.auto_acknowledge {
            let _ = self.send_and_wait(device_id, endpoint_id, "ackEventCmd", None, None, gen).await;
        }

        let mut forced = false;
        for step in steps {
            if self.current_cmd_gen() != gen { return Outcome::Superseded; }
            let res = match step {
                Step::Disarm => {
                    match self.send_and_wait(device_id, endpoint_id, "alarmCmd", Some("OFF"), None, gen).await {
                        Err(e) => Err(Outcome::NotSent(e)),
                        Ok(Some(r)) if r != "ACK" => Err(Outcome::Failed(format!("désarmement refusé ({})", r))),
                        Ok(_) => Ok(false),
                    }
                }
                Step::RemoveZones(z) => {
                    match self.send_and_wait(device_id, endpoint_id, "zoneCmd", Some("OFF"), Some(z), gen).await {
                        Err(e) => Err(Outcome::NotSent(e)),
                        Ok(Some(r)) if r != "ACK" => Err(Outcome::Failed(format!("retrait de zone refusé ({})", r))),
                        Ok(_) => Ok(false),
                    }
                }
                Step::ArmAll => self.arm_obeyed(device_id, endpoint_id, None, gen).await,
                Step::AddZones(z) => self.arm_obeyed(device_id, endpoint_id, Some(z), gen).await,
            };
            match res {
                Ok(f) => forced |= f,
                Err(o) => return o,
            }
        }

        let target_ha = match target_state {
            AlarmState::ArmedAway => "armed_away",
            AlarmState::ArmedHome => "armed_home",
            AlarmState::ArmedNight => "armed_night",
            _ => "disarmed",
        };
        if !self.wait_for_ha_state(device_id, endpoint_id, target_ha, gen).await {
            if self.current_cmd_gen() != gen { return Outcome::Superseded; }
            return Outcome::Failed(format!("la centrale n'est pas passée en {}", target_ha));
        }
        if let (true, Some(publisher)) = (forced, publisher) {
            // Say what was armed over, if anything (open issue, defect).
            self.refresh_defect_message(device_id, endpoint_id, publisher).await;
            let defect = match self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await {
                Some(crate::mqtt::MqttDevice::Alarm(a)) => Self::defect_message(&a).is_some(),
                _ => false,
            };
            if defect {
                self.set_degraded(device_id, endpoint_id, true, publisher).await;
            }
        }
        Outcome::Done { forced }
    }

    /// Wait for the panel's HA state. The answer, the event and the state pushes
    /// arrive within about a second: the store is read every 500 ms for 6 s, with
    /// no radio traffic. Only if the state is still not there, one `refresh/all`,
    /// then 3 s more. (`refresh/all` polls every product over the radio: sent
    /// right after an alarm order, it made the gateway drop shutter orders.)
    pub async fn wait_for_ha_state(&self, device_id: u64, endpoint_id: u64, target_ha: &str, gen: u64) -> bool {
        for i in 0..18 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            if self.current_cmd_gen() != gen {
                return false;
            }
            // The Tyxal+ shows a transient "disarmed" for about a second after
            // arming: wait at least 2 s before trusting a match on "disarmed".
            let reached = matches!(self.bridge.mqtt_store.get_by_tydom_ids(device_id, endpoint_id).await,
                Some(crate::mqtt::MqttDevice::Alarm(ref a)) if self.alarm_view(a).ha_state == target_ha);
            if (target_ha != "disarmed" || i >= 3) && reached {
                return true;
            }
            if i == 11 {
                let _ = self.tydom.refresh_all().await;
            }
        }
        false
    }

    /// Mark the radio busy for a while after an alarm exchange (see `wait_radio_quiet`).
    fn mark_radio_busy(&self) {
        *self.radio_busy_until.lock().unwrap_or_else(|e| e.into_inner()) =
            std::time::Instant::now() + RADIO_SETTLE;
    }

    /// Sleep until the radio has settled after the last alarm exchange (3 s at
    /// most). Called before a shutter order.
    pub async fn wait_radio_quiet(&self) {
        let until = *self.radio_busy_until.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        if until > now {
            let d = until - now;
            info!("radio busy with the alarm — shutter order held {:?}", d);
            tokio::time::sleep(d).await;
        }
    }
}

/// How long the X3D radio is considered busy after an alarm exchange.
pub const RADIO_SETTLE: Duration = Duration::from_secs(3);

#[cfg(test)]
mod tests {
    use super::*;

    fn now(mode: &str, on: &[u32]) -> PanelNow {
        PanelNow { mode: mode.into(), on: on.to_vec(), used: vec![1, 2, 3] }
    }

    #[test]
    fn from_disarmed() {
        assert_eq!(plan(&now("OFF", &[]), &Target::Zones(vec![1])), vec![Step::AddZones(vec![1])]);
        assert_eq!(plan(&now("OFF", &[]), &Target::Zones(vec![1, 2])), vec![Step::AddZones(vec![1, 2])]);
        assert_eq!(plan(&now("OFF", &[]), &Target::Full), vec![Step::ArmAll]);
        assert_eq!(plan(&now("OFF", &[]), &Target::Disarmed), vec![]);
    }

    #[test]
    fn between_partial_modes_without_disarming() {
        // home (zone 1) → night (zones 1, 2): add zone 2 only.
        assert_eq!(plan(&now("ZONE", &[1]), &Target::Zones(vec![1, 2])), vec![Step::AddZones(vec![2])]);
        // night → home: remove zone 2 only (tested 2026-11-09: arretZone, ACK).
        assert_eq!(plan(&now("ZONE", &[1, 2]), &Target::Zones(vec![1])), vec![Step::RemoveZones(vec![2])]);
        // already there.
        assert_eq!(plan(&now("ZONE", &[1, 2]), &Target::Zones(vec![1, 2])), vec![]);
        // zone 3 → zone 1: add first, then remove (never less protected in between).
        assert_eq!(plan(&now("ZONE", &[3]), &Target::Zones(vec![1])),
                   vec![Step::AddZones(vec![1]), Step::RemoveZones(vec![3])]);
    }

    #[test]
    fn from_full_arm_zones_are_removed() {
        // away (alarmMode=ON) → home: zoneCmd OFF [2, 3] (tested 2026-11-09).
        assert_eq!(plan(&now("ON", &[1, 2, 3]), &Target::Zones(vec![1])), vec![Step::RemoveZones(vec![2, 3])]);
        assert_eq!(plan(&now("ON", &[1, 2, 3]), &Target::Zones(vec![1, 2])), vec![Step::RemoveZones(vec![3])]);
        assert_eq!(plan(&now("ON", &[1, 2, 3]), &Target::Full), vec![]);
        assert_eq!(plan(&now("ON", &[1, 2, 3]), &Target::Disarmed), vec![Step::Disarm]);
    }

    #[test]
    fn partial_to_full_and_off() {
        assert_eq!(plan(&now("ZONE", &[1]), &Target::Full), vec![Step::ArmAll]);
        assert_eq!(plan(&now("ZONE", &[1]), &Target::Disarmed), vec![Step::Disarm]);
    }

    #[test]
    fn maintenance_is_left_first() {
        assert_eq!(plan(&now("MAINTENANCE", &[]), &Target::Zones(vec![1])),
                   vec![Step::Disarm, Step::AddZones(vec![1])]);
        assert_eq!(plan(&now("MAINTENANCE", &[]), &Target::Full), vec![Step::Disarm, Step::ArmAll]);
        assert_eq!(plan(&now("MAINTENANCE", &[]), &Target::Disarmed), vec![Step::Disarm]);
    }
}
