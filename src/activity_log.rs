//! Activity logging with circular buffer and disk persistence.
//!
//! Tracks Tydom/MQTT activity for debugging and monitoring.
//! 100-entry circular buffer in RAM, flushed to disk every 5 min, only when
//! something changed, through a temp file + rename.
//!
//! Why (reliability pass of 17/10/2026): the file lives on the router's NAND
//! (`/etc/tydombridge/activity.json`, ~13 KB of pretty JSON). It used to be
//! rewritten in place every 30 s, whether or not anything had changed: ~2 900
//! writes and ~37 MB a day on flash, and a power cut in the middle of `write`
//! left a truncated file that the next start silently threw away. These entries
//! are a debugging aid, not a record — losing the last 5 min on a crash is fine;
//! wearing the flash or keeping a half-written file is not.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::fs;
use tokio::sync::Mutex;

/// Maximum number of entries to keep in memory
const MAX_ENTRIES: usize = 100;
/// Flush period. See the module doc for why it is not 30 s any more.
const FLUSH_INTERVAL_SECS: u64 = 300;

/// Single activity event
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ActivityEntry {
    #[serde(rename = "tydom_request")]
    TydomRequest {
        timestamp: i64,
        endpoint: String,
        action: String,
        device_id: Option<u64>,
    },
    #[serde(rename = "tydom_response")]
    TydomResponse {
        timestamp: i64,
        success: bool,
        error: Option<String>,
    },
    #[serde(rename = "mqtt_publish")]
    MqttPublish {
        timestamp: i64,
        topic: String,
        payload_preview: String,
    },
    #[serde(rename = "mqtt_response")]
    MqttResponse {
        timestamp: i64,
        topic: String,
        success: bool,
    },
    #[serde(rename = "watchdog_trigger")]
    WatchdogTrigger {
        timestamp: i64,
        reason: String,
        details: String,
    },
    #[serde(rename = "connection_event")]
    ConnectionEvent {
        timestamp: i64,
        service: String,
        event: String,
    },
}

/// Activity log with circular buffer and periodic flush
pub struct ActivityLog {
    buffer: Arc<Mutex<VecDeque<ActivityEntry>>>,
    last_flush: Arc<AtomicU64>,
    /// Bumped on every `push`; the flush task writes only when it moved.
    generation: Arc<AtomicU64>,
    persistence_path: PathBuf,
    pub app_start_time: SystemTime,
}

impl ActivityLog {
    /// Create new ActivityLog with optional persistence load
    pub fn new(persistence_path: PathBuf) -> Self {
        let app_start_time = SystemTime::now();
        let last_flush = Arc::new(AtomicU64::new(0));

        // Populate VecDeque before wrapping in Mutex — no async needed at construction time.
        let mut initial = VecDeque::with_capacity(MAX_ENTRIES);
        if let Ok(entries) = Self::load_from_disk(&persistence_path) {
            for entry in entries.into_iter().take(MAX_ENTRIES) {
                initial.push_back(entry);
            }
        }
        let buffer = Arc::new(Mutex::new(initial));

        let log = Self {
            buffer,
            last_flush,
            generation: Arc::new(AtomicU64::new(0)),
            persistence_path,
            app_start_time,
        };

        log.spawn_flush_task();
        log
    }

    /// Load entries from disk (corruption-tolerant)
    fn load_from_disk(path: &PathBuf) -> Result<Vec<ActivityEntry>, Box<dyn std::error::Error>> {
        let content = std::fs::read_to_string(path)?;
        let entries: Vec<ActivityEntry> = serde_json::from_str(&content)?;
        Ok(entries)
    }

    /// Push new entry to buffer (evicts oldest if full)
    pub async fn push(&self, entry: ActivityEntry) {
        let mut buffer = self.buffer.lock().await;
        if buffer.len() >= MAX_ENTRIES {
            buffer.pop_front();
        }
        buffer.push_back(entry);
        self.generation.fetch_add(1, Ordering::Relaxed);
    }

    /// Get recent entries (most recent first)
    pub async fn get_recent(&self, limit: usize) -> Vec<ActivityEntry> {
        let buffer = self.buffer.lock().await;
        let iter = buffer.iter().rev();
        if limit >= buffer.len() {
            iter.cloned().collect()
        } else {
            iter.take(limit).cloned().collect()
        }
    }

    /// Get app uptime in seconds
    pub fn app_uptime_secs(&self) -> u64 {
        self.app_start_time
            .elapsed()
            .unwrap_or_default()
            .as_secs()
    }

    /// Spawn background flush task: every `FLUSH_INTERVAL_SECS`, and only if
    /// `push` was called since the last successful flush.
    fn spawn_flush_task(&self) {
        let buffer = self.buffer.clone();
        let path = self.persistence_path.clone();
        let last_flush = self.last_flush.clone();
        let generation = self.generation.clone();

        tokio::spawn(async move {
            let mut flushed_gen = 0u64;
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(FLUSH_INTERVAL_SECS));
            loop {
                interval.tick().await;
                let gen = generation.load(Ordering::Relaxed);
                if gen == flushed_gen {
                    continue; // nothing new: spare the flash
                }
                if Self::flush_to_disk(&buffer, &path, &last_flush).await {
                    flushed_gen = gen;
                }
            }
        });
    }

    /// Flush buffer to disk atomically (temp file, then rename over the old one).
    /// Returns true when the file was written.
    async fn flush_to_disk(
        buffer: &Arc<Mutex<VecDeque<ActivityEntry>>>,
        path: &PathBuf,
        last_flush: &Arc<AtomicU64>,
    ) -> bool {
        let entries = buffer.lock().await;
        if entries.is_empty() {
            return false;
        }

        let json = match serde_json::to_string_pretty(&*entries) {
            Ok(j) => j,
            Err(e) => {
                log::error!("Failed to serialize activity log: {}", e);
                return false;
            }
        };
        drop(entries);

        let tmp = path.with_extension("json.tmp");
        if let Err(e) = fs::write(&tmp, json).await {
            log::error!("Failed to flush activity log: {}", e);
            return false;
        }
        if let Err(e) = fs::rename(&tmp, path).await {
            log::error!("Failed to move activity log into place: {}", e);
            return false;
        }
        last_flush.store(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            Ordering::Relaxed,
        );
        true
    }

    /// Get statistics for last hour
    pub async fn get_stats_last_hour(&self) -> ActivityStats {
        let one_hour_ago = Utc::now() - chrono::Duration::hours(1);
        let buffer = self.buffer.lock().await;

        let mut stats = ActivityStats::default();

        for entry in buffer.iter() {
            let entry_time = match entry {
                ActivityEntry::TydomRequest { timestamp, .. }
                | ActivityEntry::TydomResponse { timestamp, .. }
                | ActivityEntry::MqttPublish { timestamp, .. }
                | ActivityEntry::MqttResponse { timestamp, .. }
                | ActivityEntry::WatchdogTrigger { timestamp, .. }
                | ActivityEntry::ConnectionEvent { timestamp, .. } => {
                    DateTime::<Utc>::from_timestamp(*timestamp, 0).unwrap_or_default()
                }
            };

            if entry_time < one_hour_ago {
                continue;
            }

            match entry {
                ActivityEntry::TydomRequest { .. } => stats.tydom_requests += 1,
                ActivityEntry::TydomResponse { success: false, .. } => stats.tydom_errors += 1,
                ActivityEntry::MqttPublish { .. } => stats.mqtt_publishes += 1,
                ActivityEntry::WatchdogTrigger { .. } => stats.watchdog_triggers += 1,
                _ => {}
            }
        }

        stats
    }
}

#[derive(Debug, Default, Serialize)]
pub struct ActivityStats {
    pub tydom_requests: u32,
    pub tydom_errors: u32,
    pub mqtt_publishes: u32,
    pub watchdog_triggers: u32,
}

/// Helper: get current Unix timestamp as i64
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

/// Helper: get current Unix timestamp as u64
pub fn now_u64() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::NamedTempFile;

    fn create_test_log() -> ActivityLog {
        let temp_file = NamedTempFile::new().unwrap();
        ActivityLog::new(temp_file.path().to_path_buf())
    }

    #[tokio::test]
    async fn test_buffer_limit() {
        let log = create_test_log();

        // Push 150 entries
        for i in 0..150 {
            log.push(ActivityEntry::TydomResponse {
                timestamp: i,
                success: true,
                error: None,
            })
            .await;
        }

        // Should only keep 100
        let entries = log.get_recent(200).await;
        assert_eq!(entries.len(), 100);

        // get_recent returns most recent FIRST, so:
        // entries[0] = timestamp 149 (most recent)
        // entries[99] = timestamp 50 (oldest kept)
        if let ActivityEntry::TydomResponse { timestamp, .. } = &entries[0] {
            assert_eq!(*timestamp, 149); // Most recent
        }
        if let ActivityEntry::TydomResponse { timestamp, .. } = &entries[99] {
            assert_eq!(*timestamp, 50); // Oldest kept (0-49 evicted)
        }
    }

    #[tokio::test]
    async fn test_persistence_roundtrip() {
        let temp_file = NamedTempFile::new().unwrap();
        let path = temp_file.path().to_path_buf();

        // First write directly to disk
        let entry = ActivityEntry::ConnectionEvent {
            timestamp: 12345,
            service: "test".to_string(),
            event: "connected".to_string(),
        };
        let json = serde_json::to_string_pretty(&vec![entry]).unwrap();
        fs::write(&path, json).await.unwrap();

        // Now load it through ActivityLog
        // Note: We create log in a blocking context to avoid runtime-in-runtime issue
        let log = tokio::task::spawn_blocking(move || {
            ActivityLog::new(path)
        })
        .await
        .unwrap();

        let entries = log.get_recent(10).await;
        assert_eq!(entries.len(), 1);

        if let ActivityEntry::ConnectionEvent { service, event, .. } = &entries[0] {
            assert_eq!(service, "test");
            assert_eq!(event, "connected");
        } else {
            panic!("Wrong entry type");
        }
    }

    #[tokio::test]
    async fn test_app_uptime() {
        let log = create_test_log();
        std::thread::sleep(std::time::Duration::from_secs(1));
        let uptime = log.app_uptime_secs();
        assert!(uptime >= 1);
        assert!(uptime < 5); // Should be ~1s
    }

    #[tokio::test]
    async fn test_stats_aggregation() {
        let log = create_test_log();
        let now = now();

        // Add some entries
        log.push(ActivityEntry::TydomRequest {
            timestamp: now,
            endpoint: "/test".to_string(),
            action: "test".to_string(),
            device_id: None,
        })
        .await;
        log.push(ActivityEntry::TydomResponse {
            timestamp: now,
            success: false,
            error: Some("error".to_string()),
        })
        .await;
        log.push(ActivityEntry::MqttPublish {
            timestamp: now,
            topic: "test".to_string(),
            payload_preview: "test".to_string(),
        })
        .await;

        let stats = log.get_stats_last_hour().await;
        assert_eq!(stats.tydom_requests, 1);
        assert_eq!(stats.tydom_errors, 1);
        assert_eq!(stats.mqtt_publishes, 1);
    }
}
