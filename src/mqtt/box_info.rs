use serde::{Deserialize, Serialize};
use serde_json::json;

/// The Tydom gateway itself, exposed as one read-only HA `update` entity —
/// firmware version + whether an update is available (`GET /info`).
///
/// Ported from the reference Python integration (hass-deltadore-tydom-component
/// v0.26, `HATydom`) — not live-tested (this bridge only has one Tydom box to
/// check against, and triggering a real firmware push on a live, armed security
/// gateway to test it is out of the question), so field names are a best-effort
/// port of `HATydom`'s `hasattr(self._device, "mainVersionSW")`-style reads, not a
/// field-verified contract.
///
/// Deliberately read-only: no `command_topic`/`INSTALL` support is wired up here,
/// unlike the Python reference's `async_install` → `update_firmware()`. Scoped down
/// per instruction — sensor only, no write path to the box's own firmware.
///
/// Also deliberately does NOT replicate the reference's `latest_version` property,
/// which always returns the installed version string regardless of
/// `updateAvailable` (see `HATydom.latest_version` in `ha_entities.py`) — that
/// makes the entity a no-op with HA's standard installed≠latest "update available"
/// detection. Instead, `state_json()` appends a marker to `latest_version` when
/// `update_available` is true, so the entity actually reflects the flag Tydom sends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttBoxInfo {
    pub mqtt_id: String,
    pub name: String,
    pub mac: Option<String>,
    pub main_version_sw: Option<String>,
    pub main_version_hw: Option<String>,
    pub main_reference: Option<String>,
    pub update_available: Option<bool>,
}

impl MqttBoxInfo {
    pub fn category(&self) -> &'static str {
        "update"
    }

    /// Parse a `GET /info` response body (a flat object — no `endpoints` wrapper,
    /// unlike device data — see `MessageHandler.parse_msg_info` in the reference,
    /// which passes the whole response body straight through as device attributes).
    pub fn from_info_json(body: &serde_json::Value) -> Self {
        let str_field = |key: &str| body.get(key).and_then(|v| v.as_str()).map(|s| s.to_string());
        Self {
            mqtt_id: "tydom_gateway".to_string(),
            name: "Tydom Gateway".to_string(),
            mac: str_field("mac"),
            main_version_sw: str_field("mainVersionSW"),
            main_version_hw: str_field("mainVersionHW"),
            main_reference: str_field("mainReference"),
            update_available: body.get("updateAvailable").and_then(|v| v.as_bool()),
        }
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": "Tydom Gateway Firmware",
            "unique_id": self.mqtt_id,
            "state_topic": format!("{}/update/{}/state", prefix, self.mqtt_id),
            "device": {
                "manufacturer": "Delta Dore",
                "model": "Tydom Gateway",
                "name": self.name,
                "identifiers": self.mqtt_id,
                "sw_version": self.main_version_sw,
            }
        })
    }

    pub fn state_json(&self) -> serde_json::Value {
        let installed = self.main_version_sw.clone().unwrap_or_else(|| "unknown".to_string());
        let latest = if self.update_available == Some(true) {
            format!("{} (mise à jour disponible)", installed)
        } else {
            installed.clone()
        };
        json!({
            "installed_version": installed,
            "latest_version": latest,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_known_fields_from_info_body() {
        let body = json!({
            "mac": "AA:BB:CC:DD:EE:FF",
            "mainVersionSW": "1.2.3",
            "mainVersionHW": "4",
            "mainReference": "TYDOM-2.0",
            "updateAvailable": false,
        });
        let info = MqttBoxInfo::from_info_json(&body);
        assert_eq!(info.mac.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(info.main_version_sw.as_deref(), Some("1.2.3"));
        assert_eq!(info.update_available, Some(false));
    }

    #[test]
    fn missing_fields_yield_none_not_panic() {
        let info = MqttBoxInfo::from_info_json(&json!({}));
        assert!(info.mac.is_none());
        assert!(info.main_version_sw.is_none());
        assert!(info.update_available.is_none());
    }

    #[test]
    fn state_json_marks_update_available_distinctly_from_installed() {
        let mut info = MqttBoxInfo::from_info_json(&json!({"mainVersionSW": "1.0", "updateAvailable": true}));
        let state = info.state_json();
        assert_ne!(state["installed_version"], state["latest_version"]);

        info.update_available = Some(false);
        let state2 = info.state_json();
        assert_eq!(state2["installed_version"], state2["latest_version"]);
    }
}
