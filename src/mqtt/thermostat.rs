use serde::{Deserialize, Serialize};
use serde_json::json;

/// Thermostat / climate control
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttThermostat {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub mqtt_id: String,
    pub name: String,
    pub current_temperature: Option<f64>,
    pub target_temperature: Option<f64>,
    /// Mapped to HA mode: "heat" | "off" | "auto"
    pub hvac_mode: Option<String>,
    /// Tydom thermicLevel: ECO, COMFORT, MODERATO, MEDIO, ANTI_FROST, STOP
    pub thermic_level: Option<String>,
}

impl MqttThermostat {
    pub fn new(device_id: u64, endpoint_id: u64, name: String) -> Self {
        Self {
            device_id, endpoint_id,
            mqtt_id: format!("{}_{}", device_id, endpoint_id),
            name,
            current_temperature: None,
            target_temperature: None,
            hvac_mode: None,
            thermic_level: None,
        }
    }

    pub fn category(&self) -> &'static str { "climate" }

    pub fn ha_mode(&self) -> &str {
        match self.hvac_mode.as_deref() {
            Some("STOP") => "off",
            Some("ANTI_FROST") => "auto",
            _ => "heat",
        }
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        match name {
            "setpoint" | "shTargetTemperature" => {
                self.target_temperature = value.as_f64()
                    .or_else(|| value.as_str().and_then(|s| s.parse().ok()));
            }
            "temperature" | "shExternalTemperature" => {
                self.current_temperature = value.as_f64()
                    .or_else(|| value.as_str().and_then(|s| s.parse().ok()));
            }
            "hvacMode" => { self.hvac_mode = value.as_str().map(|s| s.to_uppercase()); }
            "thermicLevel" => { self.thermic_level = value.as_str().map(|s| s.to_uppercase()); }
            _ => {}
        }
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        let base = format!("{}/climate/{}", prefix, self.mqtt_id);
        json!({
            "name": null,
            "unique_id": self.mqtt_id,
            "current_temperature_topic": format!("{}/current_temperature", base),
            "temperature_state_topic": format!("{}/target_temperature", base),
            "temperature_command_topic": format!("{}/set_temperature", base),
            "mode_state_topic": format!("{}/mode", base),
            "mode_command_topic": format!("{}/set_mode", base),
            "preset_mode_state_topic": format!("{}/preset_mode", base),
            "preset_mode_command_topic": format!("{}/set_preset_mode", base),
            "modes": ["off", "heat", "auto"],
            "preset_modes": ["ECO", "COMFORT", "MODERATO", "MEDIO", "ANTI_FROST"],
            "min_temp": 8.0, "max_temp": 30.0, "temp_step": 0.5,
            "temperature_unit": "C",
            "retain": false,
            "device": { "manufacturer": "Delta Dore", "model": "Thermostat", "name": self.name, "identifiers": self.mqtt_id }
        })
    }
}
