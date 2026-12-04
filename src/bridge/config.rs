//! Configuration for TydomBridge
//!
//! Manages Tydom gateway credentials, alarm zone settings, and MQTT bridge
//! definitions. All settings are loaded from environment variables (or .env).

use serde::{Deserialize, Serialize};

const DEFAULT_TYDOM_HOST: &str = "mediation.tydom.com";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum ConnectionMode {
    LocalOnly,
    LocalWithCloudFallback,
    CloudOnly,
}

impl std::str::FromStr for ConnectionMode {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_lowercase().as_str() {
            "local" => Self::LocalOnly,
            "auto" | "hybrid" => Self::LocalWithCloudFallback,
            "cloud" => Self::CloudOnly,
            _ => Self::LocalWithCloudFallback,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TydomClientConfig {
    pub mac: String,
    pub password: String,
    pub host: String,
    pub user_agent: String,
    pub local_ip: Option<String>,
    pub keep_alive_interval: u64,
    pub request_timeout: u64,
    pub reconnect_max_attempts: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum AlarmBridgeMode {
    Proxy,
    Passthrough,
}

impl std::str::FromStr for AlarmBridgeMode {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_lowercase().as_str() {
            "proxy" => Self::Proxy,
            "passthrough" | "pass" | "direct" => Self::Passthrough,
            _ => Self::Proxy,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlarmConfig {
    pub name: String,
    pub pin: String,
    #[serde(default = "default_alarm_mode")]
    pub bridge_mode: AlarmBridgeMode,
    /// Zones to arm in HA's "home" (present) mode.
    /// Set via ALARM_ZONES_HOME=1 in .env. None = arm all zones.
    #[serde(default)]
    pub zones_home: Option<Vec<u32>>,
    /// Zones to arm in HA's "night" mode.
    /// Set via ALARM_ZONES_NIGHT=2 in .env. None = arm all zones.
    #[serde(default)]
    pub zones_night: Option<Vec<u32>>,
    /// Zones to arm in HA's "away" (absent) mode.
    /// Set via ALARM_ZONES_AWAY=1,2 in .env. None = arm all zones (Tydom default).
    #[serde(default)]
    pub zones_away: Option<Vec<u32>>,
    #[serde(default = "default_auto_ack")]
    pub auto_acknowledge: bool,
    /// When Tydom refuses an arm command (opening left open, detector out of
    /// order), arm anyway with `FORCED_ON` and raise the "Mode dégradé" sensor.
    /// An order given from HA must be obeyed. ALARM_FORCE_ARM=0 to disable.
    #[serde(default = "default_force_arm")]
    pub force_arm: bool,
    /// Every arm order leaves as `FORCED_ON` straight away, without a plain `ON`
    /// first: no refusal beep. If a defect or an open issue was present, the
    /// "Mode dégradé" sensor and a spoken message say so. Off by default (an
    /// opening left open would be armed over). ALARM_FORCE_ARM_ALWAYS=1.
    #[serde(default)]
    pub force_arm_always: bool,
    /// Code used for maintenance mode only. The Tyxal+ answers DENIED to
    /// `alarmCmd MAINTENANCE` with a plain user code (authent USER, 2026-11-09):
    /// it wants the installer or an advanced user code. Empty = `pin`.
    /// ALARM_MAINTENANCE_CODE.
    #[serde(default)]
    pub maintenance_code: String,
    /// Which HA arm modes (home/away/night/disarmed) to expose in discovery.
    /// Default: all four.
    #[serde(default = "default_exposed_states")]
    pub exposed_states: Vec<String>,
}

fn default_exposed_states() -> Vec<String> {
    vec!["home".into(), "away".into(), "night".into(), "disarmed".into()]
}

fn default_alarm_mode() -> AlarmBridgeMode {
    AlarmBridgeMode::Proxy
}

fn default_auto_ack() -> bool {
    true
}

fn default_force_arm() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttConfig {
    pub enabled: bool,
    pub broker: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    /// Topic prefix, e.g. "tydombridge" → publishes to "tydombridge/<device_id>/state"
    pub topic_prefix: String,
}

impl Default for MqttConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            broker: "127.0.0.1".to_string(),
            port: 1883,
            username: None,
            password: None,
            topic_prefix: "tydombridge".to_string(),
        }
    }
}

/// Watchdog configuration — all scenarios default ON.
/// Set any threshold to 0 to disable that specific check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WatchdogConfig {
    /// Restart process if Tydom stays offline for this many seconds (0 = disabled).
    /// Set high enough that the internal reconnect loop (backoff up to 30s) can
    /// retry several times before giving up. Default: 180s.
    pub tydom_restart_secs: u64,
    /// Restart process if MQTT stays offline for this many seconds (0 = disabled).
    /// Default: 60s (forced to 0 when MQTT is disabled)
    pub mqtt_restart_secs: u64,
    /// Restart process if no push message received from Tydom for this many seconds (0 = disabled).
    /// Keepalive fires every 30s so silence longer than this = dead connection or zombie TCP.
    /// Default: 120s (4× keepalive interval, catches silent Tydom failures)
    pub tydom_silence_secs: u64,
    /// Auto-recover alarm if triggered for longer than this many minutes (0 = disabled).
    /// Recovery sequence: disarm → ACK defects → re-arm to pre-trigger mode.
    /// Default: 10 min
    pub alarm_recovery_mins: u64,
    /// Re-arm alarm to its pre-trigger mode after auto-recovery.
    /// Default: true (always re-arm)
    pub alarm_rearm: bool,
    /// Retry a failed arm command after this many seconds using the full workaround
    /// sequence (ACK defects → wait → re-arm). Set to 0 to disable.
    /// Default: 30s
    pub alarm_pending_retry_secs: u64,
    /// Active E2E probe interval in seconds (0 = disabled).
    /// Every N seconds: send POST /refresh/all, wait 10s for Tydom push.
    /// On failure: restart this process only; the add-on's run.sh loop
    /// relaunches it.
    /// Default: 60s (1 min) — 4 consecutive failures restart in ~4-5 min.
    pub e2e_interval_secs: u64,
}

impl Default for WatchdogConfig {
    fn default() -> Self {
        Self {
            tydom_restart_secs: 180,
            mqtt_restart_secs: 60,
            tydom_silence_secs: 120,
            alarm_recovery_mins: 10,
            alarm_rearm: true,
            alarm_pending_retry_secs: 30,
            e2e_interval_secs: 60,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub tydom: TydomConfig,
    pub alarm: AlarmConfig,
    pub mqtt: MqttConfig,
    pub watchdog: WatchdogConfig,
    pub http_bind: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TydomConfig {
    pub mac: String,
    pub password: String,
    pub mode: ConnectionMode,
    pub local_ip: Option<String>,
    pub user_agent: String,
}

impl Config {
    pub fn from_env() -> Result<Self, Box<dyn std::error::Error>> {
        dotenv::dotenv().ok();

        let mac = std::env::var("TYDOM_MAC")
            .unwrap_or_else(|_| "001A25000000".to_string())
            .to_lowercase();
        let password = std::env::var("TYDOM_PASSWORD")
            .unwrap_or_else(|_| "".to_string());
        let mode = std::env::var("TYDOM_CONNECTION_MODE")
            .unwrap_or_else(|_| "auto".to_string())
            .parse()
            .unwrap_or(ConnectionMode::LocalWithCloudFallback);
        let local_ip = std::env::var("TYDOM_LOCAL_IP").ok();
        let user_agent = std::env::var("TYDOM_USER_AGENT")
            .unwrap_or_else(|_| DEFAULT_USER_AGENT.to_string());

        let mut alarm = AlarmConfig {
            name: std::env::var("ALARM_NAME")
                .unwrap_or_else(|_| "Alarme Maison".to_string()),
            pin: std::env::var("ALARM_PIN")
                .unwrap_or_else(|_| "123456".to_string()),
            bridge_mode: std::env::var("ALARM_BRIDGE_MODE")
                .unwrap_or_else(|_| "Proxy".to_string())
                .parse()
                .unwrap_or(AlarmBridgeMode::Proxy),
            zones_home: parse_zones(&std::env::var("ALARM_ZONES_HOME").ok()),
            zones_night: parse_zones(&std::env::var("ALARM_ZONES_NIGHT").ok()),
            zones_away: parse_zones(&std::env::var("ALARM_ZONES_AWAY").ok()),
            auto_acknowledge: std::env::var("ALARM_AUTO_ACK")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(true),
            force_arm: std::env::var("ALARM_FORCE_ARM")
                .map(|s| s != "0" && !s.eq_ignore_ascii_case("false"))
                .unwrap_or(true),
            maintenance_code: std::env::var("ALARM_MAINTENANCE_CODE").unwrap_or_default(),
            force_arm_always: std::env::var("ALARM_FORCE_ARM_ALWAYS")
                .map(|s| s == "1" || s.eq_ignore_ascii_case("true"))
                .unwrap_or(false),
            exposed_states: std::env::var("ALARM_EXPOSED_STATES")
                .ok()
                .map(|s| s.split(',').map(|x| x.trim().to_lowercase()).collect())
                .unwrap_or_else(default_exposed_states),
        };
        // Auto-remove "night" when it would be identical to "home" (same zones or both unset).
        // Avoids exposing two buttons that do the exact same thing in HA.
        if alarm.zones_night == alarm.zones_home {
            alarm.exposed_states.retain(|s| s != "night");
        }

        // Localhost-only by default; the add-on sets HTTP_BIND to expose it.
        let http_bind = std::env::var("HTTP_BIND")
            .unwrap_or_else(|_| "127.0.0.1:8080".to_string());

        let mqtt = MqttConfig {
            enabled: std::env::var("MQTT_ENABLED")
                .ok()
                .map(|s| s == "1" || s.to_lowercase() == "true")
                .unwrap_or(false),
            broker: std::env::var("MQTT_BROKER")
                .unwrap_or_else(|_| "127.0.0.1".to_string()),
            port: std::env::var("MQTT_PORT")
                .ok().and_then(|s| s.parse().ok()).unwrap_or(1883),
            username: std::env::var("MQTT_USERNAME").ok().filter(|s| !s.is_empty()),
            password: std::env::var("MQTT_PASSWORD").ok().filter(|s| !s.is_empty()),
            topic_prefix: std::env::var("MQTT_TOPIC_PREFIX")
                .unwrap_or_else(|_| "tydombridge".to_string()),
        };

        let watchdog = WatchdogConfig {
            tydom_restart_secs: std::env::var("WATCHDOG_TYDOM_RESTART_SECS")
                .ok().and_then(|s| s.parse().ok()).unwrap_or(180),
            // If MQTT is disabled, never restart for MQTT being down (it's intentionally not connected).
            mqtt_restart_secs: if mqtt.enabled {
                std::env::var("WATCHDOG_MQTT_RESTART_SECS")
                    .ok().and_then(|s| s.parse().ok()).unwrap_or(60)
            } else {
                0
            },
            tydom_silence_secs: std::env::var("WATCHDOG_TYDOM_SILENCE_SECS")
                .ok().and_then(|s| s.parse().ok()).unwrap_or(120),
            alarm_recovery_mins: std::env::var("WATCHDOG_ALARM_RECOVERY_MINS")
                .ok().and_then(|s| s.parse().ok()).unwrap_or(10),
            alarm_rearm: std::env::var("WATCHDOG_ALARM_REARM")
                .ok()
                .map(|s| s != "0" && s.to_lowercase() != "false")
                .unwrap_or(true),
            alarm_pending_retry_secs: std::env::var("WATCHDOG_ALARM_PENDING_RETRY_SECS")
                .ok().and_then(|s| s.parse().ok()).unwrap_or(30),
            e2e_interval_secs: std::env::var("WATCHDOG_E2E_INTERVAL_SECS")
                .ok().and_then(|s| s.parse().ok()).unwrap_or(60),
        };

        Ok(Self {
            tydom: TydomConfig {
                mac,
                password,
                mode,
                local_ip,
                user_agent,
            },
            alarm,
            mqtt,
            watchdog,
            http_bind,
        })
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.tydom.mac.is_empty() || self.tydom.mac.len() != 12 {
            return Err("TYDOM_MAC must be 12 characters".to_string());
        }
        if self.tydom.password.is_empty() {
            return Err("TYDOM_PASSWORD is required".to_string());
        }
        Ok(())
    }

    /// Returns the Tydom client configuration derived from this app config.
    /// Uses cloud host when mode is CloudOnly, otherwise uses local IP or mDNS hostname.
    pub fn to_tydom_config(&self) -> TydomClientConfig {
        let use_cloud = matches!(self.tydom.mode, ConnectionMode::CloudOnly);
        TydomClientConfig {
            mac: self.tydom.mac.clone(),
            password: self.tydom.password.clone(),
            host: if use_cloud {
                DEFAULT_TYDOM_HOST.to_string()
            } else {
                self.tydom.local_ip.clone()
                    .unwrap_or_else(|| format!("{}.local", self.tydom.mac))
            },
            user_agent: self.tydom.user_agent.clone(),
            local_ip: self.tydom.local_ip.clone(),
            keep_alive_interval: 30,
            request_timeout: 30,
            reconnect_max_attempts: 5,
        }
    }
}

const DEFAULT_USER_AGENT: &str = "TydomGateway/0.2.0";

fn parse_zones(val: &Option<String>) -> Option<Vec<u32>> {
    val.as_ref().and_then(|s| {
        let zones: Vec<u32> = s.split(',')
            .filter_map(|x| x.trim().parse().ok())
            .collect();
        if zones.is_empty() { None } else { Some(zones) }
    })
}

/// Directory holding everything the bridge keeps across restarts (alarm state,
/// pending command, audit log, activity log, lock). `TYDOMBRIDGE_DATA_DIR`:
/// the add-on sets `/config` (its own folder, in HA's backups); the default
/// `/etc/tydombridge` only serves a bare run outside the add-on.
pub fn data_dir() -> std::path::PathBuf {
    std::env::var("TYDOMBRIDGE_DATA_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("/etc/tydombridge"))
}

/// Path of `name` inside `data_dir()`, as a String (for the legacy `&str` APIs).
pub fn data_path(name: &str) -> String {
    data_dir().join(name).to_string_lossy().into_owned()
}
