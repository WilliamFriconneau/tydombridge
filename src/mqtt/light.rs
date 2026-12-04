use serde::{Deserialize, Serialize};
use serde_json::json;

/// Light device (MQTT format from tydom2mqtt)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttLight {
    #[serde(rename = "device_id")]
    pub device_id: u64,

    #[serde(rename = "endpoint_id")]
    pub endpoint_id: u64,

    #[serde(rename = "id")]
    pub mqtt_id: String,

    #[serde(rename = "light_name")]
    pub name: String,

    #[serde(rename = "device_type")]
    pub device_type: String,  // "light"

    /// Brightness level (0-100)
    #[serde(rename = "level", skip_serializing_if = "Option::is_none")]
    pub level: Option<u32>,

    /// On/off state
    #[serde(rename = "onOff", skip_serializing_if = "Option::is_none")]
    pub on_off: Option<bool>,
}

impl MqttLight {
    pub fn new(device_id: u64, endpoint_id: u64, name: String) -> Self {
        Self {
            device_id,
            endpoint_id,
            mqtt_id: format!("{}_{}", device_id, endpoint_id),
            name,
            device_type: "light".to_string(),
            level: None,
            on_off: None,
        }
    }

    pub fn category(&self) -> &'static str {
        "light"
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": null,
            "brightness_scale": 100,
            "unique_id": self.mqtt_id,
            "optimistic": true,
            "brightness_state_topic": format!("{}/light/{}/current_level", prefix, self.mqtt_id),
            "brightness_command_topic": format!("{}/light/{}/set_level", prefix, self.mqtt_id),
            "command_topic": format!("{}/light/{}/set_levelCmd", prefix, self.mqtt_id),
            "state_topic": format!("{}/light/{}/current_level", prefix, self.mqtt_id),
            "json_attributes_topic": format!("{}/light/{}/attributes", prefix, self.mqtt_id),
            "payload_off": "OFF",
            "payload_on": "ON",
            "on_command_type": "brightness",
            "retain": "false",
            "state_value_template": "{{ 'ON' if value | int(0) > 0 else 'OFF' }}",
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Lumiere",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        if name == "level" {
            if let Some(v) = value.as_u64() {
                self.level = Some(v as u32);
            }
        }
    }
}
