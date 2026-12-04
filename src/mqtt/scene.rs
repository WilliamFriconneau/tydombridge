use serde::{Deserialize, Serialize};
use serde_json::json;

/// A Tydom scenario ("scn") or group, activated by the user from the Tydom app.
/// Fire-and-forget: no state, HA's native MQTT `scene` platform (command_topic
/// only, no state_topic) — matches Tydom's own `PUT /scenarios/{id}` (no body,
/// no confirmation payload to reflect back).
///
/// Ported from the reference Python integration (hass-deltadore-tydom-component
/// v0.26, `TydomScene`/`parse_scenarios_file`) — not live-tested (no scenarios
/// configured on this installation), so treat the exact `/scenarios/file` and
/// `/groups/file` response shape as a best-effort port, not a field-verified
/// contract. Comes from house-level endpoints, not the per-device endpoint loop —
/// there is no `device_id`/`endpoint_id` pair, `scenario_id` is the sole identity.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MqttScene {
    pub scenario_id: u64,
    pub mqtt_id: String,
    pub name: String,
}

impl MqttScene {
    pub fn new(scenario_id: u64, name: String) -> Self {
        Self {
            scenario_id,
            mqtt_id: format!("scene_{}", scenario_id),
            name,
        }
    }

    pub fn category(&self) -> &'static str {
        "scene"
    }

    pub fn discovery_config(&self, prefix: &str) -> serde_json::Value {
        json!({
            "name": self.name,
            "unique_id": self.mqtt_id,
            "command_topic": format!("{}/scene/{}/set", prefix, self.mqtt_id),
            "payload_on": "ON",
            "device": {
                "manufacturer": "Delta Dore",
                "model": "Scénario Tydom",
                "name": self.name,
                "identifiers": self.mqtt_id,
            }
        })
    }
}

/// Parse a `GET /scenarios/file` response body: `{"scn": [{"id": u64, ...}, ...]}`.
/// Names are not in this response (the reference resolves them from a separate
/// `/configs/file`-derived metadata table we don't currently parse for scenarios) —
/// falls back to "Scénario {id}", which is always safe to display, just less
/// friendly than the real Tydom-app-assigned name until that lookup is added.
pub fn parse_scenarios_file(body: &serde_json::Value) -> Vec<MqttScene> {
    body.get("scn")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("id").and_then(|id| id.as_u64()))
                .map(|id| MqttScene::new(id, format!("Scénario {}", id)))
                .collect()
        })
        .unwrap_or_default()
}

/// Parse a `GET /groups/file` response body: `{"groups": [{"id": u64, ...}, ...]}`.
/// Same naming caveat as `parse_scenarios_file`. Groups activate via the same
/// `PUT /scenarios/{id}` call in the reference implementation (a group IS a kind
/// of scenario, id-space shared) — reuse `MqttScene` rather than a parallel type.
pub fn parse_groups_file(body: &serde_json::Value) -> Vec<MqttScene> {
    body.get("groups")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|g| g.get("id").and_then(|id| id.as_u64()))
                .map(|id| MqttScene::new(id, format!("Groupe {}", id)))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scenarios_file_response() {
        let body = serde_json::json!({"scn": [{"id": 42}, {"id": 43}]});
        let scenes = parse_scenarios_file(&body);
        assert_eq!(scenes.len(), 2);
        assert_eq!(scenes[0].scenario_id, 42);
        assert_eq!(scenes[0].mqtt_id, "scene_42");
    }

    #[test]
    fn parses_groups_file_response() {
        let body = serde_json::json!({"groups": [{"id": 7, "devices": []}]});
        let groups = parse_groups_file(&body);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].scenario_id, 7);
    }

    #[test]
    fn missing_or_malformed_arrays_yield_empty_not_panic() {
        assert!(parse_scenarios_file(&serde_json::json!({})).is_empty());
        assert!(parse_scenarios_file(&serde_json::json!({"scn": "not an array"})).is_empty());
        assert!(parse_groups_file(&serde_json::json!(null)).is_empty());
    }

    #[test]
    fn entries_missing_id_are_skipped_not_panicking() {
        let body = serde_json::json!({"scn": [{"no_id": true}, {"id": 5}]});
        let scenes = parse_scenarios_file(&body);
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[0].scenario_id, 5);
    }
}
