//! Persistent alarm audit log — append-only file, survives reboots.
//!
//! Every alarm event (state change, MQTT command, Tydom push, physical trigger)
//! is written as a JSON line to /etc/tydombridge/alarm_events.log.
//! It lives in the data directory (`/config` in the add-on, i.e.
//! `/addon_configs/<add-on slug>` on Home Assistant OS).
//!
//! Size bound: once the file passes MAX_LINES it is cut back to the last
//! KEEP_LINES — at startup **and while running**. Until 17/10/2026 the trim ran at
//! startup only, so a bridge that stays up for months (29 days at the time) grew
//! the file without limit on the router's small flash. The trim writes a temp file
//! and renames it, so a power cut never leaves a half-written log; a mutex
//! serialises appends and trims so no line is lost between the read and the
//! rename.

use chrono::Utc;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// Maximum lines before trim
const MAX_LINES: usize = 5000;
/// Lines kept after trim
const KEEP_LINES: usize = 4000;

pub struct AlarmAuditLog {
    path: PathBuf,
    /// Lines in the file, as far as this process knows (counted at startup,
    /// bumped on every append). Drives the runtime trim.
    lines: Arc<AtomicUsize>,
    /// Serialises file access between appends (spawn_blocking) and trims.
    file_lock: Arc<Mutex<()>>,
}

impl AlarmAuditLog {
    pub fn new(path: PathBuf) -> Self {
        let lines = trim_file(&path, MAX_LINES, KEEP_LINES);
        Self {
            path,
            lines: Arc::new(AtomicUsize::new(lines)),
            file_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn append(&self, source: &str, event: &str, description: &str, extra: serde_json::Value) {
        let entry = serde_json::json!({
            "ts": Utc::now().to_rfc3339(),
            "source": source,
            "event": event,
            "description": description,
            "extra": extra,
        });
        let line = format!("{}\n", entry);
        let path = self.path.clone();
        let lines = self.lines.clone();
        let file_lock = self.file_lock.clone();
        let write = move || {
            let _guard = file_lock.lock().unwrap_or_else(|e| e.into_inner());
            match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
                Ok(mut f) => { let _ = f.write_all(line.as_bytes()); let _ = f.sync_all(); }
                Err(e) => { log::warn!("AlarmAuditLog: cannot write to {:?}: {}", path, e); return; }
            }
            if lines.fetch_add(1, Ordering::Relaxed) + 1 > MAX_LINES {
                lines.store(trim_file(&path, MAX_LINES, KEEP_LINES), Ordering::Relaxed);
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(_) => { tokio::task::spawn_blocking(write); }
            Err(_) => write(),
        }
    }

    pub fn read_last(&self, n: usize) -> Vec<serde_json::Value> {
        let content = match std::fs::read_to_string(&self.path) {
            Ok(c) => c,
            Err(_) => return vec![],
        };
        content.lines()
            .rev()
            .take(n)
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
}

/// Cut `path` back to its last `keep` lines when it has more than `max`, through a
/// temp file + rename. Returns the number of lines left in the file (0 if absent).
fn trim_file(path: &Path, max: usize, keep: usize) -> usize {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() <= max {
        return lines.len();
    }
    let kept = &lines[lines.len() - keep..];
    let tmp = path.with_extension("log.tmp");
    let write = std::fs::write(&tmp, kept.join("\n") + "\n").and_then(|_| std::fs::rename(&tmp, path));
    match write {
        Ok(()) => kept.len(),
        Err(e) => {
            log::warn!("AlarmAuditLog: trim failed: {}", e);
            lines.len()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trim_keeps_the_last_lines_and_reports_the_count() {
        let dir = std::env::temp_dir().join(format!("tb-audit-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("alarm_events.log");
        let body: String = (0..12).map(|i| format!("{}\n", i)).collect();
        std::fs::write(&path, body).unwrap();
        assert_eq!(trim_file(&path, 10, 4), 4);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "8\n9\n10\n11\n");
        assert_eq!(trim_file(&path, 10, 4), 4, "under the limit: untouched");
        assert!(!path.with_extension("log.tmp").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn runtime_append_trims_without_restart() {
        let dir = std::env::temp_dir().join(format!("tb-audit-rt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("alarm_events.log");
        let log = AlarmAuditLog::new(path.clone());
        for _ in 0..(MAX_LINES + 1) {
            log.append("test", "E", "d", serde_json::json!({}));
        }
        let n = std::fs::read_to_string(&path).unwrap().lines().count();
        assert_eq!(n, KEEP_LINES);
        std::fs::remove_dir_all(&dir).ok();
    }
}
