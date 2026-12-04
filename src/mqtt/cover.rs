use serde::{Deserialize, Serialize};
use serde_json::json;

fn default_shutter() -> String { "shutter".to_string() }

/// Child sensor from a device attribute (binary or numeric/string)
#[derive(Debug, Clone)]
pub struct ChildSensor {
    /// Attribute name, e.g. "battDefect", "position"
    pub attr_name: String,
    /// "binary_sensor" or "sensor"
    pub category: &'static str,
    /// Value as string: "ON"/"OFF" for binary, numeric/string for sensor
    pub value: String,
}

impl ChildSensor {
    /// Sensor ID format: {attrName}_tydom_{mqtt_id} (like tydom2mqtt)
    pub fn sensor_id(&self, mqtt_id: &str) -> String {
        format!("{}_tydom_{}", self.attr_name, mqtt_id)
    }
}

/// Cover/Shutter device (MQTT format from tydom2mqtt)
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttCover {
    #[serde(rename = "device_id")]
    pub device_id: u64,

    #[serde(rename = "endpoint_id")]
    pub endpoint_id: u64,

    #[serde(rename = "id")]
    pub mqtt_id: String,  // "device_id_endpoint_id"

    #[serde(rename = "cover_name")]
    pub name: String,

    #[serde(rename = "device_type")]
    pub device_type: String,  // "cover"

    /// HA device_class: "shutter" for standard covers, "garage" for gate/garage_door
    #[serde(rename = "ha_device_class", default = "default_shutter")]
    pub ha_device_class: String,

    /// Position in percent (0-100)
    #[serde(rename = "position", skip_serializing_if = "Option::is_none")]
    pub position: Option<u32>,

    /// Tilt/slope position (0-100)
    #[serde(rename = "tilt", skip_serializing_if = "Option::is_none")]
    pub tilt: Option<u32>,

    /// Movement command (UP/DOWN/STOP)
    #[serde(rename = "positionCmd", skip_serializing_if = "Option::is_none")]
    pub position_cmd: Option<String>,

    /// Obstacle detected
    #[serde(rename = "obstacleDefect", skip_serializing_if = "Option::is_none")]
    pub obstacle_defect: Option<bool>,

    /// Thermal defect
    #[serde(rename = "thermicDefect", skip_serializing_if = "Option::is_none")]
    pub thermic_defect: Option<bool>,

    /// Battery defect
    #[serde(rename = "battDefect", skip_serializing_if = "Option::is_none")]
    pub batt_defect: Option<bool>,

    /// Intrusion detected
    #[serde(rename = "intrusion", skip_serializing_if = "Option::is_none")]
    pub intrusion: Option<bool>,

    /// At favorite position
    #[serde(rename = "onFavPos", skip_serializing_if = "Option::is_none")]
    pub on_fav_pos: Option<bool>,
}

impl MqttCover {
    pub fn new(device_id: u64, endpoint_id: u64, name: String) -> Self {
        Self {
            device_id,
            endpoint_id,
            mqtt_id: format!("{}_{}", device_id, endpoint_id),
            name,
            device_type: "cover".to_string(),
            ha_device_class: "shutter".to_string(),
            position: None,
            tilt: None,
            position_cmd: None,
            obstacle_defect: None,
            thermic_defect: None,
            batt_defect: None,
            intrusion: None,
            on_fav_pos: None,
        }
    }

    pub fn with_device_class(mut self, class: &str) -> Self {
        self.ha_device_class = class.to_string();
        self
    }

    pub fn category(&self) -> &'static str {
        "cover"
    }

    /// Returns all child sensors (per-attribute binary/sensor topics)
    /// Matches tydom2mqtt Sensor.py behavior
    pub fn child_sensors(&self) -> Vec<ChildSensor> {
        let mut sensors = Vec::new();
        for (name, val) in [
            ("battDefect", self.batt_defect),
            ("obstacleDefect", self.obstacle_defect),
            ("thermicDefect", self.thermic_defect),
            ("intrusion", self.intrusion),
            ("onFavPos", self.on_fav_pos),
        ] {
            if let Some(b) = val {
                sensors.push(ChildSensor {
                    attr_name: name.to_string(),
                    category: "binary_sensor",
                    value: if b { "ON".to_string() } else { "OFF".to_string() },
                });
            }
        }
        if let Some(pos) = self.position {
            sensors.push(ChildSensor {
                attr_name: "position".to_string(),
                category: "sensor",
                value: pos.to_string(),
            });
        }
        sensors
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": null,
            "unique_id": self.mqtt_id,
            "command_topic": format!("{}/cover/{}/set_positionCmd", prefix, self.mqtt_id),
            "set_position_topic": format!("{}/cover/{}/set_position", prefix, self.mqtt_id),
            "position_topic": format!("{}/cover/{}/current_position", prefix, self.mqtt_id),
            "payload_open": "UP",
            "payload_close": "DOWN",
            "payload_stop": "STOP",
            "retain": "false",
            "device_class": self.ha_device_class,
            "json_attributes_topic": format!("{}/cover/{}/attributes", prefix, self.mqtt_id),
            "device": {
                "manufacturer": "Delta Dore Hack",
                "model": "Volet",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        match name {
            "position" => {
                if let Some(v) = value.as_u64() {
                    self.position = Some(v as u32);
                }
            }
            // gate/garage_door: Tydom uses "level" (0=closed, 100=open) instead of "position"
            "level" => {
                if let Some(v) = value.as_u64() {
                    self.position = Some(v as u32);
                }
            }
            "slope" => {
                if let Some(v) = value.as_u64() {
                    self.tilt = Some(v as u32);
                }
            }
            "positionCmd" => {
                if let Some(s) = value.as_str() {
                    self.position_cmd = Some(s.to_string());
                }
            }
            "obstacleDefect" | "obstacle" => {
                if let Some(b) = value.as_bool() {
                    self.obstacle_defect = Some(b);
                }
            }
            "thermicDefect" => {
                if let Some(b) = value.as_bool() {
                    self.thermic_defect = Some(b);
                }
            }
            "battDefect" => {
                if let Some(b) = value.as_bool() {
                    self.batt_defect = Some(b);
                }
            }
            "intrusion" => {
                if let Some(b) = value.as_bool() {
                    self.intrusion = Some(b);
                }
            }
            "onFavPos" => {
                if let Some(b) = value.as_bool() {
                    self.on_fav_pos = Some(b);
                }
            }
            _ => {}
        }
    }
}
