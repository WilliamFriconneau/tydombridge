//! Tydom WebSocket client — single-connection, transac-id routed.
//!
//! One WebSocket connection handles both request/response and push notifications:
//! - Outgoing: HTTP-over-WebSocket messages, each tagged with a unique Transac-Id.
//! - Incoming (message pump): responses routed by Transac-Id to waiting callers;
//!   unmatched PUT messages forwarded to the push callback.
//!
//! `POST /refresh/all` is used as a keepalive (not WS Ping): it keeps the
//! connection alive AND causes Tydom to push fresh device state.

use crate::activity_log::{ActivityEntry, ActivityLog, now};
use crate::bridge::config::TydomClientConfig;
use crate::bridge::error::{BridgeError, Result};
use crate::tydom::types::{DataPoint, DeviceInfo, EndpointInfo, TydomMessage, TydomResponse};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};
use futures_util::{SinkExt, StreamExt};
use futures_util::stream::SplitSink;
use log::{debug, info, warn, trace};
use md5::{Md5, Digest as _};
use rand::Rng;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio_tungstenite::tungstenite::{handshake::client::generate_key, Message};
use tokio::sync::{Mutex, oneshot};

use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

pub type WebSocketStream = tokio_tungstenite::WebSocketStream<
    tokio_openssl::SslStream<tokio::net::TcpStream>
>;

type WsSender = SplitSink<WebSocketStream, Message>;

/// RAII-owned live connection: the write-side sender and its background pump task.
/// A `TydomConnection` exists if and only if both are alive — there is no
/// `Option<WsSender>` separate from an `Option<JoinHandle>` to accidentally get out
/// of sync (the exact shape of the leak fixed in v1.0.195: a pump left running with
/// no live sender, blocked forever on `reader.next()` for a half-open TCP).
///
/// Construction (`connect`) delegates entirely to `TydomApi::create_connection` — the
/// TLS/digest-auth/WebSocket-upgrade dance itself is untouched, byte-for-byte, by this
/// type. This wraps *lifecycle*, not *protocol*.
///
/// Two ways to end one: `shutdown()` (async, graceful — sends a WS Close frame,
/// matching what today's `disconnect()` does) or drop it (sync — aborts the pump,
/// lets the socket fd close implicitly with no Close frame, matching what today's
/// reconnect path does when it silently replaces the previous connection). `Drop`
/// always aborts the pump regardless of which path was used — a safety net for any
/// exit that never called `shutdown()` (e.g. an error path).
struct TydomConnection {
    sender: WsSender,
    pump_handle: tokio::task::JoinHandle<()>,
}

impl TydomConnection {
    async fn connect<F, Fut>(
        api: &TydomApi,
        pending: Arc<Mutex<HashMap<String, oneshot::Sender<TydomMessage>>>>,
        push_callback: Arc<F>,
    ) -> Result<Self>
    where
        F: Fn(u64, u64, Vec<(String, serde_json::Value)>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let ws = api.create_connection().await?;
        let (sender, reader) = ws.split();
        let pump_handle = tokio::spawn(message_pump(reader, pending, api.is_remote, push_callback));
        Ok(Self { sender, pump_handle })
    }

    /// Graceful shutdown: best-effort WS Close frame, then abort the pump. Matches
    /// today's `disconnect()` exactly. Consumes `self` — the `Drop` below still runs
    /// afterward (aborting an already-aborted handle is a documented no-op).
    async fn shutdown(mut self) {
        let _ = self.sender.close().await;
        self.pump_handle.abort();
    }
}

impl Drop for TydomConnection {
    fn drop(&mut self) {
        // Guarantees the pump can never outlive its sender, even on a path that
        // never called `shutdown()` — e.g. today's reconnect, which silently
        // replaces the previous connection with no graceful Close frame.
        self.pump_handle.abort();
    }
}

/// Low-level Tydom WebSocket/HTTP client.
///
/// Manages a single TLS+WebSocket connection via a `TydomConnection` (write-side
/// sender + its background pump task, owned together — see that type's doc).
///
/// Request/response correlation uses `Transac-Id` headers.  Push notifications
/// (Tydom-initiated PUT /devices/.../data) are delivered via callback.
pub struct TydomApi {
    config: TydomClientConfig,
    request_counter: AtomicU64,
    is_remote: bool,
    connection: Arc<Mutex<Option<TydomConnection>>>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<TydomMessage>>>>,
    activity_log: Arc<ActivityLog>,
    connected_since: Arc<Mutex<Option<SystemTime>>>,
}

impl TydomApi {
    pub fn new(config: TydomClientConfig, activity_log: Arc<ActivityLog>) -> Self {
        let is_remote = config.host.contains("tydom.com");
        Self {
            config,
            request_counter: AtomicU64::new(0),
            is_remote,
            connection: Arc::new(Mutex::new(None)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            activity_log,
            connected_since: Arc::new(Mutex::new(None)),
        }
    }

    pub fn config(&self) -> &TydomClientConfig {
        &self.config
    }

    /// Get Tydom connection uptime in seconds
    pub async fn tydom_uptime_secs(&self) -> Option<u64> {
        self.connected_since.lock().await.and_then(|t| {
            t.elapsed().ok().map(|d| d.as_secs())
        })
    }

    /// Get the timestamp when Tydom connected
    pub async fn connected_since(&self) -> Option<i64> {
        self.connected_since.lock().await.and_then(|t| {
            t.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs() as i64)
        })
    }

    // -----------------------------------------------------------------------
    // Connection management
    // -----------------------------------------------------------------------

    /// Connect to the Tydom gateway and start the background message pump.
    ///
    /// The pump routes incoming messages:
    /// - HTTP responses with a matching Transac-Id → forwarded to waiting `request()` callers.
    /// - PUT push notifications → delivered to `push_callback`.
    ///
    /// Any previous connection is replaced with no graceful Close frame — matching
    /// the pre-Phase-6 behavior exactly (only the explicit `disconnect()` below was
    /// ever graceful). `TydomConnection::drop` still guarantees the old pump is
    /// aborted, closing the "sender gone/replaced but pump still running" gap that
    /// existed before (the same leak class v1.0.195 fixed for the idle-pump case).
    pub async fn connect<F, Fut>(&self, push_callback: Arc<F>) -> Result<()>
    where
        F: Fn(u64, u64, Vec<(String, serde_json::Value)>) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = ()> + Send + 'static,
    {
        let new_conn = TydomConnection::connect(self, self.pending.clone(), push_callback).await?;

        // Replacing the guard's contents drops the old `TydomConnection` (if any)
        // right here — its `Drop` aborts the old pump synchronously, same effect as
        // today's explicit `if let Some(h) = guard.take() { h.abort(); }`.
        *self.connection.lock().await = Some(new_conn);

        *self.connected_since.lock().await = Some(SystemTime::now());

        self.activity_log.push(ActivityEntry::ConnectionEvent {
            timestamp: now(),
            service: "tydom".to_string(),
            event: if self.is_remote { "cloud_connected" } else { "local_connected" }.to_string(),
        }).await;

        Ok(())
    }

    /// Gracefully close the connection (WS Close frame, then abort the pump) and
    /// clear all pending requests.
    pub async fn disconnect(&self) {
        let old = self.connection.lock().await.take();
        if let Some(conn) = old {
            conn.shutdown().await;
        }
        self.pending.lock().await.clear();
    }

    // -----------------------------------------------------------------------
    // High-level API
    // -----------------------------------------------------------------------

    /// Fetch all devices with their current data.
    pub async fn get_devices(&self) -> Result<Vec<DeviceInfo>> {
        let response = self.get("/devices/data").await?;
        if let Some(body) = response.body {
            self.parse_devices_json(body)
        } else {
            Ok(Vec::new())
        }
    }

    /// Fetch raw device JSON for MessageHandler parsing.
    /// Returns the unparsed JSON from /devices/data endpoint.
    pub async fn get_devices_raw_json(&self) -> Result<serde_json::Value> {
        let response = self.get("/devices/data").await?;
        Ok(response.body.unwrap_or_else(|| serde_json::json!([])))
    }

    /// Query the alarm label cdata (read-only).
    /// Returns zone names (nameCustom/nameStd) and product list (sensors).
    /// Used at startup to populate zone names for HA entity naming.
    pub async fn get_alarm_label(
        &self,
        device_id: u64,
        endpoint_id: u64,
    ) -> Result<serde_json::Value> {
        let url = format!(
            "/devices/{}/endpoints/{}/cdata?name=label",
            device_id, endpoint_id
        );
        let response = self.get(&url).await?;
        Ok(Self::extract_cdata_values_first(&response.body))
    }

    /// Query the alarm event history (`histo` cdata, read-only).
    /// Carries richer per-event context than the real-time `cdata:eventAlarm` push
    /// (exact date, access code used, triggering product) — see
    /// docs/wiki/Tydom-Protocol.md "Historique des événements (histo, lecture seule)".
    pub async fn get_alarm_histo(
        &self,
        device_id: u64,
        endpoint_id: u64,
        type_filter: &str,
        index_start: u32,
        n_elem: u32,
    ) -> Result<serde_json::Value> {
        let url = format!(
            "/devices/{}/endpoints/{}/cdata?name=histo&type={}&indexStart={}&nbElem={}",
            device_id, endpoint_id, type_filter, index_start, n_elem
        );
        let response = self.get(&url).await?;
        Ok(Self::extract_cdata_values_first(&response.body))
    }

    /// Query the alarm history and return every entry's `.values` (the response
    /// carries one cdata item per entry). Read-only. Used with `OPEN_ISSUES`, the
    /// list the official app shows as "Défauts en cours".
    pub async fn get_alarm_histo_all(
        &self,
        device_id: u64,
        endpoint_id: u64,
        type_filter: &str,
        n_elem: u32,
    ) -> Result<Vec<serde_json::Value>> {
        let url = format!(
            "/devices/{}/endpoints/{}/cdata?name=histo&type={}&indexStart=0&nbElem={}",
            device_id, endpoint_id, type_filter, n_elem
        );
        let response = self.get(&url).await?;
        let out = Self::extract_cdata_values_all(&response.body);
        if out.is_empty() {
            // Format not understood yet: keep the raw answer to read it.
            info!("histo {} raw answer: {}", type_filter,
                  response.body.as_ref().map(|b| b.to_string()).unwrap_or_else(|| "<none>".to_string()));
        }
        Ok(out)
    }

    /// Every `.values` of every cdata item of a Format B GET cdata response body.
    pub(crate) fn extract_cdata_values_all(body: &Option<serde_json::Value>) -> Vec<serde_json::Value> {
        let mut out = Vec::new();
        let Some(devs) = body.as_ref().and_then(|j| j.as_array()) else { return out };
        for dev in devs {
            for ep in dev.get("endpoints").and_then(|e| e.as_array()).into_iter().flatten() {
                for item in ep.get("cdata").and_then(|c| c.as_array()).into_iter().flatten() {
                    if let Some(v) = item.get("values") {
                        out.push(v.clone());
                    }
                }
            }
        }
        out
    }

    /// Extract `.values` from a Format B GET cdata response body.
    /// Format B: `[{"endpoints":[{"cdata":[{"name":"...","values":{...}}]}]}]`
    fn extract_cdata_values_first(body: &Option<serde_json::Value>) -> serde_json::Value {
        body.as_ref()
            .and_then(|j| j.as_array())
            .and_then(|a| a.first())
            .and_then(|dev| dev.get("endpoints"))
            .and_then(|eps| eps.as_array())
            .and_then(|arr| arr.first())
            .and_then(|ep| ep.get("cdata"))
            .and_then(|cd| cd.as_array())
            .and_then(|arr| arr.first())
            .and_then(|item| item.get("values"))
            .cloned()
            .unwrap_or(serde_json::json!(null))
    }

    /// Fetch gateway info (`GET /info`) — firmware version, MAC, update-available
    /// flag. Read-only; there is no corresponding "install firmware" method here
    /// (see `crate::mqtt::box_info::MqttBoxInfo` doc for why).
    pub async fn get_info_raw_json(&self) -> Result<serde_json::Value> {
        let response = self.get("/info").await?;
        Ok(response.body.unwrap_or_else(|| serde_json::json!({})))
    }

    /// Fetch the scenarios file (`GET /scenarios/file`) — user-defined scenarios
    /// ("scn") configured in the Tydom app. Returns the raw JSON body for
    /// `crate::mqtt::scene::parse_scenarios_file` to parse.
    pub async fn get_scenarios_raw_json(&self) -> Result<serde_json::Value> {
        let response = self.get("/scenarios/file").await?;
        Ok(response.body.unwrap_or_else(|| serde_json::json!({})))
    }

    /// Fetch the groups file (`GET /groups/file`) — device groups configured in
    /// the Tydom app. Returns the raw JSON body for
    /// `crate::mqtt::scene::parse_groups_file` to parse.
    pub async fn get_groups_raw_json(&self) -> Result<serde_json::Value> {
        let response = self.get("/groups/file").await?;
        Ok(response.body.unwrap_or_else(|| serde_json::json!({})))
    }

    /// Activate a scenario or group (`PUT /scenarios/{id}`, no body) — fire and
    /// forget, matching the reference Python integration's `activate_scenario`.
    /// Deliberately calls `request()` directly (not `put()`, which always wraps a
    /// JSON body) so the wire request truly has zero-length content, as the
    /// reference implementation sends.
    pub async fn activate_scenario(&self, scenario_id: u64) -> Result<TydomResponse> {
        info!("Tydom Command: activate scenario {}", scenario_id);
        let url = format!("/scenarios/{}", scenario_id);
        self.request("PUT", &url, None).await
    }

    /// Ask Tydom to refresh all device states (also used as keepalive).
    /// After this call, Tydom pushes fresh state for every device via the pump.
    pub async fn refresh_all(&self) -> Result<()> {
        self.request("POST", "/refresh/all", None).await?;
        Ok(())
    }

    pub async fn get(&self, url: &str) -> Result<TydomResponse> {
        self.request("GET", url, None).await
    }

    /// Check connectivity via GET /ping — Tydom responds directly (no device push needed).
    pub async fn ping(&self) -> Result<()> {
        let res = self.get("/ping").await?;
        if res.is_success() {
            Ok(())
        } else {
            Err(BridgeError::Connection(format!("Ping failed with status {}", res.status)))
        }
    }

    pub async fn put(&self, url: &str, body: serde_json::Value) -> Result<TydomResponse> {
        self.request("PUT", url, Some(body)).await
    }

    /// Set a single data point on a device endpoint.
    pub async fn set_data(&self, device_id: u64, endpoint_id: u64, name: &str, value: serde_json::Value) -> Result<TydomResponse> {
        info!("Tydom Command: SET {} = {} (device: {}, endpoint: {})", name, value, device_id, endpoint_id);
        let url = format!("/devices/{}/endpoints/{}/data", device_id, endpoint_id);
        let body = serde_json::json!([{"name": name, "value": value}]);
        self.put(&url, body).await
    }

    /// Send alarm control data (arming, disarming, panic).
    /// - zones=None  → `alarmCmd` (global: ON=away, OFF=disarm, PANIC=panic)
    /// - zones=Some  → `zoneCmd`  (partial arm with zone list, zones as JSON array [1,2])
    pub async fn put_alarm_cdata(
        &self,
        device_id: u64,
        endpoint_id: u64,
        alarm_pin: &str,
        alarm_cmd: &str,
        zones: Option<Vec<u32>>
    ) -> Result<TydomResponse> {
        let cdata_name = if zones.is_some() { "zoneCmd" } else { "alarmCmd" };
        info!("Tydom Command: ALARM {} ({}) (device: {}, endpoint: {}, zones: {:?})",
              alarm_cmd, cdata_name, device_id, endpoint_id, zones);
        let url = format!("/devices/{}/endpoints/{}/cdata?name={}", device_id, endpoint_id, cdata_name);

        let mut body_map = serde_json::Map::new();
        body_map.insert("value".to_string(), serde_json::json!(alarm_cmd));
        body_map.insert("pwd".to_string(), serde_json::json!(alarm_pin));

        if let Some(z) = zones {
            body_map.insert("zones".to_string(), serde_json::json!(z));
        }

        let response = self.put(&url, serde_json::Value::Object(body_map)).await?;
        // HTTP non-2xx = Tydom explicitly rejected the command (wrong PIN, device offline,
        // open defects blocking arm, etc.).  Treat as hard error so the caller can retry.
        if !response.is_success() {
            return Err(BridgeError::Connection(format!(
                "Alarm command rejected by Tydom: HTTP {} (cmd={}, device={}, ep={})",
                response.status, alarm_cmd, device_id, endpoint_id
            )));
        }
        Ok(response)
    }

    /// Send alarm acknowledge event.
    pub async fn put_ackevents_cdata(
        &self,
        device_id: u64,
        endpoint_id: u64,
        alarm_pin: &str
    ) -> Result<TydomResponse> {
        let url = format!("/devices/{}/endpoints/{}/cdata?name=ackEventCmd", device_id, endpoint_id);
        let mut body_map = serde_json::Map::new();
        body_map.insert("pwd".to_string(), serde_json::json!(alarm_pin));
        self.put(&url, serde_json::Value::Object(body_map)).await
    }

    /// Debug helper: connect and log all raw Tydom push messages for the given duration.
    /// Set TYDOM_LISTEN_MODE=1 to activate from main().
    pub async fn listen_and_log(&self, duration: std::time::Duration) {
        info!("listen_and_log: connecting for {:?}…", duration);
        let callback = Arc::new(|dev_id: u64, ep_id: u64, attrs: Vec<(String, serde_json::Value)>| async move {
            for (name, value) in &attrs {
                info!("[TYDOM PUSH] device={} ep={} {}={}", dev_id, ep_id, name, value);
            }
        });
        if let Err(e) = self.connect(callback).await {
            log::error!("listen_and_log: connect failed: {}", e);
            return;
        }
        info!("listen_and_log: connected. Listening (move shutters / trigger alarm)…");
        tokio::time::sleep(duration).await;
        self.disconnect().await;
        info!("listen_and_log: done.");
    }

    // -----------------------------------------------------------------------
    // Request / response
    // -----------------------------------------------------------------------

    fn extract_device_id_from_url(url: &str) -> Option<u64> {
        // Extract device ID from URLs like "/devices/123/data" or "/devices/123/endpoints/456/data"
        let parts: Vec<&str> = url.split('/').collect();
        if parts.len() >= 3 && parts[1] == "devices" {
            parts[2].parse().ok()
        } else {
            None
        }
    }

    async fn request(&self, method: &str, url: &str, body: Option<serde_json::Value>) -> Result<TydomResponse> {
        let transac_id = self.generate_transac_id();
        let raw_msg = self.build_raw_message(method, url, &transac_id, body.as_ref());

        // Log the request. Redact secret fields (alarm PIN etc.) before serializing
        // for the activity log — the real body is still sent on the wire below.
        let action = if let Some(b) = &body {
            let mut redacted = b.clone();
            if let Some(obj) = redacted.as_object_mut() {
                for key in ["pwd", "password", "pin"] {
                    if let Some(v) = obj.get_mut(key) {
                        *v = serde_json::json!("***");
                    }
                }
            }
            serde_json::to_string(&redacted).unwrap_or_default()
        } else {
            String::new()
        };

        self.activity_log.push(ActivityEntry::TydomRequest {
            timestamp: now(),
            endpoint: url.to_string(),
            action: format!("{} {}", method, action),
            device_id: Self::extract_device_id_from_url(url),
        }).await;

        // Register a oneshot channel for this request BEFORE sending.
        let (tx, rx) = oneshot::channel::<TydomMessage>();
        self.pending.lock().await.insert(transac_id.clone(), tx);

        // Send (brief lock on the connection).
        let send_result = {
            let mut guard = self.connection.lock().await;
            match guard.as_mut() {
                None => Err(BridgeError::Connection("Not connected".to_string())),
                Some(conn) => conn.sender.send(Message::Binary(raw_msg.into_bytes())).await
                    .map_err(BridgeError::from),
            }
        };

        if let Err(e) = send_result {
            self.pending.lock().await.remove(&transac_id);
            // Take (not just null a field) — Drop aborts the pump too, so a known-
            // dead sender can never leave an orphaned pump behind (the same leak
            // class v1.0.195 fixed for reconnects, now also closed for this path).
            let dead = self.connection.lock().await.take();
            drop(dead);

            // Log error response
            self.activity_log.push(ActivityEntry::TydomResponse {
                timestamp: now(),
                success: false,
                error: Some(e.to_string()),
            }).await;

            return Err(e);
        }

        debug!("→ {} {} (transac-id: {})", method, url, transac_id);

        // Wait for the pump to deliver the response.
        // On timeout the pending entry is removed under an awaited lock. It used to be
        // `try_lock()`: under contention (the pump holds the map while routing a
        // response) the removal was silently skipped and the oneshot sender stayed in
        // the map for the life of the connection — a slow leak on a box that runs for
        // months (found in the reliability pass of 17/10/2026).
        let http_msg = match tokio::time::timeout(
            Duration::from_secs(self.config.request_timeout),
            rx,
        )
        .await
        {
            Ok(r) => r.map_err(|_| BridgeError::Connection("Response channel dropped (pump stopped)".to_string()))?,
            Err(_) => {
                self.pending.lock().await.remove(&transac_id);
                return Err(BridgeError::Timeout);
            }
        };

        let cleaned_body = Self::clean_tydom_body_s(&http_msg.body);
        let body_json = if !cleaned_body.trim().is_empty() {
            match serde_json::from_str(&cleaned_body) {
                Ok(j) => Some(j),
                Err(_) => serde_json::from_str(&http_msg.body).ok(),
            }
        } else {
            None
        };

        // /ping and /refresh/all run every 30 s: debug, so that alarm events stand
        // out at info. Every other answer stays at info.
        if matches!(url, "/ping" | "/refresh/all") {
            debug!("← {} {} (transac-id: {})", http_msg.status, url, transac_id);
        } else {
            info!("← {} {} (transac-id: {})", http_msg.status, url, transac_id);
        }

        let response = TydomResponse {
            status: http_msg.status,
            body: body_json,
        };

        // Log response before returning
        let is_success = response.is_success();
        self.activity_log.push(ActivityEntry::TydomResponse {
            timestamp: now(),
            success: is_success,
            error: if is_success { None } else { Some(format!("Status {}", response.status)) },
        }).await;

        Ok(response)
    }

    fn generate_transac_id(&self) -> String {
        let ts_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        format!("{}{:04}", ts_ms, self.request_counter.fetch_add(1, Ordering::SeqCst))
    }

    fn build_raw_message(&self, method: &str, url: &str, transac_id: &str, body: Option<&serde_json::Value>) -> String {
        let body_str = body.map(|b| b.to_string()).unwrap_or_default();
        let content_length = body_str.len();
        if self.is_remote {
            format!(
                "\x02{} {} HTTP/1.1\r\nContent-Type: application/json; charset=UTF-8\r\nContent-Length: {}\r\nTransac-Id: {}\r\n\r\n{}",
                method, url, content_length, transac_id, body_str
            )
        } else {
            format!(
                "{} {} HTTP/1.1\r\nContent-Type: application/json; charset=UTF-8\r\nContent-Length: {}\r\nTransac-Id: {}\r\n\r\n{}",
                method, url, content_length, transac_id, body_str
            )
        }
    }

    // -----------------------------------------------------------------------
    // TLS + Digest Auth + WebSocket upgrade
    // -----------------------------------------------------------------------

    /// Connect to the first Tydom address that answers.
    ///
    /// `TYDOM_LOCAL_IP` may hold several addresses separated by commas, tried in
    /// order on every (re)connect, e.g. `192.0.2.40,198.51.100.2`: the box on the
    /// house network, then the same box on a direct cable to the HA machine. The
    /// bridge itself never gives up: the reconnect loop calls this again with its
    /// backoff until one answers. Added 17/10/2026 when the bridge moved from the
    /// OpenWrt router into a Home Assistant OS add-on.
    async fn create_connection(&self) -> Result<WebSocketStream> {
        let hosts = candidate_hosts(&self.config.host);
        let mut last_err = None;
        for host in &hosts {
            match self.create_connection_to(host).await {
                Ok(ws) => {
                    if hosts.len() > 1 {
                        info!("[connect] Tydom reached at {}", host);
                    }
                    return Ok(ws);
                }
                Err(e) => {
                    if hosts.len() > 1 {
                        warn!("[connect] Tydom not reachable at {}: {} — next address", host, e);
                    }
                    last_err = Some(e);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| BridgeError::Connection("no Tydom address configured".to_string())))
    }

    async fn create_connection_to(&self, host: &str) -> Result<WebSocketStream> {
        let mut builder = SslConnector::builder(SslMethod::tls())
            .map_err(|e| BridgeError::Connection(format!("SSL build failed: {}", e)))?;
        if self.is_remote {
            // Remote (tydom.com) presents a real CA-signed cert: verify it.
            builder.set_verify(SslVerifyMode::PEER);
        } else {
            // Local gateway serves a self-signed cert and requires legacy
            // unsafe renegotiation — keep verification disabled here.
            builder.set_verify(SslVerifyMode::NONE);
            unsafe {
                openssl_sys::SSL_CTX_set_options(builder.as_ptr(), 0x4);
            }
        }

        let ssl_connector = builder.build();
        let host_port = format!("{}:443", host);
        const TCP_TIMEOUT: Duration = Duration::from_secs(15);
        const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

        // Phase 1: HTTP Digest Auth Challenge
        info!("[connect] phase1: TCP connect to {}", host_port);
        let tcp_stream = tokio::time::timeout(TCP_TIMEOUT, TcpStream::connect(&host_port))
            .await
            .map_err(|_| BridgeError::Connection(format!("TCP connect timeout ({}s) to {}", TCP_TIMEOUT.as_secs(), host_port)))?
            .map_err(BridgeError::from)?;
        info!("[connect] phase1: TCP OK, TLS handshake…");
        let mut ssl = ssl_connector.configure()
            .map_err(|e| BridgeError::Connection(format!("SSL configure failed: {}", e)))?
            .into_ssl(host)
            .map_err(|e| BridgeError::Connection(format!("SSL init failed: {}", e)))?;
        if self.is_remote {
            ssl.param_mut().set_host(host)
                .map_err(|e| BridgeError::Connection(format!("SSL hostname verify setup failed: {}", e)))?;
        }

        let mut tls_stream = tokio_openssl::SslStream::new(ssl, tcp_stream)
            .map_err(|e| BridgeError::Connection(format!("SSL stream init failed: {}", e)))?;
        tokio::time::timeout(HANDSHAKE_TIMEOUT, std::pin::Pin::new(&mut tls_stream).connect())
            .await
            .map_err(|_| BridgeError::Connection(format!("TLS handshake timeout ({}s) to {}", HANDSHAKE_TIMEOUT.as_secs(), host_port)))?
            .map_err(|e| BridgeError::Connection(format!("TLS handshake failed: {}", e)))?;
        info!("[connect] phase1: TLS OK, sending auth challenge request…");

        let req = format!(
            "GET /mediation/client?mac={}&appli=1 HTTP/1.1\r\n\
             Host: {}\r\n\
             User-Agent: {}\r\n\
             Connection: close\r\n\
             \r\n",
            self.config.mac, host, self.config.user_agent
        );
        tls_stream.write_all(req.as_bytes()).await?;

        let mut resp_buf = Vec::with_capacity(4096);
        let mut tmp = [0u8; 1024];
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let n = tokio::time::timeout_at(
                deadline,
                tls_stream.read(&mut tmp),
            ).await.map_err(|_| BridgeError::Connection("Auth challenge read timeout".to_string()))?
            .map_err(|e| BridgeError::Connection(format!("Auth challenge read: {}", e)))?;

            if n == 0 { break; }
            resp_buf.extend_from_slice(&tmp[..n]);
            if resp_buf.windows(4).any(|w| w == b"\r\n\r\n") { break; }
            if resp_buf.len() > 65536 { break; }
        }
        let auth_res = String::from_utf8_lossy(&resp_buf);

        let mut auth_header = None;
        for line in auth_res.lines() {
            if line.to_lowercase().starts_with("www-authenticate:") {
                auth_header = Some(line["www-authenticate:".len()..].trim().to_string());
                break;
            }
        }

        let auth_header = auth_header.ok_or_else(|| BridgeError::Authentication("Missing WWW-Authenticate header".to_string()))?;
        debug!("Auth challenge: {}", auth_header);

        // Phase 2: Calculate Digest Auth
        let params = parse_digest_header(&auth_header)?;
        let realm = params.get("realm").ok_or_else(|| {
            BridgeError::Authentication("Missing realm in auth header".to_string())
        })?;
        let nonce = params.get("nonce").ok_or_else(|| {
            BridgeError::Authentication("Missing nonce in auth header".to_string())
        })?;
        let qop = params.get("qop").map(|s| s.as_str()).unwrap_or("auth");
        let uri = format!("/mediation/client?mac={}&appli=1", self.config.mac);

        let nc = "00000001";
        let cnonce = {
            let mut rng = rand::thread_rng();
            let bytes: [u8; 4] = rng.gen();
            hex::encode(bytes)
        };

        let ha1 = format!("{:x}", Md5::digest(format!("{}:{}:{}", self.config.mac, realm, self.config.password)));
        let ha2 = format!("{:x}", Md5::digest(format!("GET:{}", uri)));
        let response_hash = format!("{:x}", Md5::digest(format!("{}:{}:{}:{}:{}:{}", ha1, nonce, nc, cnonce, qop, ha2)));

        let mut auth_value = format!(
            r#"Digest username="{}", realm="{}", nonce="{}", uri="{}", response="{}", qop={}, nc={}, cnonce="{}""#,
            self.config.mac, realm, nonce, uri, response_hash, qop, nc, cnonce
        );
        if let Some(opaque) = params.get("opaque") {
            auth_value.push_str(&format!(r#", opaque="{}""#, opaque));
        }
        debug!("Computed digest auth response: {}", auth_value);

        // Phase 3: WebSocket Upgrade
        let tcp_ws_stream = tokio::time::timeout(TCP_TIMEOUT, TcpStream::connect(&host_port))
            .await
            .map_err(|_| BridgeError::Connection(format!("TCP connect timeout ({}s) to {} (WS phase)", TCP_TIMEOUT.as_secs(), host_port)))?
            .map_err(BridgeError::from)?;
        let mut ssl_ws = ssl_connector.configure()
            .map_err(|e| BridgeError::Connection(format!("SSL configure failed: {}", e)))?
            .into_ssl(host)
            .map_err(|e| BridgeError::Connection(format!("SSL init failed: {}", e)))?;
        if self.is_remote {
            ssl_ws.param_mut().set_host(host)
                .map_err(|e| BridgeError::Connection(format!("SSL hostname verify setup failed: {}", e)))?;
        }

        let mut tls_ws_stream = tokio_openssl::SslStream::new(ssl_ws, tcp_ws_stream)
            .map_err(|e| BridgeError::Connection(format!("SSL stream init failed: {}", e)))?;
        tokio::time::timeout(HANDSHAKE_TIMEOUT, std::pin::Pin::new(&mut tls_ws_stream).connect())
            .await
            .map_err(|_| BridgeError::Connection(format!("TLS websocket handshake timeout ({}s) to {}", HANDSHAKE_TIMEOUT.as_secs(), host_port)))?
            .map_err(|e| BridgeError::Connection(format!("TLS websocket handshake failed: {}", e)))?;

        let ws_url = format!(
            "wss://{}/mediation/client?mac={}&appli=1",
            host, self.config.mac
        );

        let request = http::Request::builder()
            .method("GET")
            .uri(&ws_url)
            .header("Host", host)
            .header("Upgrade", "websocket")
            .header("Connection", "Upgrade")
            .header("Sec-WebSocket-Version", "13")
            .header("Sec-WebSocket-Key", generate_key())
            .header("Authorization", &auth_value)
            .header("User-Agent", &self.config.user_agent)
            .body(())?;

        let (ws_stream, http_response) = tokio::time::timeout(
            HANDSHAKE_TIMEOUT,
            tokio_tungstenite::client_async(request, tls_ws_stream),
        ).await
            .map_err(|_| BridgeError::Connection(format!("WebSocket handshake timeout ({}s) to {}", HANDSHAKE_TIMEOUT.as_secs(), host_port)))?
            .map_err(|e| BridgeError::Connection(format!("WebSocket handshake failed: {:?}", e)))?;

        info!("WebSocket connected (HTTP status: {})", http_response.status());
        Ok(ws_stream)
    }

    // -----------------------------------------------------------------------
    // Response parsing (static — also used by the pump free function)
    // -----------------------------------------------------------------------

    /// Decode a Tydom response body, stripping HTTP chunked transfer encoding if present.
    pub(crate) fn clean_tydom_body_s(body: &str) -> String {
        if let Some(decoded) = Self::decode_chunked(body) {
            return decoded;
        }
        body.trim().to_string()
    }

    fn decode_chunked(body: &str) -> Option<String> {
        // Operate on bytes so a chunk boundary can never slice mid-UTF-8-char
        // (French device names contain multi-byte chars — é, è … — and a byte
        // count from the chunk header may land inside one). We only reassemble
        // into a String (lossily) at the very end.
        let mut result: Vec<u8> = Vec::new();
        let mut remaining: &[u8] = body.as_bytes();

        loop {
            let crlf = remaining.windows(2).position(|w| w == b"\r\n")?;
            let size_line = &remaining[..crlf];
            // Split off any chunk extension after ';', then trim ASCII whitespace.
            let size_bytes = size_line.split(|&b| b == b';').next().unwrap_or(&[]);
            let size_str = size_bytes.trim_ascii();

            if size_str.is_empty() || !size_str.iter().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }

            // size_str is guaranteed ASCII hex here, so from_utf8 cannot fail.
            let size_ascii = std::str::from_utf8(size_str).ok()?;
            let size = usize::from_str_radix(size_ascii, 16).ok()?;
            remaining = &remaining[crlf + 2..];

            if size == 0 {
                return Some(String::from_utf8_lossy(&result).into_owned());
            }

            if remaining.len() < size {
                result.extend_from_slice(remaining);
                return Some(String::from_utf8_lossy(&result).into_owned());
            }
            result.extend_from_slice(&remaining[..size]);
            remaining = &remaining[size..];

            if remaining.starts_with(b"\r\n") {
                remaining = &remaining[2..];
            }
        }
    }

    /// Parse an HTTP message (request or response) from a Tydom WebSocket frame.
    pub(crate) fn parse_http_message_s(data: &str, is_remote: bool) -> Result<TydomMessage> {
        let data = if is_remote && data.starts_with('\x02') {
            &data[1..]
        } else {
            data
        };

        let mut header_map = HashMap::new();
        let mut status = 200;

        let offset = if data.starts_with("HTTP/") {
            let mut headers = [httparse::Header { name: "", value: &[] }; 64];
            let mut res = httparse::Response::new(&mut headers);
            if let Ok(httparse::Status::Complete(off)) = res.parse(data.as_bytes()) {
                status = res.code.unwrap_or(200);
                for header in res.headers.iter() {
                    if let Ok(value_str) = std::str::from_utf8(header.value) {
                        header_map.insert(header.name.to_lowercase(), value_str.to_string());
                    }
                }
                off
            } else { 0 }
        } else {
            let mut headers = [httparse::Header { name: "", value: &[] }; 64];
            let mut r = httparse::Request::new(&mut headers);
            if let Ok(httparse::Status::Complete(off)) = r.parse(data.as_bytes()) {
                header_map.insert(":method".to_string(), r.method.unwrap_or("GET").to_string());
                header_map.insert(":path".to_string(), r.path.unwrap_or("").to_string());
                for header in r.headers.iter() {
                    if let Ok(value_str) = std::str::from_utf8(header.value) {
                        header_map.insert(header.name.to_lowercase(), value_str.to_string());
                    }
                }
                off
            } else { 0 }
        };

        let body = if offset > 0 && offset < data.len() {
            data[offset..].to_string()
        } else if let Some(idx) = data.find("\r\n\r\n") {
            data[idx + 4..].to_string()
        } else {
            String::new()
        };

        let transac_id = header_map.get("transac-id").cloned();
        debug!("Parsed HTTP message: status={}, {} headers, {} bytes body, transac-id={:?}",
               status, header_map.len(), body.len(), transac_id);

        Ok(TydomMessage {
            status,
            headers: header_map,
            body,
            transac_id,
        })
    }

    /// Parse devices JSON into DeviceInfo vector.
    fn parse_devices_json(&self, json: serde_json::Value) -> Result<Vec<DeviceInfo>> {
        let mut devices = Vec::new();

        if let Some(arr) = json.as_array() {
            for device in arr {
                let id = device.get("id")
                    .and_then(|v| v.as_u64())
                    .or_else(|| device.get("id").and_then(|v| v.as_i64()).map(|v| v as u64))
                    .unwrap_or(0);

                let mut endpoints = Vec::new();
                if let Some(endpoints_arr) = device.get("endpoints").and_then(|v| v.as_array()) {
                    for endpoint in endpoints_arr {
                        let endpoint_id = endpoint.get("id")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0);

                        let error_code = endpoint.get("error")
                            .and_then(|v| v.as_i64())
                            .unwrap_or(0) as i32;

                        let mut data_points = Vec::new();
                        if let Some(data_arr) = endpoint.get("data").and_then(|v| v.as_array()) {
                            for item in data_arr {
                                let name = item.get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("unknown")
                                    .to_string();
                                let validity = item.get("validity")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("unknown")
                                    .to_string();
                                let value = item.get("value")
                                    .cloned()
                                    .unwrap_or(serde_json::Value::Null);

                                data_points.push(DataPoint { name, validity, value });
                            }
                        }

                        endpoints.push(EndpointInfo {
                            id: endpoint_id as u64,
                            error: error_code,
                            data: data_points,
                        });
                    }
                }

                let name = device.get("customName")
                    .or_else(|| device.get("name"))
                    .or_else(|| device.get("label"))
                    .or_else(|| device.get("dev_name"))
                    .or_else(|| device.get("productName"))
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| format!("Device {}", id));

                devices.push(DeviceInfo {
                    id,
                    name,
                    endpoints: Some(endpoints),
                });
            }
        }

        Ok(devices)
    }
}

// -----------------------------------------------------------------------
// Message pump — background task (free function)
// -----------------------------------------------------------------------

/// Reads all incoming WebSocket messages and routes them:
/// - HTTP response with a matching Transac-Id → forwarded to the waiting `request()` oneshot.
/// - PUT /devices/.../data → device state push, forwarded to `push_callback`.
/// - Everything else (responses to refresh/all without pending entry, Ping/Pong) → ignored.
// Generic over the reader stream so tests can drive the pump with an in-memory
// WebSocket (tokio duplex + tungstenite, no TLS/socket). The production call site
// passes the split read half of the TLS-backed WebSocketStream, which satisfies
// this bound unchanged — the item type is identical.
async fn message_pump<S, F, Fut>(
    mut reader: S,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<TydomMessage>>>>,
    is_remote: bool,
    push_callback: Arc<F>,
)
where
    S: futures_util::Stream<Item = std::result::Result<Message, tokio_tungstenite::tungstenite::Error>>
        + Unpin + Send + 'static,
    F: Fn(u64, u64, Vec<(String, serde_json::Value)>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    info!("Tydom message pump started");

    while let Some(msg_result) = reader.next().await {
        let raw = match msg_result {
            Ok(Message::Text(t)) => t,
            Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).to_string(),
            Ok(Message::Ping(_)) | Ok(Message::Pong(_)) => continue,
            Ok(Message::Close(f)) => {
                warn!("Tydom: connection closed by server: {:?}", f);
                break;
            }
            Err(e) => {
                warn!("Tydom: stream error: {}", e);
                break;
            }
            _ => continue,
        };

        trace!("Tydom raw message: {}", raw);

        let msg = match TydomApi::parse_http_message_s(&raw, is_remote) {
            Ok(m) => {
                debug!("Pump: received message: status={}, method={:?}, path={:?}, transac_id={:?}, body_len={}", 
                    m.status, m.headers.get(":method"), m.headers.get(":path"), m.transac_id, m.body.len());
                if m.body.len() < 1000 {
                    debug!("Pump: body: {}", TydomApi::clean_tydom_body_s(&m.body));
                }
                m
            },
            Err(e) => {
                warn!("UNKNOWN Tydom message (unparsable: {}): {}", e, truncate_for_log(&raw));
                continue;
            }
        };

        // Route by transac-id to a waiting request() call.
        if let Some(tid) = &msg.transac_id {
            let mut map = pending.lock().await;
            if let Some(tx) = map.remove(tid) {
                let _ = tx.send(msg);
                continue;
            }
            // Transac-Id not in pending: second message from two-phase response or spontaneous push.
            debug!("Pump: transac_id={} not in pending — method={:?} path={:?} body_len={}",
                tid, msg.headers.get(":method"), msg.headers.get(":path"), msg.body.len());
        }

        // Deliver push notifications (PUT /devices/.../data from Tydom).
        if !handle_push_notification(&msg, &push_callback).await {
            let method = msg.headers.get(":method").map(String::as_str).unwrap_or("");
            let path = msg.headers.get(":path").map(String::as_str).unwrap_or("");
            let body = TydomApi::clean_tydom_body_s(&msg.body);
            // Known and expected: POST /info on connect, empty acknowledgements.
            if (method == "POST" && path.starts_with("/info")) || body.trim().is_empty() {
                debug!("Unhandled Tydom push: status={}, method={:?}, path={:?}", msg.status, method, path);
            } else {
                warn!("UNKNOWN Tydom message: status={} {} {} transac={:?} body={}",
                      msg.status, method, path, msg.transac_id, truncate_for_log(&body));
            }
        }
    }

    info!("Tydom message pump stopped");
}

async fn handle_push_notification<F, Fut>(msg: &TydomMessage, callback: &Arc<F>) -> bool
where
    F: Fn(u64, u64, Vec<(String, serde_json::Value)>) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let method = msg.headers.get(":method").map(|s| s.as_str()).unwrap_or("");
    let path = msg.headers.get(":path").map(|s| s.as_str()).unwrap_or("");
    let cleaned_body = TydomApi::clean_tydom_body_s(&msg.body);

    // Tydom GET /cdata responses: Tydom sends an empty 200 (acknowledgment) first,
    // then a SECOND 200 response with the actual data. The second message is an HTTP
    // response (no :method, no :path header) but contains Format B JSON in the body.
    // Try to dispatch it as a cdata response by extracting device/endpoint from the body.
    if method.is_empty() && !cleaned_body.trim().is_empty() {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&cleaned_body) {
            if let Some(arr) = json.as_array() {
                for dev_item in arr {
                    let dev_id = dev_item.get("id").and_then(|v| v.as_u64());
                    if let Some(endpoints) = dev_item.get("endpoints").and_then(|v| v.as_array()) {
                        for ep_item in endpoints {
                            let ep_id = ep_item.get("id").and_then(|v| v.as_u64());
                            if let (Some(device_id), Some(endpoint_id)) = (dev_id, ep_id) {
                                if let Some(cdata_arr) = ep_item.get("cdata").and_then(|v| v.as_array()) {
                                    for cdata_item in cdata_arr {
                                        let name = cdata_item.get("name").and_then(|v| v.as_str()).unwrap_or("unknown");
                                        if let Some(values) = cdata_item.get("values") {
                                            debug!("Pump: response-style cdata push device={} ep={} name={}", device_id, endpoint_id, name);
                                            callback(device_id, endpoint_id, vec![(format!("cdata:{}", name), values.clone())]).await;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        return true;
    }

    if method != "PUT" && method != "POST" {
        return false;
    }

    let url = msg.headers.get(":path").cloned().unwrap_or_default();
    debug!("Push check: method={}, path={}", method, url);

    let url_lower = url.to_lowercase();

    // 1. Check for single endpoint push: /devices/{dev}/endpoints/{ep}/data
    if let Some((device_id, endpoint_id)) = parse_data_url(&url) {
        debug!("Push: single-endpoint update for device {} ep {}", device_id, endpoint_id);
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&cleaned_body) {
            if let Some(arr) = json.as_array() {
                let mut batch = Vec::new();
                for item in arr {
                    if let (Some(name), Some(value)) = (
                        item.get("name").and_then(|v| v.as_str()),
                        item.get("value"),
                    ) {
                        debug!("Push: single entry {} = {}", name, value);
                        batch.push((name.to_string(), value.clone()));
                    }
                }
                if !batch.is_empty() {
                    callback(device_id, endpoint_id, batch).await;
                }
            } else {
                // Device push body must be a JSON array — if not, Tydom may have changed its format
                warn!("Push[{}:{}]: device data body is not an array — possible Tydom format change — raw: {}",
                    device_id, endpoint_id, cleaned_body);
            }
        } else {
            // JSON parse failure on a device push is unexpected — Tydom may have changed its format
            warn!("Push[{}:{}]: failed to parse device data body as JSON — raw: {}",
                device_id, endpoint_id, cleaned_body);
        }
        return true;
    }
    // 2. Check for bulk push: /devices/data (or similar)
    else if method == "PUT" && (url_lower.contains("/devices/data") || url_lower.contains("/areas/data")) {
        debug!("Push: bulk update detected for {}", url);
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&cleaned_body) {
            // Bulk push is typically a list of devices (like /devices/data GET response)
            if let Some(devices) = json.as_array() {
                for dev_item in devices {
                    let dev_id = dev_item.get("id").and_then(|v| v.as_u64());
                    if let Some(device_id) = dev_id {
                        if let Some(endpoints) = dev_item.get("endpoints").and_then(|v| v.as_array()) {
                            for ep_item in endpoints {
                                let ep_id = ep_item.get("id").and_then(|v| v.as_u64());
                                if let Some(endpoint_id) = ep_id {
                                    if let Some(data) = ep_item.get("data").and_then(|v| v.as_array()) {
                                        let mut batch = Vec::new();
                                        for data_item in data {
                                            if let (Some(name), Some(value)) = (
                                                data_item.get("name").and_then(|v| v.as_str()),
                                                data_item.get("value"),
                                            ) {
                                                debug!("Push (bulk): device {} ep {}: {} = {}", device_id, endpoint_id, name, value);
                                                batch.push((name.to_string(), value.clone()));
                                            }
                                        }
                                        if !batch.is_empty() {
                                            callback(device_id, endpoint_id, batch).await;
                                        }
                                    }
                                }
                            }
                        } else {
                            // Some bulk pushes might just be a flat endpoint list if the URL was /areas/data?
                            debug!("Push (bulk): device {} has no endpoints array, checking if it's an endpoint itself", device_id);
                            if let Some(data) = dev_item.get("data").and_then(|v| v.as_array()) {
                                let mut batch = Vec::new();
                                for data_item in data {
                                    if let (Some(name), Some(value)) = (
                                        data_item.get("name").and_then(|v| v.as_str()),
                                        data_item.get("value"),
                                    ) {
                                        debug!("Push (bulk/flat): device {} ep {}: {} = {}", device_id, device_id, name, value);
                                        batch.push((name.to_string(), value.clone()));
                                    }
                                }
                                if !batch.is_empty() {
                                    callback(device_id, device_id, batch).await;
                                }
                            }
                        }
                    }
                }
            }
        } else {
            // Bulk device data push JSON failure — Tydom may have changed its format
            warn!("Push (bulk): failed to parse device data body as JSON (url={}) — raw: {}", url, cleaned_body);
        }
        return true;
    }
    
    // 3. Command result (cdata) push
    if path.contains("/cdata") {
        debug!("Push: cdata update detected for {}", path);
        // Extract name parameter if present
        let cdata_name = path.split("name=").nth(1).and_then(|s| s.split('&').next()).unwrap_or("unknown");

        if let (Some(device_id), Some(endpoint_id)) = parse_cdata_url(path) {
             if let Ok(json) = serde_json::from_str::<serde_json::Value>(&cleaned_body) {
                // Tydom sends cdata pushes in two different formats:
                // Format A (unsolicited events, e.g. eventAlarm):
                //   [{"name": "eventAlarm", "values": {...}}]
                // Format B (command response):
                //   [{"endpoints":[{"id":N,"cdata":[{"name":"label","values":{...}}]}]}]
                let mut dispatched = false;
                if let Some(arr) = json.as_array() {
                    for dev_item in arr {
                        // Format A: direct cdata item at top level
                        if let Some(values) = dev_item.get("values") {
                            callback(device_id, endpoint_id, vec![(format!("cdata:{}", cdata_name), values.clone())]).await;
                            dispatched = true;
                        }
                        // Format B: nested device/endpoint structure
                        else if let Some(endpoints) = dev_item.get("endpoints").and_then(|v| v.as_array()) {
                             for ep_item in endpoints {
                                 if let Some(cdata) = ep_item.get("cdata").and_then(|v| v.as_array()) {
                                     for cdata_item in cdata {
                                         if let Some(values) = cdata_item.get("values") {
                                             callback(device_id, endpoint_id, vec![(format!("cdata:{}", cdata_name), values.clone())]).await;
                                             dispatched = true;
                                         }
                                     }
                                 }
                             }
                        }
                    }
                }
                if !dispatched {
                    warn!("cdata push (name={}) for {}:{} — unrecognised body format: {}",
                          cdata_name, device_id, endpoint_id, cleaned_body);
                }
             }
        } else {
            // `PUT /devices/cdata`: the ids and the cdata name are in the body only.
            // This is how the gateway answers an alarm command (`zoneCmd`,
            // `alarmCmd`) with `{"result":"ACK"|"DENIED"|…}`; the official app
            // waits for this answer before deciding anything.
            match serde_json::from_str::<serde_json::Value>(&cleaned_body) {
                Ok(json) => {
                    let items = cdata_items_from_body(&json);
                    if items.is_empty() {
                        warn!("cdata push {} — unrecognised body format: {}", path, cleaned_body);
                    }
                    for (device_id, endpoint_id, name, values) in items {
                        callback(device_id, endpoint_id, vec![(format!("cdata:{}", name), values)]).await;
                    }
                }
                Err(_) => warn!("cdata push {} — body is not JSON: {}", path, cleaned_body),
            }
        }
        return true;
    }

    false
}

/// A whole message on one log line (nothing cut: unknown messages are kept for study).
fn truncate_for_log(s: &str) -> String {
    s.replace(['\r', '\n'], " ")
}

/// `(device, endpoint, cdata name, values)` for each cdata item of a body shaped
/// `[{"id":D,"endpoints":[{"id":E,"cdata":[{"name":N,"values":{…}}]}]}]`.
fn cdata_items_from_body(json: &serde_json::Value) -> Vec<(u64, u64, String, serde_json::Value)> {
    let mut out = Vec::new();
    for dev_item in json.as_array().into_iter().flatten() {
        let Some(device_id) = dev_item.get("id").and_then(|v| v.as_u64()) else { continue };
        for ep_item in dev_item.get("endpoints").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(endpoint_id) = ep_item.get("id").and_then(|v| v.as_u64()) else { continue };
            for item in ep_item.get("cdata").and_then(|v| v.as_array()).into_iter().flatten() {
                if let (Some(name), Some(values)) = (item.get("name").and_then(|v| v.as_str()), item.get("values")) {
                    out.push((device_id, endpoint_id, name.to_string(), values.clone()));
                }
            }
        }
    }
    out
}

fn parse_cdata_url(url: &str) -> (Option<u64>, Option<u64>) {
    let clean_url = url.split('?').next().unwrap_or(url);
    let parts: Vec<&str> = clean_url.split('/').collect();
    let offset = if parts.first() == Some(&"") { 1 } else { 0 };

    if parts.len() >= offset + 5
        && parts[offset] == "devices"
        && parts[offset + 2] == "endpoints"
        && parts[offset + 4] == "cdata"
    {
        let dev_id = parts[offset + 1].parse().ok();
        let ep_id = parts[offset + 3].parse().ok();
        (dev_id, ep_id)
    } else {
        (None, None)
    }
}

fn parse_data_url(url: &str) -> Option<(u64, u64)> {
    // Expected: /devices/{device_id}/endpoints/{endpoint_id}/data
    // Or sometimes with trailing stuff: /devices/{device_id}/endpoints/{endpoint_id}/data?...
    let clean_url = url.split('?').next().unwrap_or(url);
    let parts: Vec<&str> = clean_url.split('/').collect();
    
    // Some implementations might have a leading slash, others not.
    // parts[0] is "" if url starts with "/"
    let offset = if parts.first() == Some(&"") { 1 } else { 0 };

    if parts.len() >= offset + 5 
        && parts[offset] == "devices" 
        && parts[offset + 2] == "endpoints" 
        && parts[offset + 4] == "data" 
    {
        let dev_id = parts[offset + 1].parse().ok()?;
        let ep_id = parts[offset + 3].parse().ok()?;
        Some((dev_id, ep_id))
    } else {
        None
    }
}

// -----------------------------------------------------------------------
// Digest Auth parsing
// -----------------------------------------------------------------------

fn parse_digest_header(header: &str) -> Result<HashMap<String, String>> {
    let mut params = HashMap::new();
    let header = header.trim_start_matches("Digest ");

    for part in header.split(',') {
        let parts: Vec<&str> = part.trim().splitn(2, '=').collect();
        if parts.len() == 2 {
            let key = parts[0].trim().to_lowercase();
            let value = parts[1].trim().trim_matches('"').to_string();
            params.insert(key, value);
        }
    }

    Ok(params)
}

// ════════════════════════════════════════════════════════════════════════════
// Transport-level tests — REAL message_pump over a REAL WebSocket, NO TLS/socket.
// ════════════════════════════════════════════════════════════════════════════
//
// These tests close the "transport gap" the message-level Phase 3 tests could not
// reach: they drive the ACTUAL production `message_pump` free function over a live
// in-memory WebSocket (tokio duplex + tungstenite handshake), feeding it the REAL
// captured frames from `crate::tydom::testkit`. This exercises the whole receive
// path — WS Text frame → pump → `parse_http_message_s` → transac-id routing /
// `handle_push_notification` dispatch — plus the connection lifecycle (clean close,
// abortable idle pump). No reimplementation: every test spawns the same
// `message_pump` used in production `connect()`.
//
// Synchronization is via channels / oneshots / JoinHandle awaits (never sleeps);
// every await is wrapped in a bounded `tokio::time::timeout` so a hang fails fast.
/// Split a `TYDOM_LOCAL_IP`-style value into the addresses to try, in order.
pub(crate) fn candidate_hosts(spec: &str) -> Vec<String> {
    spec.split(',').map(str::trim).filter(|h| !h.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod candidate_hosts_tests {
    use super::candidate_hosts;

    #[test]
    fn single_and_multiple_addresses() {
        assert_eq!(candidate_hosts("192.0.2.40"), vec!["192.0.2.40"]);
        assert_eq!(candidate_hosts(" 192.0.2.40 , 198.51.100.2,"), vec!["192.0.2.40", "198.51.100.2"]);
        assert!(candidate_hosts("").is_empty());
    }
}

#[cfg(test)]
mod cdata_body_tests {
    use super::cdata_items_from_body;

    #[test]
    fn alarm_command_result_is_read_from_the_body() {
        // Shape of the gateway's answer to a zoneCmd (PUT /devices/cdata).
        let body = serde_json::json!([{"id": 11, "endpoints": [{"id": 22, "error": 0,
            "cdata": [{"name": "zoneCmd", "values": {"result": "DENIED", "authent": "USER"}}]}]}]);
        let items = cdata_items_from_body(&body);
        assert_eq!(items.len(), 1);
        let (d, e, name, values) = &items[0];
        assert_eq!((*d, *e, name.as_str()), (11, 22, "zoneCmd"));
        assert_eq!(values["result"], "DENIED");
    }

    #[test]
    fn body_without_ids_gives_nothing() {
        let body = serde_json::json!([{"endpoints": [{"cdata": [{"name": "zoneCmd", "values": {}}]}]}]);
        assert!(cdata_items_from_body(&body).is_empty());
    }
}

#[cfg(test)]
mod pump_tests {
    use super::*;
    use crate::tydom::testkit::{
        data_push_frame, event_alarm_frame, response_frame, state_push, DEVICE_ID, ENDPOINT_ID,
    };
    use futures_util::stream::SplitStream;
    use serde_json::Value;
    use tokio::io::DuplexStream;
    use tokio::sync::mpsc;
    use tokio::time::timeout;
    use tokio_tungstenite::{accept_async, client_async, WebSocketStream};

    /// Client-side in-memory WebSocket (over a tokio duplex pipe — no TLS, no socket).
    type ClientWs = WebSocketStream<DuplexStream>;
    /// Server-side in-memory WebSocket — this is our fake Tydom box.
    type ServerWs = WebSocketStream<DuplexStream>;
    /// One push-callback delivery: `(device_id, endpoint_id, attrs)`.
    type CbEvent = (u64, u64, Vec<(String, Value)>);

    /// Establish a connected in-memory WebSocket pair with NO TLS. Returns
    /// `(server_ws, client_ws)`: drive `server_ws` as the fake Tydom, split
    /// `client_ws` and feed its read half to `message_pump`.
    async fn ws_pair() -> (ServerWs, ClientWs) {
        let (client_io, server_io) = tokio::io::duplex(256 * 1024);
        // Run both handshake halves concurrently — each side blocks on the other.
        let (server_res, client_res) = tokio::join!(
            accept_async(server_io),
            client_async("ws://localhost/mediation", client_io),
        );
        let server_ws = server_res.expect("server ws handshake");
        let (client_ws, _resp) = client_res.expect("client ws handshake");
        (server_ws, client_ws)
    }

    /// Spawn the REAL production `message_pump` against `reader`, with a fresh pending
    /// map and a push-callback that forwards each delivery to an mpsc channel. Returns
    /// the pump `JoinHandle`, the shared pending map (to inject waiting requests), and
    /// the callback receiver.
    fn spawn_pump(
        reader: SplitStream<ClientWs>,
    ) -> (
        tokio::task::JoinHandle<()>,
        Arc<Mutex<HashMap<String, oneshot::Sender<TydomMessage>>>>,
        mpsc::UnboundedReceiver<CbEvent>,
    ) {
        let pending: Arc<Mutex<HashMap<String, oneshot::Sender<TydomMessage>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let (tx, rx) = mpsc::unbounded_channel::<CbEvent>();
        let callback = Arc::new(move |dev: u64, ep: u64, attrs: Vec<(String, Value)>| {
            let tx = tx.clone();
            async move {
                let _ = tx.send((dev, ep, attrs));
            }
        });
        // `is_remote = false` — local mode, exactly like the captured (local) frames.
        let handle = tokio::spawn(message_pump(reader, pending.clone(), false, callback));
        (handle, pending, rx)
    }

    /// Send a single data-push frame followed by a clean Close, drain the callback
    /// channel to completion (the channel closes when the pump ends and drops the
    /// callback), and assert EXACTLY ONE callback fired for the captured device/endpoint.
    /// Returns the delivered attrs as a map. Draining-to-close makes "exactly once"
    /// deterministic — no sleep, no race.
    async fn single_push_attrs(frame: String) -> std::collections::HashMap<String, Value> {
        let (mut server, client) = ws_pair().await;
        let (_writer, reader) = client.split();
        let (handle, _pending, mut rx) = spawn_pump(reader);

        server.send(Message::Text(frame)).await.expect("send push");
        server.send(Message::Close(None)).await.expect("send close");

        let mut events: Vec<CbEvent> = Vec::new();
        while let Some(ev) = timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("callback channel must not hang")
        {
            events.push(ev);
        }
        assert_eq!(
            events.len(),
            1,
            "a single data push must fire the callback exactly once"
        );
        let (dev, ep, attrs) = events.pop().unwrap();
        assert_eq!(dev, DEVICE_ID, "callback device_id == captured DEVICE_ID");
        assert_eq!(ep, ENDPOINT_ID, "callback endpoint_id == captured ENDPOINT_ID");
        timeout(Duration::from_secs(5), handle)
            .await
            .expect("pump must stop after Close")
            .expect("pump task must not panic");
        attrs.into_iter().collect()
    }

    // ── Test 1: push receive path (real WS + real pump + real parse) ────────────

    #[tokio::test]
    async fn push_arm_night_reaches_callback_with_real_values() {
        let frame = data_push_frame(DEVICE_ID, ENDPOINT_ID, &state_push::arm_night());
        let attrs = single_push_attrs(frame).await;
        assert_eq!(attrs.get("alarmMode"), Some(&Value::from("ZONE")));
        assert_eq!(attrs.get("zone1State"), Some(&Value::from("ON")));
        assert_eq!(attrs.get("zone2State"), Some(&Value::from("ON")));
    }

    #[tokio::test]
    async fn push_arm_away_reaches_callback_with_real_values() {
        let frame = data_push_frame(DEVICE_ID, ENDPOINT_ID, &state_push::arm_away());
        let attrs = single_push_attrs(frame).await;
        assert_eq!(attrs.get("alarmMode"), Some(&Value::from("ON")));
        assert_eq!(attrs.get("zone1State"), Some(&Value::from("ON")));
    }

    #[tokio::test]
    async fn push_disarm_reaches_callback_with_real_values() {
        let frame = data_push_frame(DEVICE_ID, ENDPOINT_ID, &state_push::disarm());
        let attrs = single_push_attrs(frame).await;
        assert_eq!(attrs.get("alarmMode"), Some(&Value::from("OFF")));
        assert_eq!(attrs.get("zone1State"), Some(&Value::from("OFF")));
    }

    // ── Test 2: request/response routing by Transac-Id ──────────────────────────

    #[tokio::test]
    async fn response_routed_to_pending_by_transac_id() {
        let (mut server, client) = ws_pair().await;
        let (_writer, reader) = client.split();
        let (handle, pending, _rx) = spawn_pump(reader);

        // A waiting request() caller registers its oneshot under a transac-id.
        let (tx, rx_resp) = oneshot::channel::<TydomMessage>();
        pending.lock().await.insert("TID123".to_string(), tx);

        // Fake Tydom answers with a 200 response tagged with that same transac-id.
        let frame = response_frame(200, "TID123", r#"{"ok":true}"#);
        server.send(Message::Text(frame)).await.expect("send response");

        let msg = timeout(Duration::from_secs(5), rx_resp)
            .await
            .expect("response must arrive within timeout")
            .expect("pump must resolve the waiting oneshot");
        assert_eq!(msg.transac_id.as_deref(), Some("TID123"));
        assert_eq!(msg.status, 200);
        assert!(msg.body.contains("\"ok\":true"), "response body routed intact");

        // The pending entry was consumed by the router.
        assert!(pending.lock().await.is_empty(), "pending entry removed after routing");
        handle.abort();
    }

    // ── Test 3: clean exit on Close ─────────────────────────────────────────────

    #[tokio::test]
    async fn pump_exits_cleanly_on_server_close() {
        let (mut server, client) = ws_pair().await;
        let (_writer, reader) = client.split();
        let (handle, _pending, _rx) = spawn_pump(reader);

        server.send(Message::Close(None)).await.expect("send close");

        let joined = timeout(Duration::from_secs(5), handle)
            .await
            .expect("pump must stop within timeout after server Close");
        assert!(joined.is_ok(), "pump task completed cleanly (no panic, no cancel)");
    }

    // ── Test 4: leak-fix regression (v1.0.195) — abort stops a blocked pump ──────

    #[tokio::test]
    async fn idle_pump_is_abortable() {
        // regression test for v1.0.195 — a silent/idle connection's pump must be
        // abortable, else it leaks the socket+task on every reconnect.
        //
        // The server sends NOTHING and stays open (held in scope below), so the pump
        // is blocked on `reader.next().await`. We call `handle.abort()` — exactly what
        // `disconnect()` does — and assert the blocked pump resolves as cancelled
        // within a bounded timeout (i.e. it does NOT hang forever).
        let (server, client) = ws_pair().await;
        let (_writer, reader) = client.split();
        let (handle, _pending, _rx) = spawn_pump(reader);

        handle.abort();

        let joined = timeout(Duration::from_secs(5), handle)
            .await
            .expect("an aborted pump must resolve, never hang");
        let err = joined.expect_err("aborted task yields a JoinError");
        assert!(err.is_cancelled(), "blocked pump was cancelled by abort()");

        // Keep the fake box alive until AFTER the abort, to prove the pump was blocked
        // on an open-but-silent connection (not stopped by a server-side close).
        drop(server);
    }

    // ── Test 5: cdata:eventAlarm push dispatch ──────────────────────────────────

    #[tokio::test]
    async fn cdata_event_alarm_push_reaches_callback() {
        // A cdata:eventAlarm frame (Format A) reaches the push_callback as a single
        // `("cdata:eventAlarm", {event:{name,zones}})` attribute — the shape
        // `push_router` consumes. Raw 0-based zone ids [0,1] are preserved by the pump
        // (push_router does the 1-based normalization downstream).
        let (mut server, client) = ws_pair().await;
        let (_writer, reader) = client.split();
        let (handle, _pending, mut rx) = spawn_pump(reader);

        let frame = event_alarm_frame(DEVICE_ID, ENDPOINT_ID, "marcheZone", &[0, 1]);
        server.send(Message::Text(frame)).await.expect("send cdata push");
        server.send(Message::Close(None)).await.expect("send close");

        let mut events: Vec<CbEvent> = Vec::new();
        while let Some(ev) = timeout(Duration::from_secs(5), rx.recv())
            .await
            .expect("callback channel must not hang")
        {
            events.push(ev);
        }
        assert_eq!(events.len(), 1, "one cdata:eventAlarm push → one callback");
        let (dev, ep, attrs) = events.pop().unwrap();
        assert_eq!(dev, DEVICE_ID);
        assert_eq!(ep, ENDPOINT_ID);
        assert_eq!(attrs.len(), 1);
        let (key, value) = &attrs[0];
        assert_eq!(key, "cdata:eventAlarm");
        assert_eq!(value["event"]["name"], Value::from("marcheZone"));
        assert_eq!(value["event"]["zones"][0]["id"], Value::from(0));

        timeout(Duration::from_secs(5), handle)
            .await
            .expect("pump must stop after Close")
            .expect("pump task must not panic");
    }
}
