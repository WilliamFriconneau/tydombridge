//! Error types for TydomBridge
//!
//! Centralised error enum covering all subsystems: Tydom connectivity,
//! configuration parsing, and general I/O.  Each variant carries a
//! human-readable message so callers can log meaningful context.

use thiserror::Error;

/// Convenience alias — every public function in the bridge returns this.
pub type Result<T> = std::result::Result<T, BridgeError>;

#[derive(Error, Debug)]
pub enum BridgeError {
    #[error("Connection error: {0}")]
    Connection(String),

    #[error("Authentication failed: {0}")]
    Authentication(String),

    #[error("WebSocket error: {0}")]
    WebSocket(String),

    #[error("HTTP error: {0}")]
    Http(String),

    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("Timeout")]
    Timeout,

    #[error("Invalid response: {0}")]
    InvalidResponse(String),

    #[error("Configuration error: {0}")]
    Config(String),

    #[error("Request error: {0}")]
    Request(String),
}

// ---------------------------------------------------------------------------
// Conversions from third-party errors — avoids forcing callers to map
// manually each time they use a crate that returns its own error type.
// ---------------------------------------------------------------------------

impl From<http::Error> for BridgeError {
    fn from(err: http::Error) -> Self {
        BridgeError::Request(err.to_string())
    }
}

impl From<tokio_tungstenite::tungstenite::Error> for BridgeError {
    fn from(err: tokio_tungstenite::tungstenite::Error) -> Self {
        BridgeError::WebSocket(err.to_string())
    }
}

impl From<Box<dyn std::error::Error>> for BridgeError {
    fn from(err: Box<dyn std::error::Error>) -> Self {
        BridgeError::Config(err.to_string())
    }
}

impl From<&str> for BridgeError {
    fn from(err: &str) -> Self {
        BridgeError::Config(err.to_string())
    }
}

impl From<serde_json::Error> for BridgeError {
    fn from(err: serde_json::Error) -> Self {
        BridgeError::InvalidResponse(err.to_string())
    }
}

