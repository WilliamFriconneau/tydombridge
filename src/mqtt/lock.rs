use serde::{Deserialize, Serialize};
use serde_json::json;

/// Door lock / automatic door (DoorLock — podPosition)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttLock {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub mqtt_id: String,
    pub name: String,
    pub position: Option<String>,
}

impl MqttLock {
    pub fn new(device_id: u64, endpoint_id: u64, name: String) -> Self {
        Self { device_id, endpoint_id, mqtt_id: format!("{}_{}", device_id, endpoint_id), name, position: None }
    }

    pub fn category(&self) -> &'static str { "lock" }

    pub fn state_str(&self) -> &'static str {
        match self.position.as_deref() {
            Some("OPEN") => "UNLOCKED",
            _ => "LOCKED",
        }
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        if name == "podPosition" {
            self.position = value.as_str().map(|s| s.to_uppercase());
        }
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": null,
            "unique_id": self.mqtt_id,
            "state_topic": format!("{}/lock/{}/state", prefix, self.mqtt_id),
            "command_topic": format!("{}/lock/{}/set_state", prefix, self.mqtt_id),
            "payload_lock": "LOCK", "payload_unlock": "UNLOCK",
            "state_locked": "LOCKED", "state_unlocked": "UNLOCKED",
            "retain": false,
            "device": { "manufacturer": "Delta Dore", "model": "Door", "name": self.name, "identifiers": self.mqtt_id }
        })
    }
}
