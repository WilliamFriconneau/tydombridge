use serde::{Deserialize, Serialize};
use serde_json::json;

/// Tydom weather station (`usage="weather"`) — a physical device distinct from the
/// alarm panel's own `outTemperature` reading. Read-only, no commands.
///
/// Ported from the reference Python integration (hass-deltadore-tydom-component
/// v0.26, `ha_entities.py` `HaWeather`) — not live-tested against real hardware
/// (no such device on this installation), so treat the exact attribute set as a
/// best-effort port rather than a field-verified contract. The two attributes below
/// (`outTemperature`, `weather`) are the only ones the reference actually reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttWeather {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub mqtt_id: String,
    pub name: String,
    /// °C, from the `outTemperature` attribute.
    pub temperature: Option<f64>,
    /// Raw Tydom condition string (e.g. "DAY_CLEAR_SKY", "NIGHT_RAIN"), from the
    /// `weather` attribute — mapped to a HA weather `condition` value at publish time.
    pub condition_raw: Option<String>,
}

impl MqttWeather {
    pub fn new(device_id: u64, endpoint_id: u64, name: String) -> Self {
        Self {
            device_id,
            endpoint_id,
            mqtt_id: format!("{}_{}", device_id, endpoint_id),
            name,
            temperature: None,
            condition_raw: None,
        }
    }

    pub fn category(&self) -> &'static str {
        "weather"
    }

    /// Map Tydom's raw condition string to a HA `weather.condition` value.
    /// Table from the reference integration (ha_entities.py `HaWeather`) — Tydom's
    /// day/night variants collapse to the same HA condition (HA infers day/night
    /// from the sun, it doesn't take it as an explicit condition value).
    pub fn ha_condition(&self) -> &'static str {
        match self.condition_raw.as_deref() {
            Some("DAY_CLEAR_SKY") | Some("NIGHT_CLEAR_SKY") => "sunny",
            Some("DAY_FEW_CLOUDS") | Some("NIGHT_FEW_CLOUDS") => "partlycloudy",
            Some("DAY_CLOUDY") | Some("NIGHT_CLOUDY") => "cloudy",
            Some("DAY_VERY_CLOUDY") | Some("NIGHT_VERY_CLOUDY") => "cloudy",
            Some("DAY_RAIN") | Some("NIGHT_RAIN") => "rainy",
            Some("DAY_SNOW") | Some("NIGHT_SNOW") => "snowy",
            Some("DAY_STORM") | Some("NIGHT_STORM") => "lightning",
            Some("DAY_FOG") | Some("NIGHT_FOG") => "fog",
            Some("DAY_WINDY") | Some("NIGHT_WINDY") => "windy",
            _ => "sunny", // Tydom-unknown or not-yet-received — HA requires a value.
        }
    }

    pub fn update_from_tydom(&mut self, name: &str, value: &serde_json::Value) {
        match name {
            "outTemperature" => {
                self.temperature = value.as_f64().or_else(|| value.as_str().and_then(|s| s.parse().ok()));
            }
            "weather" => {
                self.condition_raw = value.as_str().map(|s| s.to_string());
            }
            _ => {}
        }
    }

    pub fn state_json(&self) -> serde_json::Value {
        json!({
            "condition": self.ha_condition(),
            "temperature": self.temperature,
        })
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        let state_topic = format!("{}/weather/{}/state", prefix, self.mqtt_id);
        json!({
            "name": self.name,
            "unique_id": self.mqtt_id,
            "state_topic": state_topic,
            "condition_template": "{{ value_json.condition }}",
            "temperature_template": "{{ value_json.temperature }}",
            "temperature_unit": "°C",
            "device": {
                "manufacturer": "Delta Dore",
                "model": "Station météo Tydom",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_night_variants_map_to_same_condition() {
        let mut w = MqttWeather::new(1, 1, "Test".into());
        w.condition_raw = Some("DAY_RAIN".to_string());
        assert_eq!(w.ha_condition(), "rainy");
        w.condition_raw = Some("NIGHT_RAIN".to_string());
        assert_eq!(w.ha_condition(), "rainy");
    }

    #[test]
    fn unknown_condition_falls_back_to_sunny_not_missing() {
        // HA's weather entity requires a non-null condition; never leave it unset.
        let mut w = MqttWeather::new(1, 1, "Test".into());
        assert_eq!(w.ha_condition(), "sunny");
        w.condition_raw = Some("SOME_FUTURE_TYDOM_VALUE".to_string());
        assert_eq!(w.ha_condition(), "sunny");
    }

    #[test]
    fn update_from_tydom_only_accepts_known_attrs() {
        let mut w = MqttWeather::new(1, 1, "Test".into());
        w.update_from_tydom("outTemperature", &serde_json::json!(21.5));
        assert_eq!(w.temperature, Some(21.5));
        w.update_from_tydom("weather", &serde_json::json!("DAY_CLOUDY"));
        assert_eq!(w.condition_raw.as_deref(), Some("DAY_CLOUDY"));
        w.update_from_tydom("unrelatedAttr", &serde_json::json!(1));
        assert_eq!(w.temperature, Some(21.5), "unrelated attr must not clear existing state");
    }
}
