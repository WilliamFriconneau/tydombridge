//! Raw Tydom types — structures matching the Tydom API responses.
//!
//! These are the "wire" types returned by the Tydom gateway.  The bridge
//! converts them into Matter-typed `BridgeDevice`s before any further
//! processing.

use serde::Serialize;

/// A single data point in a Tydom endpoint response.
#[derive(Debug, Clone, Serialize)]
pub struct DataPoint {
    pub name: String,
    pub validity: String,
    pub value: serde_json::Value,
}

/// An endpoint inside a Tydom device (most devices have one, id=0).
#[derive(Debug, Clone, Serialize)]
pub struct EndpointInfo {
    pub id: u64,
    pub error: i32,
    pub data: Vec<DataPoint>,
}

/// A device as returned by Tydom's `/devices/data` API.
#[derive(Debug, Clone, Serialize)]
pub struct DeviceInfo {
    pub id: u64,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoints: Option<Vec<EndpointInfo>>,
}

/// HTTP-level response from Tydom (after WebSocket/HTTP parsing).
#[derive(Debug, Clone, Serialize)]
pub struct TydomResponse {
    pub status: u16,
    pub body: Option<serde_json::Value>,
}

impl TydomResponse {
    pub fn is_success(&self) -> bool {
        self.status >= 200 && self.status < 300
    }
}

/// Parsed HTTP message from the Tydom WebSocket connection.
#[derive(Debug, Clone)]
pub struct TydomMessage {
    pub status: u16,
    pub headers: std::collections::HashMap<String, String>,
    pub body: String,
    pub transac_id: Option<String>,
}
