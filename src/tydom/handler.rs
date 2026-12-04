//! Tydom message handler - ported from tydom2mqtt MessageHandler.py
//!
//! This module processes Tydom WebSocket messages in a reliable, sequential manner.
//! Key principles:
//! - unique_id = device_id + "_" + endpoint_id (device FIRST, same as tydom2mqtt)
//! - Only process data with validity == "upToDate"
//! - No optimistic updates - state reflects confirmed Tydom reality
//! - Sequential processing to avoid race conditions

use crate::bridge::MatterDeviceType;
use log::{debug, info, warn};
use serde_json::Value;
use std::collections::HashMap;

/// Unique identifier for a device endpoint: device_id + "_" + endpoint_id
/// Example: "1000000003_0" means device 1000000003, endpoint 0
pub type UniqueId = String;

/// Metadata about a device endpoint
#[derive(Debug, Clone)]
pub struct EndpointMetadata {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub unique_id: UniqueId,
    pub name: String,
    pub device_type: MatterDeviceType,
    /// Raw Tydom `last_usage` string, preserved for debug/alerting on unknown types
    pub last_usage: String,
}

/// Tydom message handler
pub struct MessageHandler {
    /// Device metadata storage: unique_id -> metadata
    pub device_metadata: HashMap<UniqueId, EndpointMetadata>,
}

impl MessageHandler {
    pub fn new() -> Self {
        Self {
            device_metadata: HashMap::new(),
        }
    }

    /// Parse GET /devices response and populate device metadata
    /// Corresponds to parse_devices_config() in tydom2mqtt
    pub fn parse_devices_config(&mut self, parsed: &Value) {
        if let Some(devices) = parsed.as_array() {
            for device in devices {
                if let Some(dev_id) = device.get("id").and_then(|v| v.as_u64()) {
                    // Store metadata for each endpoint
                    if let Some(endpoints) = device.get("endpoints").and_then(|e| e.as_array()) {
                        for endpoint in endpoints {
                            if let Some(ep_id) = endpoint.get("id").and_then(|v| v.as_u64()) {
                                let unique_id = format!("{}_{}", dev_id, ep_id);

                                // Determine device type from last_usage
                                let raw_usage = device.get("last_usage")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                let matter_type = Self::infer_device_type(&raw_usage);

                                // Get name
                                let name = device.get("name")
                                    .or_else(|| device.get("customName"))
                                    .or_else(|| device.get("label"))
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Unknown")
                                    .to_string();

                                let metadata = EndpointMetadata {
                                    device_id: dev_id,
                                    endpoint_id: ep_id,
                                    unique_id: unique_id.clone(),
                                    name: name.clone(),
                                    device_type: matter_type,
                                    last_usage: raw_usage,
                                };

                                debug!("Parsed device: {} (unique_id={}, type={:?})", name, unique_id, matter_type);
                                self.device_metadata.insert(unique_id, metadata);
                            }
                        }
                    }
                }
            }
        }
    }

    /// Parse GET /configs/file response and populate device metadata.
    /// This is the correct source for last_usage (device type) and names.
    /// Format: { "endpoints": [{ "id_device": u64, "id_endpoint": u64, "name": str, "last_usage": str }] }
    pub fn parse_config_file(&mut self, parsed: &Value) {
        let endpoints = match parsed.get("endpoints").and_then(|e| e.as_array()) {
            Some(e) => e,
            None => {
                warn!("parse_config_file: no 'endpoints' array in /configs/file response");
                return;
            }
        };

        for endpoint in endpoints {
            let dev_id = match endpoint.get("id_device").and_then(|v| v.as_u64()) {
                Some(id) => id,
                None => continue,
            };
            let ep_id = match endpoint.get("id_endpoint").and_then(|v| v.as_u64()) {
                Some(id) => id,
                None => continue,
            };

            // tydom2mqtt format: device_id first
            let unique_id = format!("{}_{}", dev_id, ep_id);

            let last_usage = endpoint.get("last_usage")
                .and_then(|v| v.as_str())
                .unwrap_or("");

            let matter_type = Self::infer_device_type(last_usage);

            let name = endpoint.get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Unknown")
                .to_string();

            let metadata = EndpointMetadata {
                device_id: dev_id,
                endpoint_id: ep_id,
                unique_id: unique_id.clone(),
                name: name.clone(),
                device_type: matter_type,
                last_usage: last_usage.to_string(),
            };

            debug!("Config file: {} (unique_id={}, usage={}, type={:?})", name, unique_id, last_usage, matter_type);
            self.device_metadata.insert(unique_id, metadata);
        }
        info!("parse_config_file: loaded {} device endpoints", self.device_metadata.len());
    }

    /// Process endpoint data from Tydom
    /// Corresponds to parse_endpoint_data() in tydom2mqtt
    pub fn process_endpoint_data(
        &self,
        endpoint: &Value,
        device_id: u64,
    ) -> Vec<(UniqueId, String, Value)> {
        let mut updates = Vec::new();

        // Extract endpoint_id
        let endpoint_id = match endpoint.get("id").and_then(|v| v.as_u64()) {
            Some(id) => id,
            None => {
                warn!("Missing endpoint_id in data for device {}", device_id);
                return updates;
            }
        };

        // Skip if error
        if let Some(error) = endpoint.get("error").and_then(|v| v.as_i64()) {
            if error != 0 {
                debug!("Endpoint {}:{} has error={}, skipping", device_id, endpoint_id, error);
                return updates;
            }
        }

        // Build unique_id: device_id + "_" + endpoint_id (tydom2mqtt format)
        let unique_id = format!("{}_{}", device_id, endpoint_id);

        // Get metadata
        let metadata = match self.device_metadata.get(&unique_id) {
            Some(m) => m,
            None => {
                // Fallback: create temporary metadata
                debug!("No metadata for {}, creating temporary", unique_id);
                return updates;
            }
        };

        // Process data points if endpoint has data
        if let Some(data) = endpoint.get("data").and_then(|d| d.as_array()) {
            for elem in data {
                if let (Some(name), Some(value), Some(validity)) = (
                    elem.get("name").and_then(|v| v.as_str()),
                    elem.get("value"),
                    elem.get("validity").and_then(|v| v.as_str()),
                ) {
                    // Only process upToDate data (no optimistic updates!)
                    if validity == "upToDate" {
                        // Check if this data point is relevant for this device type
                        if Self::is_relevant_data_point(name, &metadata.device_type) {
                            debug!("Update: {} {} = {}", unique_id, name, value);
                            updates.push((unique_id.clone(), name.to_string(), value.clone()));
                        }
                    }
                }
            }
        }

        updates
    }

    /// Determine if a data point is relevant for a given device type
    /// Based on the keyword lists in tydom2mqtt MessageHandler.py
    fn is_relevant_data_point(name: &str, device_type: &MatterDeviceType) -> bool {
        match device_type {
            MatterDeviceType::WindowCovering => {
                matches!(name,
                    "position" | "slope" | "onFavPos" | "thermicDefect" |
                    "obstacleDefect" | "intrusion" | "battDefect"
                )
            }
            MatterDeviceType::AlarmPanel => true, // All alarm data is relevant
            MatterDeviceType::OnOffLight | MatterDeviceType::DimmableLight => {
                matches!(name,
                    "level" | "onFavPos" | "thermicDefect" | "battDefect" |
                    "loadDefect" | "cmdDefect" | "onPresenceDetected" | "onDusk"
                )
            }
            MatterDeviceType::Thermostat => {
                matches!(name,
                    "thermicLevel" | "temperature" | "setpoint" | "hvacMode" |
                    "authorization" | "delayThermicLevel"
                )
            }
            _ => true, // Accept all data for unknown types
        }
    }

    /// Infer device type from Tydom "last_usage" field
    fn infer_device_type(usage: &str) -> MatterDeviceType {
        match usage {
            "shutter" | "awning" | "klineShutter" | "pergola" => MatterDeviceType::WindowCovering,
            // gate/garage_door: TYXIA 4620-style toggle actuator (not a cover with position)
            "gate" | "garage_door" => MatterDeviceType::GarageDoor,
            "light" | "dimlight" | "scenefader" | "pilotwire" | "others" => MatterDeviceType::DimmableLight,
            "onoff" => MatterDeviceType::OnOffLight,
            "alarm" => MatterDeviceType::AlarmPanel,
            "door" => MatterDeviceType::DoorLock,
            // belmDoor = MDO door contact sensor; window* = window contact sensor
            "belmDoor" | "window" | "windowFrench" | "windowSliding" => MatterDeviceType::ContactSensor,
            "thermostat" | "heating" | "hvac" | "boiler" => MatterDeviceType::Thermostat,
            // plug/outlet: Easy Plug — plugCmd ON/OFF + optional energyInstantTotElecP
            "plug" | "outlet" | "socket" => MatterDeviceType::OnOffPluginUnit,
            "smoke" => MatterDeviceType::SmokeDetector,
            "weather" => MatterDeviceType::WeatherStation,
            _ => MatterDeviceType::Unknown,
        }
    }

    /// Get device type from unique_id
    pub fn get_device_type(&self, unique_id: &str) -> MatterDeviceType {
        self.device_metadata
            .get(unique_id)
            .map(|m| m.device_type)
            .unwrap_or(MatterDeviceType::Unknown)
    }

    /// Get device name from unique_id
    pub fn get_device_name(&self, unique_id: &str) -> String {
        self.device_metadata
            .get(unique_id)
            .map(|m| m.name.clone())
            .unwrap_or_else(|| "Unknown".to_string())
    }

    /// Get endpoint_id from unique_id
    pub fn get_endpoint_id(&self, unique_id: &str) -> u64 {
        self.device_metadata
            .get(unique_id)
            .map(|m| m.endpoint_id)
            .unwrap_or(0)
    }

    /// Get device_id from unique_id
    pub fn get_device_id(&self, unique_id: &str) -> u64 {
        self.device_metadata
            .get(unique_id)
            .map(|m| m.device_id)
            .unwrap_or(0)
    }
}

impl Default for MessageHandler {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn test_unique_id_format_device_first() {
        let mut handler = MessageHandler::new();
        let json = json!([{
            "id": 1000000003u64,
            "last_usage": "shutter",
            "name": "Volet Test",
            "endpoints": [{"id": 0}]
        }]);
        handler.parse_devices_config(&json);
        // tydom2mqtt format: device_id first
        assert!(handler.device_metadata.contains_key("1000000003_0"),
            "Key should be device_id_endpoint_id: got keys: {:?}",
            handler.device_metadata.keys().collect::<Vec<_>>());
        let meta = handler.device_metadata.get("1000000003_0").unwrap();
        assert!(matches!(meta.device_type, crate::bridge::MatterDeviceType::WindowCovering));
    }

    #[test]
    fn test_parse_config_file() {
        let mut handler = MessageHandler::new();
        let json = serde_json::json!({
            "endpoints": [
                {
                    "id_device": 1000000003u64,
                    "id_endpoint": 0u64,
                    "name": "Volet 1",
                    "last_usage": "shutter"
                },
                {
                    "id_device": 999000001u64,
                    "id_endpoint": 0u64,
                    "name": "Alarme Maison",
                    "last_usage": "alarm"
                }
            ]
        });
        handler.parse_config_file(&json);

        assert_eq!(handler.device_metadata.len(), 2);

        let cover = handler.device_metadata.get("1000000003_0").expect("cover not found");
        assert!(matches!(cover.device_type, crate::bridge::MatterDeviceType::WindowCovering));
        assert_eq!(cover.name, "Volet 1");

        let alarm = handler.device_metadata.get("999000001_0").expect("alarm not found");
        assert!(matches!(alarm.device_type, crate::bridge::MatterDeviceType::AlarmPanel));
    }

    #[test]
    fn test_unique_id_does_not_use_endpoint_first() {
        let mut handler = MessageHandler::new();
        let json = json!([{
            "id": 1000000003u64,
            "last_usage": "shutter",
            "name": "Volet Test",
            "endpoints": [{"id": 0}]
        }]);
        handler.parse_devices_config(&json);
        // Old wrong format should NOT exist
        assert!(!handler.device_metadata.contains_key("0_1000000003"),
            "endpoint_first format should not exist, found wrong key");
    }
}
