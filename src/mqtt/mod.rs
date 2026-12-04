//! MQTT module - publishes device states to MQTT broker (tydom2mqtt compatible)
//!
//! Devices are stored in the same format as tydom2mqtt, then published to MQTT
//! and published as Home Assistant MQTT discovery entities.

pub mod alarm;
pub mod binary_sensor;
pub mod box_info;
pub mod cover;
pub mod light;
pub mod lock;
pub mod publisher;
pub mod scene;
pub mod sensor;
pub mod switch;
pub mod thermostat;
pub mod types;
pub mod weather;

pub use publisher::MqttPublisher;
pub use alarm::{AlarmView, MqttAlarm};
pub use binary_sensor::MqttBinarySensor;
pub use box_info::MqttBoxInfo;
pub use cover::{ChildSensor, MqttCover};
pub use light::MqttLight;
pub use lock::MqttLock;
pub use scene::MqttScene;
pub use sensor::MqttSensor;
pub use switch::MqttSwitch;
pub use thermostat::MqttThermostat;
pub use types::MqttDevice;
pub use weather::MqttWeather;
