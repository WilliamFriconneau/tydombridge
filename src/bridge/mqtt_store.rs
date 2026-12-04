use crate::bridge::DeviceEvent;
use crate::mqtt::types::MqttDevice;
use log::{debug, info, warn};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::{broadcast, RwLock};

/// Unique identifier for device: device_id + "_" + endpoint_id (tydom2mqtt format)
/// Example: "1000000003_0" for device 1000000003 endpoint 0
pub type UniqueId = String;

/// MQTT-based DeviceStore - stores devices in tydom2mqtt format
#[derive(Clone)]
pub struct MqttStore {
    /// Storage: unique_id (endpoint_device) → MqttDevice
    devices: Arc<RwLock<HashMap<UniqueId, MqttDevice>>>,
    /// Event channel for real-time device update notifications.
    events_tx: Arc<RwLock<Option<broadcast::Sender<DeviceEvent>>>>,
}

impl MqttStore {
    pub fn new() -> Self {
        Self {
            devices: Arc::new(RwLock::new(HashMap::new())),
            events_tx: Arc::new(RwLock::new(None)),
        }
    }

    /// Set the event channel for real-time device update notifications.
    pub async fn set_events_tx(&self, tx: broadcast::Sender<DeviceEvent>) {
        let mut events = self.events_tx.write().await;
        *events = Some(tx);
    }

    /// Helper to send events
    async fn send_event(&self, event: DeviceEvent) {
        let events = self.events_tx.read().await;
        if let Some(tx) = &*events {
            let _ = tx.send(event);
        }
    }

    /// Store or update a device
    pub async fn store(&self, unique_id: UniqueId, device: MqttDevice) {
        let mut store = self.devices.write().await;
        let device_id = device.device_id();
        let endpoint_id = device.endpoint_id();
        let name = device.name().to_string();

        store.insert(unique_id.clone(), device);
        info!("MqttStore: stored {} (unique_id={}, device={}, endpoint={})", name, unique_id, device_id, endpoint_id);
    }

    /// Notify a full refresh (call after a batch of store() calls)
    pub async fn notify_full_refresh(&self) {
        self.send_event(DeviceEvent::FullRefresh).await;
    }

    /// Get a device by unique_id
    pub async fn get(&self, unique_id: &str) -> Option<MqttDevice> {
        let store = self.devices.read().await;
        store.get(unique_id).cloned()
    }

    /// Get all devices
    pub async fn get_all(&self) -> Vec<MqttDevice> {
        let store = self.devices.read().await;
        store.values().cloned().collect()
    }

    /// Publish all stored devices to MQTT (discovery + state).
    ///
    /// `alarm` is used to derive the zone-aware HA state for alarm devices — without
    /// it, a plain `ha_state()` would collapse armed_night to armed_home on this
    /// reconnect-time republish (retained), briefly misreporting the panel in HA.
    pub async fn publish_all(
        &self,
        publisher: &crate::mqtt::MqttPublisher,
        alarm: &std::sync::Arc<crate::alarm::AlarmWorkarounds>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let store = self.devices.read().await;
        for device in store.values() {
            // First publish discovery config
            if let Err(e) = publisher.publish_discovery(device).await {
                log::warn!("Failed to publish discovery for {}: {}", device.mqtt_id(), e);
            }
            // Zone-aware view for alarm devices (armed_home vs armed_night).
            let view = if let crate::mqtt::MqttDevice::Alarm(ref a) = device {
                Some(alarm.alarm_view(a))
            } else {
                None
            };
            // Then publish current state
            if let Err(e) = publisher.publish_device(device, view.as_ref()).await {
                log::warn!("Failed to republish state for {}: {}", device.mqtt_id(), e);
            }
        }
        Ok(())
    }

    /// Get device by Tydom (device_id, endpoint_id) - builds unique_id
    pub async fn get_by_tydom_ids(&self, device_id: u64, endpoint_id: u64) -> Option<MqttDevice> {
        let unique_id = format!("{}_{}", device_id, endpoint_id);
        self.get(&unique_id).await
    }

    /// Get all alarms
    pub async fn get_alarms(&self) -> Vec<MqttDevice> {
        let store = self.devices.read().await;
        store
            .values()
            .filter(|d| matches!(d, MqttDevice::Alarm(_)))
            .cloned()
            .collect()
    }

    /// Update device from Tydom push data
    pub async fn update_from_tydom_push(
        &self,
        device_id: u64,
        endpoint_id: u64,
        data_name: &str,
        data_value: &serde_json::Value,
    ) -> bool {
        let unique_id = format!("{}_{}", device_id, endpoint_id);
        let mut store = self.devices.write().await;

        // Note: returns true when the device was found (or created), regardless of whether
        // the attribute value actually changed. Callers set needs_publish on this signal.
        let found = if let Some(device) = store.get_mut(&unique_id) {
            device.update_from_tydom(data_name, data_value);
            debug!("MqttStore: updated {} {} = {}", unique_id, data_name, data_value);
            true
        } else {
            // Virtual DeviceStore: Create unknown device on the fly
            let mut attributes = HashMap::new();
            attributes.insert(data_name.to_string(), data_value.clone());

            let device = MqttDevice::Unknown {
                device_id,
                endpoint_id,
                mqtt_id: unique_id.clone(),
                name: format!("Device {}", unique_id),
                attributes,
            };

            store.insert(unique_id.clone(), device);
            warn!("MqttStore: created virtual device {} from push ({}={}) — unknown device or Tydom ID change", unique_id, data_name, data_value);
            true
        };

        if found {
            drop(store);
            self.send_event(DeviceEvent::DeviceUpdated).await;
        }
        found
    }

}

impl Default for MqttStore {
    fn default() -> Self {
        Self::new()
    }
}
