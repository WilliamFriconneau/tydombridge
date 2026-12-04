//! Watchdog tasks: connection health + E2E pipeline probe.
//!
//! Spawned once at startup from `TydomClient::run()`.
//! Two independent tokio tasks:
//!   1. Main watchdog (10s tick): Tydom silence, MQTT silence, alarm auto-recovery, pending retry.
//!   2. E2E probe (configurable interval): ping Tydom → restart on repeated failure.

use crate::alarm::AlarmWorkarounds;
use crate::bridge::{AlarmState, Bridge};
use crate::mqtt::MqttPublisher;
use log::{debug, info, warn};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::Mutex;

use super::client::TydomApi;
use super::command_router::{PendingCommand, PendingCommandKind};

// /tmp is tmpfs — cleared on every boot, so the failure counter resets naturally.
const E2E_STATE_PATH: &str = "/tmp/watchdog_e2e.json";

/// Reset failure counter when the most recent failure is older than this window.
/// Prevents stale persistent state (e.g. failure from yesterday) from combining
/// with an isolated transient failure today and triggering an unwanted restart.
/// Must be > `e2e_interval_secs * 4` so successive E2E failures within a real
/// outage stay within the window (interval default 60s → 4×60s=240s < 10 min).
const E2E_FAILURE_WINDOW_SECS: u64 = 10 * 60;

/// Survives process restarts (written to disk) so the watchdog can detect
/// repeated failures and trigger an app restart via the add-on's run.sh loop.
#[derive(serde::Serialize, serde::Deserialize, Default, Clone)]
pub(super) struct WatchdogE2EState {
    /// Number of consecutive E2E test failures without an intervening success.
    consecutive_failures: u32,
    /// Unix timestamp of the last E2E test failure.
    last_failure_ts: u64,
}

pub(super) fn read_e2e_state() -> WatchdogE2EState {
    match std::fs::read_to_string(E2E_STATE_PATH) {
        Err(_) => WatchdogE2EState::default(),
        Ok(s) => match serde_json::from_str(&s) {
            Ok(state) => state,
            Err(e) => {
                log::error!("WATCHDOG E2E: corrupted state file {} ({}) — treating as fresh", E2E_STATE_PATH, e);
                WatchdogE2EState::default()
            }
        }
    }
}

/// Write E2E state to disk with explicit fsync so the data survives an
/// imminent reboot (overlay FS on OpenWrt may not flush otherwise).
pub(super) fn write_e2e_state(state: &WatchdogE2EState) {
    use std::io::Write;
    if let Some(parent) = std::path::Path::new(E2E_STATE_PATH).parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = match serde_json::to_string(state) {
        Ok(j) => j,
        Err(e) => {
            log::error!("WATCHDOG E2E: failed to serialize state: {}", e);
            return;
        }
    };
    match std::fs::OpenOptions::new()
        .create(true).write(true).truncate(true)
        .open(E2E_STATE_PATH)
    {
        Ok(mut f) => {
            if let Err(e) = f.write_all(json.as_bytes()) {
                warn!("WATCHDOG E2E: write_all failed for {}: {}", E2E_STATE_PATH, e);
                return;
            }
            // Critical: sync_all ensures the data is on disk before any subsequent
            // reboot attempt. Without this, an immediate `reboot` may lose the write.
            if let Err(e) = f.sync_all() {
                warn!("WATCHDOG E2E: sync_all failed for {}: {}", E2E_STATE_PATH, e);
            }
        }
        Err(e) => {
            warn!("WATCHDOG E2E: open failed for {}: {}", E2E_STATE_PATH, e);
        }
    }
}

/// Spawn the two background watchdog tasks.
///
/// Must be called exactly once, from `TydomClient::run()`, after MQTT and command
/// handler tasks are already spawned but before the reconnect loop begins.
pub(super) fn spawn_watchdog_tasks(
    bridge: Arc<Bridge>,
    alarm: Arc<AlarmWorkarounds>,
    pending_command: Arc<Mutex<Option<PendingCommand>>>,
    publisher: Arc<MqttPublisher>,
    tydom: Arc<TydomApi>,
) {
    // ── Watchdog task: connection & alarm health (every 10s) ───────────────
    // Detects and recovers from stuck states without manual intervention.
    // Critical for safety use cases (alarm + cover state must stay accurate).
    //
    // All thresholds are read from bridge.watchdog_config (env-configurable).
    // Set any threshold to 0 to disable that specific check.
    //
    // The E2E probe runs in a SEPARATE task so its 10s probe-sleep never
    // blocks these checks (alarm recovery must not be delayed by E2E).
    {
        let wd_bridge = bridge.clone();
        let wd_alarm = alarm.clone();
        let wd_pending = pending_command.clone();
        let wd_publisher = publisher.clone();
        tokio::spawn(async move {
            // Grace period: let the system fully connect before checking anything.
            // Cold boots on OpenWrt + Tydom box still booting can take time.
            tokio::time::sleep(Duration::from_secs(90)).await;

            let cfg = wd_bridge.watchdog_config.clone();

            /// Once a service has connected at least once, threshold = configured value.
            /// On first boot (never connected), threshold is extended so cold boots
            /// with slow mDNS / Tydom-box-still-booting don't trigger restart loops.
            const FIRST_BOOT_GRACE_SECS: u64 = 300;

            loop {
                tokio::time::sleep(Duration::from_secs(10)).await;

                // Deadman-switch heartbeat: plain atomic store, no lock involved.
                // Proves this loop reached a fresh iteration (i.e. the PREVIOUS
                // iteration's checks — including any lock acquisitions — completed).
                wd_bridge.watchdog_heartbeat.store(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0),
                    Ordering::Relaxed,
                );

                // ── 1. Tydom disconnected > threshold → restart ─────────────
                if cfg.tydom_restart_secs > 0 {
                    let tydom_off = wd_bridge.tydom_disconnected_secs();
                    let ever_connected = wd_bridge.tydom_last_seen.load(Ordering::Relaxed) > 0;
                    let threshold = if ever_connected {
                        cfg.tydom_restart_secs
                    } else {
                        FIRST_BOOT_GRACE_SECS.max(cfg.tydom_restart_secs)
                    };
                    // Phase 7: try an in-process forced reconnect before a full process
                    // restart. Guarded by tydom_forced_reconnect_fallback_pending so
                    // repeated ticks while still disconnected don't spawn overlapping
                    // fallback checks — only the FIRST tick to cross the threshold logs
                    // and spawns; the flag is cleared when that task ends (recovered) or
                    // never matters again (exited). The 30s-later hard exit is the
                    // guaranteed-effective backstop for the one case the soft path can't
                    // cover: the main reconnect loop task itself wedged (not just Tydom
                    // being unreachable) — a notify to a stuck task is a silent no-op, so
                    // this still eventually restarts exactly like before Phase 7.
                    if tydom_off >= threshold
                        && !wd_bridge.tydom_forced_reconnect_fallback_pending.swap(true, Ordering::AcqRel)
                    {
                        warn!("WATCHDOG: Tydom disconnected for {}s (threshold={}s, ever_connected={}) — \
                               forcing reconnect (full restart in 30s if that doesn't recover it)",
                              tydom_off, threshold, ever_connected);
                        wd_bridge.log_activity(
                            "error", "watchdog",
                            &format!("Tydom hors ligne {}s → reconnexion forcée (redémarrage en secours si échec)", tydom_off),
                        ).await;
                        wd_bridge.tydom_reconnect_tx.notify_one();
                        let fallback_bridge = wd_bridge.clone();
                        let fallback_threshold = threshold;
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(30)).await;
                            if fallback_bridge.tydom_disconnected_secs() >= fallback_threshold {
                                warn!("WATCHDOG: forced reconnect did not recover Tydom within 30s — \
                                       falling back to full restart (run.sh will recover)");
                                std::process::exit(0);
                            }
                            info!("WATCHDOG: forced reconnect recovered Tydom — no restart needed");
                            fallback_bridge.tydom_forced_reconnect_fallback_pending.store(false, Ordering::Release);
                        });
                    }
                }

                // ── 2. MQTT disconnected > threshold → restart ──────────────
                if cfg.mqtt_restart_secs > 0 {
                    let mqtt_off = wd_bridge.mqtt_disconnected_secs();
                    let ever_connected = wd_bridge.mqtt_connected.load(Ordering::Relaxed)
                        || wd_bridge.mqtt_last_publish.load(Ordering::Relaxed) > 0;
                    let threshold = if ever_connected {
                        cfg.mqtt_restart_secs
                    } else {
                        FIRST_BOOT_GRACE_SECS.max(cfg.mqtt_restart_secs)
                    };
                    if mqtt_off >= threshold {
                        warn!("WATCHDOG: MQTT disconnected for {}s (threshold={}s, ever_connected={}) — restarting",
                              mqtt_off, threshold, ever_connected);
                        wd_bridge.log_activity(
                            "error", "watchdog",
                            &format!("MQTT hors ligne {}s → redémarrage automatique", mqtt_off),
                        ).await;
                        std::process::exit(0);
                    }
                }

                // ── 4. Alarm triggered > threshold → disarm → ACK → re-arm ──
                // After N min without human response, auto-recover.
                // Sequence runs in tokio::spawn so the 6s+ sleep does not block
                // Tydom/MQTT/RAM checks (checks 5-6 below run on every tick regardless).
                if cfg.alarm_recovery_mins > 0 {
                    if let Some((triggered_at, pre_mode)) = wd_alarm.get_triggered_info().await {
                        let triggered_secs = {
                            let now = std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            now.saturating_sub(triggered_at)
                        };
                        let threshold_secs = cfg.alarm_recovery_mins * 60;

                        if triggered_secs >= threshold_secs {
                            // In-flight guard: a recovery sequence takes ~6-9s of sleeps plus Tydom
                            // round-trips, which can exceed the 10s tick. Without this, a slow Tydom
                            // causes overlapping disarm/ACK/re-arm sequences and mis-counts the sanity
                            // attempts (once per tick instead of once per completed attempt).
                            if wd_alarm.recovery_in_progress
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_err()
                            {
                                debug!("WATCHDOG: auto-recovery already in progress — skipping tick");
                            } else {
                                let alarms = wd_bridge.get_alarms().await;
                                if let Some(alarm_dev) = alarms.first() {
                                    let dev_id = alarm_dev.device_id();
                                    let ep_id = alarm_dev.endpoint_id();

                                    warn!("WATCHDOG: Alarm triggered for {}s (threshold={}s) — auto-recovery: disarm → ACK → re-arm",
                                          triggered_secs, threshold_secs);
                                    wd_bridge.log_activity(
                                        "warn", "watchdog",
                                        &format!("Alarme déclenchée {}min → désarmement + réarmement auto",
                                                 triggered_secs / 60),
                                    ).await;

                                    let rec_alarm = wd_alarm.clone();
                                    let cfg_rearm = cfg.alarm_rearm;
                                    tokio::spawn(async move {
                                        // Drop-guard: always release recovery_in_progress on any exit path.
                                        struct RecoveryGuard(Arc<std::sync::atomic::AtomicBool>);
                                        impl Drop for RecoveryGuard {
                                            fn drop(&mut self) {
                                                self.0.store(false, Ordering::Release);
                                            }
                                        }
                                        let _guard = RecoveryGuard(rec_alarm.recovery_in_progress.clone());

                                        // Snapshot the command generation. cmd_gen is bumped only by
                                        // user/MQTT commands, so a change means the user acted during our
                                        // sleeps — we must not re-arm over an explicit disarm.
                                        let gen = rec_alarm.current_cmd_gen();

                                        // Step 1: Disarm, then WAIT for real Tydom confirmation
                                        // (cdata:arret / alarmMode=OFF) — HTTP-accept alone is not proof
                                        // the panel actually disarmed. Register the notify BEFORE sending.
                                        let disarm_notify = rec_alarm.disarm_confirmed.notified();
                                        let disarm_ok = rec_alarm.execute_alarm_command(
                                            dev_id, ep_id, AlarmState::Disarmed,
                                        ).await.is_ok();
                                        if !disarm_ok {
                                            let n = rec_alarm.increment_recovery_attempts();
                                            warn!("WATCHDOG: Auto-recovery disarm command failed (attempt {}) — will retry on next tick", n);
                                            if n > 3 {
                                                warn!("SANITY WATCHDOG: auto-recovery failed {} times (Tydom not accepting disarm) — restarting bridge (run.sh recovers)", n);
                                                std::process::exit(0);
                                            }
                                            return;
                                        }
                                        let confirmed = tokio::select! {
                                            _ = disarm_notify => true,
                                            _ = tokio::time::sleep(Duration::from_secs(10)) => false,
                                        };
                                        if !confirmed {
                                            // Tydom accepted the request but never confirmed the disarm.
                                            // Do NOT clear_triggered — keep retrying (and let the sanity
                                            // counter eventually restart the bridge if it never confirms).
                                            let n = rec_alarm.increment_recovery_attempts();
                                            warn!("WATCHDOG: Auto-recovery disarm not confirmed within 10s (attempt {}) — will retry on next tick", n);
                                            if n > 3 {
                                                warn!("SANITY WATCHDOG: auto-recovery disarm unconfirmed {} times — restarting bridge (run.sh recovers)", n);
                                                std::process::exit(0);
                                            }
                                            return;
                                        }

                                        // Confirmed disarm: clear triggered state and reset attempts.
                                        rec_alarm.clear_triggered().await;

                                        // If a user command landed during the disarm wait, stop here —
                                        // the user now owns the alarm state.
                                        if rec_alarm.current_cmd_gen() != gen {
                                            info!("WATCHDOG: auto-recovery superseded by user command — skipping ACK/re-arm");
                                            return;
                                        }

                                        // Step 2: ACK any defects via the debounced/storm-guarded path.
                                        tokio::time::sleep(Duration::from_secs(3)).await;
                                        rec_alarm.spawn_auto_acknowledge_defects(dev_id, ep_id);

                                        // Step 3: Re-arm to pre-trigger mode (opt-out via ALARM_RECOVERY_REARM=false)
                                        tokio::time::sleep(Duration::from_secs(3)).await;
                                        if cfg_rearm {
                                            if rec_alarm.current_cmd_gen() != gen {
                                                info!("WATCHDOG: auto-recovery superseded before re-arm — not re-arming");
                                                return;
                                            }
                                            if let Some(mode) = pre_mode {
                                                // pre_mode stored by execute_push_effects RecordTriggered:
                                                // armed_away→"ON", armed_home→"HOME_ARM", armed_night→"NIGHT_ARM"
                                                let rearm = match mode.as_str() {
                                                    "ON"        => Some(AlarmState::ArmedAway),
                                                    "HOME_ARM"  => Some(AlarmState::ArmedHome),
                                                    "NIGHT_ARM" => Some(AlarmState::ArmedNight),
                                                    _ => None,
                                                };
                                                if let Some(state) = rearm {
                                                    warn!("WATCHDOG: Re-arming alarm to {:?} (pre-trigger mode was '{}')", state, mode);
                                                    let _ = rec_alarm.execute_alarm_command(dev_id, ep_id, state).await;
                                                }
                                            }
                                        }
                                    });
                                } else {
                                    // No alarm device — release the guard we just took.
                                    wd_alarm.recovery_in_progress.store(false, Ordering::Release);
                                }
                            }
                        }
                    }
                }

                // ── 5. Pending arm command > threshold → retry with all workarounds ─
                // If the arm command failed (Tydom returned error) and the state stays
                // pending, retry using the full workaround sequence: ACK defects → wait → arm.
                // This handles Tydom-level rejections (open defects, transient errors).
                if cfg.alarm_pending_retry_secs > 0 {
                    let maybe_retry = {
                        let locked = wd_pending.lock().await;
                        match locked.as_ref() {
                            Some(cmd) if cmd.queued_at.elapsed() >= Duration::from_secs(cfg.alarm_pending_retry_secs) => {
                                match &cmd.kind {
                                    PendingCommandKind::Alarm { device_id, endpoint_id, target_state, gen } => {
                                        Some((*device_id, *endpoint_id, *target_state, *gen))
                                    }
                                    _ => None,
                                }
                            }
                            _ => None,
                        }
                        // MutexGuard dropped here
                    };
                    if let Some((dev_id, ep_id, target, pending_gen)) = maybe_retry {
                        // Clear the pending command — we're handling it now.
                        *wd_pending.lock().await = None;

                        // Discard if a newer alarm command has been issued since this
                        // command was stored (e.g. user sent DISARM while we were offline).
                        let current_gen = wd_alarm.current_cmd_gen();
                        if current_gen != pending_gen {
                            info!("WATCHDOG: Pending alarm command (gen={}) superseded by \
                                   newer command (gen={}) — discarding", pending_gen, current_gen);
                            // Publish real state to clear any MQTT limbo.
                            let alarms = wd_bridge.get_alarms().await;
                            if let Some(alarm_dev) = alarms.iter().find(|d| {
                                d.device_id() == dev_id && d.endpoint_id() == ep_id
                            }) {
                                let real = if let crate::mqtt::MqttDevice::Alarm(a) = alarm_dev {
                                    wd_alarm.alarm_view(a).ha_state
                                } else {
                                    "disarmed"
                                };
                                let topic = format!("{}/alarm_control_panel/{}/state",
                                    wd_publisher.topic_prefix(), alarm_dev.mqtt_id());
                                let _ = wd_publisher.publish_raw(&topic, real).await;
                            }
                        } else {
                        // Box-authoritative (same guard as the in-memory and file-queue
                        // reconnect-retry paths in tydom/mod.rs — this pending-command
                        // retry path was missing it, found by code review 2026-07-11): if
                        // Tydom now reports disarmed, a physical/keypad disarm during the
                        // wait is the truth and must win over a stale queued ARM.
                        let alarms = wd_bridge.get_alarms().await;
                        let current_ha = alarms.iter()
                            .find(|d| d.device_id() == dev_id && d.endpoint_id() == ep_id)
                            .and_then(|d| if let crate::mqtt::MqttDevice::Alarm(a) = d {
                                Some(wd_alarm.alarm_view(a).ha_state)
                            } else { None })
                            .unwrap_or("disarmed");
                        if current_ha == "disarmed" && !matches!(target, AlarmState::Disarmed) {
                            info!("WATCHDOG: pending ARM (target={:?}) not re-applied — box reports disarmed (box-authoritative)", target);
                            wd_bridge.log_activity("info", "watchdog",
                                "Retry ARM (watchdog) ignoré — box désarmée (désarmement physique prioritaire)").await;
                        } else {
                        warn!("WATCHDOG: Pending {:?} arm command >{}s old — retry with ACK workaround",
                              target, cfg.alarm_pending_retry_secs);
                        wd_bridge.log_activity(
                            "warn", "watchdog",
                            &format!("Commande alarme en attente → retry ACK+arm ({:?})", target),
                        ).await;

                        // No optimistic publish: MQTT stays at last real state until push confirms.
                        // Same planned transition as an order from HA (forcing included).
                        let _ = wd_alarm.next_cmd_gen();
                        let retry = wd_alarm.retry_arm_after_reconnect(dev_id, ep_id, target).await;
                        match retry.map_err(|e| e.to_string())
                        {
                            Ok(_) => {
                                info!("WATCHDOG: Pending alarm retry accepted — \
                                       Tydom push will update MQTT state");
                            }
                            Err(e_str) => {
                                warn!("WATCHDOG: Pending alarm retry FAILED: {} \
                                       — publishing real state", e_str);
                                wd_bridge.log_activity("error", "watchdog",
                                    &format!("Retry alarme (watchdog) échoué: {}", e_str)).await;
                                // Re-publish real state as safety net (MqttStore already correct).
                                if let Some(alarm_dev) = alarms.iter().find(|d| {
                                    d.device_id() == dev_id && d.endpoint_id() == ep_id
                                }) {
                                    let real = if let crate::mqtt::MqttDevice::Alarm(a) = alarm_dev {
                                        wd_alarm.alarm_view(a).ha_state
                                    } else {
                                        "disarmed"
                                    };
                                    let topic = format!("{}/alarm_control_panel/{}/state",
                                        wd_publisher.topic_prefix(), alarm_dev.mqtt_id());
                                    let _ = wd_publisher.publish_raw(&topic, real).await;
                                }
                            }
                        }
                        } // end else (box-authoritative)
                        } // end else (gen matched)
                    }
                }

                // ── 6. Memory pressure → clean exit ────────────────────────
                // Prevents OOM cascade (kernel slab accumulation seen in v1.0.100).
                // The supervisor (the add-on's run.sh loop) restarts the bridge with
                // a fresh heap.
                let mem_kb = read_mem_available_kb();
                if mem_kb > 0 && mem_kb < 80_000 {
                    warn!("WATCHDOG: MemAvailable={}MB < 80MB — clean exit to prevent OOM (run.sh will recover)",
                          mem_kb / 1024);
                    wd_bridge.log_activity(
                        "error", "watchdog",
                        &format!("RAM critique {}MB < 80MB → redémarrage préventif", mem_kb / 1024),
                    ).await;
                    std::process::exit(0);
                }

            }
        });
    }

    // ── E2E probe task: independent timing, never blocks connection watchdog ───
    // Periodically probes the full Tydom→pump→push pipeline:
    //   1. Snapshot incoming counter
    //   2. POST /refresh/all (Tydom should push every device's state)
    //   3. Wait 10s
    //   4. Snapshot again — if it advanced, pipeline is alive
    //
    // Failure handling: every failure → app restart (the add-on's run.sh loop
    // respawns it in seconds).
    // Counter persisted across restarts to detect repeated failures (logging only).
    // Stale-state protection: counter resets if last failure is older than E2E_FAILURE_WINDOW_SECS.
    if bridge.watchdog_config.e2e_interval_secs > 0 {
        let wd_bridge = bridge.clone();
        let wd_publisher = publisher.clone();
        let wd_tydom = tydom.clone();
        tokio::spawn(async move {
            // Longer initial grace than the connection watchdog (90s) so the
            // very first refresh_devices() has time to settle before we probe.
            tokio::time::sleep(Duration::from_secs(150)).await;

            let cfg = wd_bridge.watchdog_config.clone();

            loop {
                tokio::time::sleep(Duration::from_secs(cfg.e2e_interval_secs)).await;

                // Skip probing if either connection is not currently up — the
                // dedicated watchdogs (#1/#2) handle connection failures.
                if !wd_bridge.is_tydom_connected() || !wd_publisher.is_connected().await {
                    debug!("WATCHDOG E2E: skipping probe (Tydom or MQTT not connected)");
                    continue;
                }

                // If Tydom has pushed data recently, the physical connection is
                // demonstrably alive — no ping needed. Skipping avoids false
                // positives where the ping WebSocket request competes with a burst
                // of incoming Tydom frames (e.g. after alarm trigger) and times out
                // even though the network is perfectly healthy.
                let silence_secs = wd_bridge.tydom_meaningful_silence_secs();
                if silence_secs > 0 && silence_secs < cfg.e2e_interval_secs {
                    debug!("WATCHDOG E2E: skipping ping — Tydom active {}s ago (< {}s interval)",
                           silence_secs, cfg.e2e_interval_secs);
                    // Reset any stale failure counter: connection just proved alive.
                    let mut state = read_e2e_state();
                    if state.consecutive_failures > 0 {
                        info!("WATCHDOG E2E: Tydom active {}s ago — resetting stale failure counter (was {})",
                              silence_secs, state.consecutive_failures);
                        state.consecutive_failures = 0;
                        write_e2e_state(&state);
                    }
                    continue;
                }

                // GET /ping — Tydom responds directly without requiring a device
                // state push. This is reliable even when nothing changed on the
                // Tydom side (unlike refresh_all which only pushes on state change).
                let probe_ok = match tokio::time::timeout(
                    Duration::from_secs(10),
                    wd_tydom.ping(),
                ).await {
                    Ok(Ok(())) => true,
                    Ok(Err(e)) => {
                        warn!("WATCHDOG E2E: ping failed: {}", e);
                        false
                    }
                    Err(_) => {
                        warn!("WATCHDOG E2E: ping timed out (10s)");
                        false
                    }
                };

                if probe_ok {
                    let mut state = read_e2e_state();
                    if state.consecutive_failures > 0 {
                        info!("WATCHDOG E2E: pipeline healthy — resetting failure counter (was {})",
                              state.consecutive_failures);
                        state.consecutive_failures = 0;
                        write_e2e_state(&state);
                    } else {
                        debug!("WATCHDOG E2E: pipeline healthy");
                    }
                    continue;
                }

                // ── Failure path ────────────────────────────────────────────
                let mut state = read_e2e_state();
                let now = crate::activity_log::now_u64();
                if state.consecutive_failures > 0
                    && now.saturating_sub(state.last_failure_ts) > E2E_FAILURE_WINDOW_SECS
                {
                    info!("WATCHDOG E2E: stale failure counter ({} from {}s ago) — resetting",
                          state.consecutive_failures,
                          now.saturating_sub(state.last_failure_ts));
                    state.consecutive_failures = 0;
                }
                state.consecutive_failures += 1;
                state.last_failure_ts = now;
                write_e2e_state(&state);

                // Tolerate up to 3 transient failures — only exit on 4+ consecutive.
                // Rationale: after an alarm trigger or Tydom reboot, the WebSocket can
                // show as connected (is_tydom_connected=true) but fail pings for several
                // probe cycles (~10-15 min) while the internal reconnect loop recovers.
                // Exiting at 2 failures caused a 13-min restart loop in that scenario.
                if state.consecutive_failures < 4 {
                    warn!("WATCHDOG E2E: failure #{} (transient?) — will retry in {}s before restarting",
                          state.consecutive_failures, cfg.e2e_interval_secs);
                    continue;
                }

                warn!("WATCHDOG E2E: {} consecutive failures → app restart (run.sh will recover)",
                      state.consecutive_failures);
                wd_bridge.log_activity("error", "watchdog",
                    &format!("E2E pipeline mort ({} échecs consécutifs) → redémarrage app",
                             state.consecutive_failures)).await;
                tokio::time::sleep(Duration::from_secs(1)).await;
                std::process::exit(0);
            }
        });
    }

    // ── Deadman switch: catches a hung main watchdog loop ───────────────────
    // Independent task touching ONLY `watchdog_heartbeat` (a plain atomic) —
    // no Mutex, no bridge method call that could itself block. This is the
    // hard backstop for the class of bug found in v1.0.192: a publish() call
    // holding the MQTT client Mutex while backpressured could deadlock against
    // the reconnect loop, which in turn starved the main watchdog loop (stuck
    // acquiring an unrelated Mutex held by a task waiting on that same stuck
    // publish) — so `mqtt_restart_secs` never fired despite MQTT being down
    // for minutes. If the main loop ever stops ticking for any reason, this
    // task force-exits so the supervisor (the add-on's run.sh loop) can recover, instead of requiring a manual
    // `killall tydombridge` on the router.
    {
        let wd_bridge = bridge.clone();
        tokio::spawn(async move {
            // Grace comfortably exceeds the main loop's own 90s startup grace +
            // first 10s tick (100s), mirroring the E2E probe's 150s convention —
            // avoids a false trip on a slow cold boot.
            const HEARTBEAT_GRACE_SECS: u64 = 150;
            // 6 consecutive missed 10s ticks — a genuine hang, not scheduling jitter.
            const HEARTBEAT_STALE_SECS: u64 = 60;
            tokio::time::sleep(Duration::from_secs(HEARTBEAT_GRACE_SECS)).await;
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let last_beat = wd_bridge.watchdog_heartbeat.load(Ordering::Relaxed);
                let stale_for = now.saturating_sub(last_beat);
                if stale_for >= HEARTBEAT_STALE_SECS {
                    warn!("DEADMAN WATCHDOG: main watchdog loop hasn't ticked in {}s (threshold={}s) \
                           — it is hung (likely a Mutex deadlock elsewhere) — force exit (run.sh will recover)",
                          stale_for, HEARTBEAT_STALE_SECS);
                    std::process::exit(1);
                }
            }
        });
    }
}

/// Read MemAvailable from /proc/meminfo. Returns 0 on error or non-Linux.
fn read_mem_available_kb() -> u64 {
    let Ok(content) = std::fs::read_to_string("/proc/meminfo") else { return 0 };
    for line in content.lines() {
        if line.starts_with("MemAvailable:") {
            return line.split_whitespace().nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        }
    }
    0
}
