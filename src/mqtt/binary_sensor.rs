use serde::{Deserialize, Serialize};
use serde_json::json;

/// Generic binary sensor (ContactSensor, SmokeDetector, WaterLeakDetector)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttBinarySensor {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub mqtt_id: String,
    pub name: String,
    pub device_class: String,  // "opening", "smoke", "moisture"
    pub attr_name: String,     // "openIssue", "smokeDefect", "leakDefect"
    pub active: Option<bool>,
}

impl MqttBinarySensor {
    pub fn new(device_id: u64, endpoint_id: u64, name: String, device_class: &str, attr_name: &str) -> Self {
        Self {
            device_id, endpoint_id,
            mqtt_id: format!("{}_{}", device_id, endpoint_id),
            name,
            device_class: device_class.to_string(),
            attr_name: attr_name.to_string(),
            active: None,
        }
    }

    pub fn category(&self) -> &'static str { "binary_sensor" }

    pub fn state_str(&self) -> &'static str { if self.active == Some(true) { "ON" } else { "OFF" } }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        let bool_val = || value.as_bool()
            .or_else(|| value.as_str().map(|s| s == "true" || s == "1" || s == "ON"));

        if name == self.attr_name {
            self.active = bool_val();
        }
        // Backward compat: some Tydom firmware (window/windowFrench/windowSliding) sends
        // "openIssue" instead of "intrusionDetect". Accept both so no existing sensor breaks.
        if name == "openIssue" && self.attr_name == "intrusionDetect" {
            self.active = bool_val();
        }
        // openInitialState: string snapshot of initial state ("OPEN"/"CLOSED") on startup
        if name == "openInitialState" && (self.attr_name == "intrusionDetect" || self.attr_name == "openIssue") {
            self.active = value.as_str().map(|s| s == "OPEN");
        }
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": null,
            "unique_id": self.mqtt_id,
            "device_class": self.device_class,
            "state_topic": format!("{}/binary_sensor/{}/state", prefix, self.mqtt_id),
            "payload_on": "ON", "payload_off": "OFF",
            "device": { "manufacturer": "Delta Dore", "model": "Sensor", "name": self.name, "identifiers": self.mqtt_id }
        })
    }
}
