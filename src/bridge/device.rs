use serde::{Deserialize, Serialize};
use std::fmt;

/// Device types relevant to a Tydom bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MatterDeviceType {
    WindowCovering,
    GarageDoor,
    DimmableLight,
    OnOffLight,
    OnOffPluginUnit,
    DoorLock,
    Thermostat,
    ContactSensor,
    TemperatureSensor,
    HumiditySensor,
    SmokeDetector,
    WaterLeakDetector,
    AlarmPanel,
    /// Physical Tydom weather station (`usage="weather"`) — distinct from the alarm
    /// panel's own outTemperature reading. Not a real Matter device type; this enum
    /// predates the switch to MQTT-only and is kept as the internal classification
    /// label regardless (see project history — Matter bridging was abandoned).
    WeatherStation,
    Unknown,
}

impl fmt::Display for MatterDeviceType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?}", self)
    }
}

/// Simplified alarm state
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AlarmState {
    Disarmed,
    ArmedAway,
    ArmedHome,
    ArmedNight,
    Triggered,
    Unknown,
}

impl std::str::FromStr for AlarmState {
    type Err = std::convert::Infallible;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s.to_uppercase().as_str() {
            "OFF" | "DISARMED" | "DISARM" => Self::Disarmed,
            "ON" | "ARM_AWAY" | "AWAY" | "ARMED_AWAY" => Self::ArmedAway,
            "HOME" | "ARM_HOME" | "ARMED_HOME" | "ZONE_1" => Self::ArmedHome,
            "NIGHT" | "ARM_NIGHT" | "ARMED_NIGHT" | "ZONE_2" => Self::ArmedNight,
            "TRIGGERED" | "ALARM" => Self::Triggered,
            _ => Self::Unknown,
        })
    }
}

impl AlarmState {
    pub fn to_tydom_cmd(&self) -> &str {
        match self {
            Self::Disarmed => "OFF",
            Self::ArmedAway | Self::ArmedHome | Self::ArmedNight => "ON",
            Self::Triggered => "PANIC",
            Self::Unknown => "OFF",
        }
    }

    /// Same as `to_tydom_cmd`, but arms with `FORCED_ON`: the panel arms even
    /// with an opening left open or a detector out of order (left unwatched).
    pub fn to_tydom_cmd_forced(&self) -> &str {
        if self.is_armed() { "FORCED_ON" } else { self.to_tydom_cmd() }
    }

    pub fn is_armed(&self) -> bool {
        matches!(self, Self::ArmedAway | Self::ArmedHome | Self::ArmedNight)
    }
}

/// Attribute identifier within a cluster.
pub type AttributeId = String;

/// Attribute value
pub type AttributeValue = serde_json::Value;
