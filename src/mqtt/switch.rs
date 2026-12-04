use serde::{Deserialize, Serialize};
use serde_json::json;

/// Switch / outlet (OnOffPluginUnit)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttSwitch {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub mqtt_id: String,
    pub name: String,
    pub on: Option<bool>,
}

impl MqttSwitch {
    pub fn new(device_id: u64, endpoint_id: u64, name: String) -> Self {
        Self { device_id, endpoint_id, mqtt_id: format!("{}_{}", device_id, endpoint_id), name, on: None }
    }

    pub fn category(&self) -> &'static str { "switch" }

    pub fn state_str(&self) -> &'static str { if self.on == Some(true) { "ON" } else { "OFF" } }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        match name {
            "level" | "plugCmd" => {
                let v = value.as_u64().map(|n| n > 0)
                    .or_else(|| value.as_str().map(|s| s == "ON" || s == "1"));
                if let Some(on) = v { self.on = Some(on); }
            }
            _ => {}
        }
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": null,
            "unique_id": self.mqtt_id,
            "state_topic": format!("{}/switch/{}/state", prefix, self.mqtt_id),
            "command_topic": format!("{}/switch/{}/set_state", prefix, self.mqtt_id),
            "payload_on": "ON", "payload_off": "OFF",
            "state_on": "ON", "state_off": "OFF",
            "retain": false,
            "device": { "manufacturer": "Delta Dore", "model": "Switch", "name": self.name, "identifiers": self.mqtt_id }
        })
    }
}
