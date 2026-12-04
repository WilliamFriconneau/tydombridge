use serde::{Deserialize, Serialize};
use serde_json::json;

/// Generic numeric sensor (TemperatureSensor, HumiditySensor)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttSensor {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub mqtt_id: String,
    pub name: String,
    pub device_class: String,  // "temperature", "humidity"
    pub unit: String,          // "°C", "%"
    pub attr_name: String,
    pub value: Option<f64>,
}

impl MqttSensor {
    pub fn new(device_id: u64, endpoint_id: u64, name: String, device_class: &str, unit: &str, attr_name: &str) -> Self {
        Self {
            device_id, endpoint_id,
            mqtt_id: format!("{}_{}", device_id, endpoint_id),
            name,
            device_class: device_class.to_string(),
            unit: unit.to_string(),
            attr_name: attr_name.to_string(),
            value: None,
        }
    }

    pub fn category(&self) -> &'static str { "sensor" }

    pub fn state_str(&self) -> String {
        self.value.map(|v| format!("{:.1}", v)).unwrap_or_default()
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        if name == self.attr_name {
            self.value = value.as_f64()
                .or_else(|| value.as_str().and_then(|s| s.parse().ok()));
        }
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": null,
            "unique_id": self.mqtt_id,
            "device_class": self.device_class,
            "unit_of_measurement": self.unit,
            "state_topic": format!("{}/sensor/{}/state", prefix, self.mqtt_id),
            "device": { "manufacturer": "Delta Dore", "model": "Sensor", "name": self.name, "identifiers": self.mqtt_id }
        })
    }
}
