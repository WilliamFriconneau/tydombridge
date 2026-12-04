use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::alarm::MqttAlarm;
use super::binary_sensor::MqttBinarySensor;
use super::box_info::MqttBoxInfo;
use super::cover::MqttCover;
use super::light::MqttLight;
use super::lock::MqttLock;
use super::scene::MqttScene;
use super::sensor::MqttSensor;
use super::switch::MqttSwitch;
use super::thermostat::MqttThermostat;
use super::weather::MqttWeather;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "device_type")]
#[allow(clippy::large_enum_variant)]
pub enum MqttDevice {
    #[serde(rename = "cover")]
    Cover(MqttCover),

    #[serde(rename = "light")]
    Light(MqttLight),

    #[serde(rename = "alarm_control_panel")]
    Alarm(MqttAlarm),

    #[serde(rename = "switch")]
    Switch(MqttSwitch),

    #[serde(rename = "lock")]
    Lock(MqttLock),

    #[serde(rename = "climate")]
    Thermostat(MqttThermostat),

    #[serde(rename = "binary_sensor")]
    BinarySensor(MqttBinarySensor),

    #[serde(rename = "sensor")]
    Sensor(MqttSensor),

    #[serde(rename = "weather")]
    Weather(MqttWeather),

    #[serde(rename = "scene")]
    Scene(MqttScene),

    #[serde(rename = "update")]
    BoxInfo(MqttBoxInfo),

    #[serde(rename = "unknown")]
    Unknown {
        #[serde(rename = "device_id")]
        device_id: u64,
        #[serde(rename = "endpoint_id")]
        endpoint_id: u64,
        #[serde(rename = "id")]
        mqtt_id: String,
        #[serde(rename = "name")]
        name: String,
        #[serde(flatten)]
        attributes: HashMap<String, serde_json::Value>,
    },
}

impl MqttDevice {
    pub fn device_id(&self) -> u64 {
        match self {
            MqttDevice::Cover(d) => d.device_id,
            MqttDevice::Light(d) => d.device_id,
            MqttDevice::Alarm(d) => d.device_id,
            MqttDevice::Switch(d) => d.device_id,
            MqttDevice::Lock(d) => d.device_id,
            MqttDevice::Thermostat(d) => d.device_id,
            MqttDevice::BinarySensor(d) => d.device_id,
            MqttDevice::Sensor(d) => d.device_id,
            MqttDevice::Weather(d) => d.device_id,
            // Scenes/groups come from a house-level endpoint (/scenarios/file,
            // /groups/file), not a (device_id, endpoint_id) pair — scenario_id
            // stands in for both, matching MqttScene's sole identity field.
            MqttDevice::Scene(d) => d.scenario_id,
            // The gateway itself — a single synthetic instance, not a real
            // (device_id, endpoint_id) pair (see MqttBoxInfo doc).
            MqttDevice::BoxInfo(_) => 0,
            MqttDevice::Unknown { device_id, .. } => *device_id,
        }
    }

    pub fn endpoint_id(&self) -> u64 {
        match self {
            MqttDevice::Cover(d) => d.endpoint_id,
            MqttDevice::Light(d) => d.endpoint_id,
            MqttDevice::Alarm(d) => d.endpoint_id,
            MqttDevice::Switch(d) => d.endpoint_id,
            MqttDevice::Lock(d) => d.endpoint_id,
            MqttDevice::Thermostat(d) => d.endpoint_id,
            MqttDevice::BinarySensor(d) => d.endpoint_id,
            MqttDevice::Sensor(d) => d.endpoint_id,
            MqttDevice::Weather(d) => d.endpoint_id,
            MqttDevice::Scene(d) => d.scenario_id,
            MqttDevice::BoxInfo(_) => 0,
            MqttDevice::Unknown { endpoint_id, .. } => *endpoint_id,
        }
    }

    pub fn mqtt_id(&self) -> &str {
        match self {
            MqttDevice::Cover(d) => &d.mqtt_id,
            MqttDevice::Light(d) => &d.mqtt_id,
            MqttDevice::Alarm(d) => &d.mqtt_id,
            MqttDevice::Switch(d) => &d.mqtt_id,
            MqttDevice::Lock(d) => &d.mqtt_id,
            MqttDevice::Thermostat(d) => &d.mqtt_id,
            MqttDevice::BinarySensor(d) => &d.mqtt_id,
            MqttDevice::Sensor(d) => &d.mqtt_id,
            MqttDevice::Weather(d) => &d.mqtt_id,
            MqttDevice::Scene(d) => &d.mqtt_id,
            MqttDevice::BoxInfo(d) => &d.mqtt_id,
            MqttDevice::Unknown { mqtt_id, .. } => mqtt_id,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            MqttDevice::Cover(d) => &d.name,
            MqttDevice::Light(d) => &d.name,
            MqttDevice::Alarm(d) => &d.name,
            MqttDevice::Switch(d) => &d.name,
            MqttDevice::Lock(d) => &d.name,
            MqttDevice::Thermostat(d) => &d.name,
            MqttDevice::BinarySensor(d) => &d.name,
            MqttDevice::Sensor(d) => &d.name,
            MqttDevice::Weather(d) => &d.name,
            MqttDevice::Scene(d) => &d.name,
            MqttDevice::BoxInfo(d) => &d.name,
            MqttDevice::Unknown { name, .. } => name,
        }
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        match self {
            MqttDevice::Cover(d) => d.update_from_tydom(name, value),
            MqttDevice::Light(d) => d.update_from_tydom(name, value),
            MqttDevice::Alarm(d) => d.update_from_tydom(name, value),
            MqttDevice::Switch(d) => d.update_from_tydom(name, value),
            MqttDevice::Lock(d) => d.update_from_tydom(name, value),
            MqttDevice::Thermostat(d) => d.update_from_tydom(name, value),
            MqttDevice::BinarySensor(d) => d.update_from_tydom(name, value),
            MqttDevice::Sensor(d) => d.update_from_tydom(name, value),
            MqttDevice::Weather(d) => d.update_from_tydom(name, value),
            // Scenes are fire-and-forget (no state topic) — Tydom never pushes
            // updates for a scenario, so there is nothing to apply here.
            MqttDevice::Scene(_) => {}
            // Refreshed only via the one-shot startup `GET /info` fetch, not live
            // pushes — Tydom's spontaneous `POST /info` on connect is not currently
            // routed to device push dispatch (see client.rs message_pump).
            MqttDevice::BoxInfo(_) => {}
            MqttDevice::Unknown { attributes, .. } => { attributes.insert(name.to_string(), value.clone()); }
        }
    }

    /// Returns true if the attribute name is recognised by this device type.
    /// Only strict for Alarm — the safety-critical device where unknown attrs
    /// might indicate a Tydom firmware change worth alerting on.
    pub fn is_known_attribute(&self, name: &str) -> bool {
        match self {
            MqttDevice::Alarm(_) => matches!(name,
                "alarmState" | "alarmMode" | "alarmSOS" |
                "zone1State" | "zone2State" | "zone3State" | "zone4State" |
                "zone5State" | "zone6State" | "zone7State" | "zone8State" |
                "gsmLevel" | "unackedEvent" | "alarmTechnical" |
                "unitAutoProtect" | "unitBatteryDefect" |
                "systAutoProtect" | "systBatteryDefect" | "systSupervisionDefect" |
                "systOpenIssue" | "systSectorDefect" | "systTechnicalDefect" |
                "videoLinkDefect" | "remoteSurveyDefect" | "simDefect" |
                "networkDefect" | "inactiveProduct" | "liveCheckRunning" |
                "outTemperature" | "kernelUpToDate" |
                "irv1State" | "irv2State" | "irv3State" | "irv4State" |
                "lastTriggerEvent" | "changedBy" | "preAlarm" |
                // cdata:eventAlarm is handled separately in the push callback
                "cdata:eventAlarm"
            ),
            // Other device types: accept all (less safety-critical)
            _ => true,
        }
    }
}
