//! Persistent single-slot alarm command queue.
//!
//! Survives process restarts — if an ARM command was in flight when the bridge
//! crashed or was restarted, the command is retried on next boot after confirming
//! the alarm is not already in the target state.
//!
//! File: /etc/tydombridge/pending_command.json
//! Atomic write: .tmp + fsync + rename
//! TTL: 60 seconds — expired entries are discarded on read.

use log::{info, warn};
use serde::{Deserialize, Serialize};

/// Files in `TYDOMBRIDGE_DATA_DIR` (default `/etc/tydombridge`).
fn queue_path() -> String { crate::bridge::config::data_path("pending_command.json") }
fn fsm_state_path() -> String { crate::bridge::config::data_path("alarm_state.json") }
const TTL_SECS: u64 = 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersistedCommand {
    pub queued_at_unix: u64,
    pub kind: PersistedKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PersistedKind {
    AlarmArm { target: String, device_id: u64, endpoint_id: u64 },
}

impl PersistedCommand {
    pub fn is_expired(&self) -> bool {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        now.saturating_sub(self.queued_at_unix) > TTL_SECS
    }
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Write an alarm ARM command to the persistent queue. Atomic (fsync + rename).
pub fn write(kind: PersistedKind) {
    write_to(&queue_path(), kind);
}

/// Read and validate the pending command, if any.
/// Returns None if absent, expired, or corrupt (stale file removed automatically).
pub fn read() -> Option<PersistedCommand> {
    read_from(&queue_path())
}

/// Remove the pending command file. Safe to call when file doesn't exist.
pub fn clear() {
    clear_at(&queue_path());
}

pub fn write_to(path: &str, kind: PersistedKind) {
    let cmd = PersistedCommand { queued_at_unix: unix_now(), kind };
    let json = match serde_json::to_string(&cmd) {
        Ok(j) => j,
        Err(e) => { warn!("command_queue: serialize error: {}", e); return; }
    };
    write_atomic(path, json.as_bytes());
    info!("command_queue: persisted {:?}", cmd.kind);
}

pub fn read_from(path: &str) -> Option<PersistedCommand> {
    let data = std::fs::read_to_string(path).ok()?;
    let cmd: PersistedCommand = match serde_json::from_str(&data) {
        Ok(c) => c,
        Err(e) => {
            warn!("command_queue: parse error: {} — discarding stale file", e);
            clear_at(path);
            return None;
        }
    };
    if cmd.is_expired() {
        info!("command_queue: entry expired (queued_at_unix={}) — discarding", cmd.queued_at_unix);
        clear_at(path);
        return None;
    }
    Some(cmd)
}

pub fn clear_at(path: &str) {
    let _ = std::fs::remove_file(path);
}

/// Persist the current FSM state to disk (atomic: .tmp + fsync + rename).
/// Called on every FSM state transition so the file always reflects the last known state.
pub fn persist_fsm_state(state: &crate::alarm::AlarmFsmState) {
    let json = match serde_json::to_string(state) {
        Ok(j) => j,
        Err(e) => { warn!("command_queue: fsm serialize error: {}", e); return; }
    };
    // Called from the Tydom message-pump task on every FSM transition. Offload the
    // blocking open+fsync+rename+dir-fsync off that task so a flash stall cannot
    // delay Tydom response routing during an alarm burst. FSM state is utility-only
    // (never loaded at startup), so fire-and-forget is safe. Inline fallback when
    // no runtime is present.
    let path = fsm_state_path();
    let write = move || write_atomic(&path, json.as_bytes());
    match tokio::runtime::Handle::try_current() {
        Ok(_) => { tokio::task::spawn_blocking(write); }
        Err(_) => write(),
    }
}

/// Load the persisted FSM state from disk. Returns None if absent or corrupt (logged).
pub fn load_fsm_state() -> Option<crate::alarm::AlarmFsmState> {
    let data = std::fs::read_to_string(fsm_state_path()).ok()?;
    match serde_json::from_str(&data) {
        Ok(state) => {
            info!("command_queue: FSM state restored from disk: {:?}", state);
            Some(state)
        }
        Err(e) => {
            warn!("command_queue: FSM state parse error ({}), starting from Disarmed", e);
            None
        }
    }
}

fn write_atomic(path: &str, data: &[u8]) {
    use std::io::Write;
    // Per-call unique temp suffix: persist_fsm_state may be offloaded to a blocking
    // thread (see below), so two writes to the same path can overlap. A fixed
    // `.tmp` name would let them clobber each other's temp file and rename a partial
    // write into place. A monotonic counter makes each write's temp file private.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = format!("{}.tmp.{}", path, seq);
    let parent = std::path::Path::new(path).parent();
    if let Some(parent) = parent {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::OpenOptions::new().create(true).write(true).truncate(true).open(&tmp) {
        Ok(mut f) => {
            if let Err(e) = f.write_all(data) {
                warn!("command_queue: write_atomic write failed ({}): {}", path, e);
                let _ = std::fs::remove_file(&tmp);
                return;
            }
            if let Err(e) = f.sync_all() {
                warn!("command_queue: write_atomic sync failed ({}): {}", path, e);
            }
        }
        Err(e) => { warn!("command_queue: write_atomic open failed ({}): {}", path, e); return; }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        warn!("command_queue: write_atomic rename failed ({}): {}", path, e);
        let _ = std::fs::remove_file(&tmp);
        return;
    }
    // fsync the parent directory so the rename (directory-entry update) is durable
    // across a power loss — without this the "atomic replace" is not crash-safe.
    if let Some(parent) = parent {
        if let Ok(dir) = std::fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmppath(name: &str) -> String {
        std::env::temp_dir()
            .join(format!("tydom_cq_{}_{}", std::process::id(), name))
            .to_str()
            .unwrap()
            .to_string()
    }

    #[test]
    fn write_read_clear_roundtrip() {
        let path = tmppath("roundtrip.json");
        clear_at(&path); // clean start

        write_to(&path, PersistedKind::AlarmArm {
            target: "ARM_AWAY".into(),
            device_id: 42,
            endpoint_id: 0,
        });

        let cmd = read_from(&path).expect("should read back");
        match &cmd.kind {
            PersistedKind::AlarmArm { target, device_id, endpoint_id } => {
                assert_eq!(target, "ARM_AWAY");
                assert_eq!(*device_id, 42);
                assert_eq!(*endpoint_id, 0);
            }
        }

        clear_at(&path);
        assert!(read_from(&path).is_none(), "should be gone after clear");
    }

    #[test]
    fn read_returns_none_when_file_absent() {
        let path = tmppath("absent.json");
        clear_at(&path);
        assert!(read_from(&path).is_none());
    }

    #[test]
    fn read_discards_corrupt_file() {
        let path = tmppath("corrupt.json");
        std::fs::write(&path, b"not valid json").unwrap();
        assert!(read_from(&path).is_none(), "corrupt file should return None");
        assert!(!std::path::Path::new(&path).exists(), "corrupt file should be removed");
    }

    #[test]
    fn read_discards_expired_entry() {
        let path = tmppath("expired.json");
        // Write with a timestamp well in the past (TTL_SECS + 1 ago)
        let expired = PersistedCommand {
            queued_at_unix: unix_now().saturating_sub(TTL_SECS + 10),
            kind: PersistedKind::AlarmArm {
                target: "ARM_HOME".into(),
                device_id: 1,
                endpoint_id: 0,
            },
        };
        let json = serde_json::to_string(&expired).unwrap();
        std::fs::write(&path, json.as_bytes()).unwrap();

        assert!(read_from(&path).is_none(), "expired entry should return None");
        assert!(!std::path::Path::new(&path).exists(), "expired file should be removed");
    }

    #[test]
    fn is_expired_within_ttl() {
        let cmd = PersistedCommand {
            queued_at_unix: unix_now(),
            kind: PersistedKind::AlarmArm { target: "ARM_AWAY".into(), device_id: 1, endpoint_id: 0 },
        };
        assert!(!cmd.is_expired(), "brand-new entry should not be expired");
    }

    #[test]
    fn is_expired_past_ttl() {
        let cmd = PersistedCommand {
            queued_at_unix: unix_now().saturating_sub(TTL_SECS + 1),
            kind: PersistedKind::AlarmArm { target: "ARM_AWAY".into(), device_id: 1, endpoint_id: 0 },
        };
        assert!(cmd.is_expired(), "old entry should be expired");
    }

    #[test]
    fn atomic_write_leaves_no_tmp_on_success() {
        let path = tmppath("atomic.json");
        clear_at(&path);
        write_to(&path, PersistedKind::AlarmArm {
            target: "ARM_NIGHT".into(),
            device_id: 99,
            endpoint_id: 1,
        });
        let tmp = format!("{}.tmp", path);
        assert!(!std::path::Path::new(&tmp).exists(), ".tmp should be renamed away");
        assert!(std::path::Path::new(&path).exists(), "target file should exist");
        clear_at(&path);
    }
}
