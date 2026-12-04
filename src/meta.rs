//! Metadata-driven entities.
//!
//! The gateway describes every endpoint: `/devices/meta` lists each data point
//! (name, permission r/w/rw, type, enum values, range, unit, validity) and
//! `/devices/cmeta` lists each complex command (`cdata`) with its parameters.
//! The official Tydom app builds its screens from these two answers. Here each
//! declared data point and command becomes one Home Assistant entity, so the
//! bridge reads and writes everything the gateway offers, including device
//! types it has no dedicated code for.
//!
//! Safety rules, applied before anything is exposed:
//! - association / pairing (`modeAsso`), firmware forcing (`kernelDownloadForced`)
//!   and the raw arm commands (`alarmCmd`, `zoneCmd`) are never writable here:
//!   arming stays with the alarm panel entity and its refusal handling;
//! - `MAINTENANCE`, `PANIC` and `TEST` values are never offered as buttons;
//! - a write is checked against the metadata (enum value, range) before it leaves;
//! - command topics are subscribed with QoS 0 and retained messages are ignored,
//!   so nothing is replayed when the broker reconnects.

use serde_json::{json, Value};

/// How a data point's value is described by the gateway.
#[derive(Debug, Clone, PartialEq)]
pub enum AttrKind {
    Bool,
    Numeric { min: Option<f64>, max: Option<f64>, step: Option<f64> },
    Enum(Vec<String>),
    Text,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AttrMeta {
    pub name: String,
    /// "r", "w" or "rw".
    pub permission: String,
    pub kind: AttrKind,
    pub unit: Option<String>,
    pub validity: Option<String>,
}

impl AttrMeta {
    pub fn readable(&self) -> bool {
        self.permission.contains('r')
    }
    pub fn writable(&self) -> bool {
        self.permission.contains('w')
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct CmdParam {
    pub name: String,
    pub kind: AttrKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CmdMeta {
    pub name: String,
    pub permission: String,
    pub params: Vec<CmdParam>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct EndpointMeta {
    pub device_id: u64,
    pub endpoint_id: u64,
    pub attrs: Vec<AttrMeta>,
    pub cmds: Vec<CmdMeta>,
}

impl EndpointMeta {
    pub fn mqtt_id(&self) -> String {
        format!("{}_{}", self.device_id, self.endpoint_id)
    }
    pub fn attr(&self, name: &str) -> Option<&AttrMeta> {
        self.attrs.iter().find(|a| a.name == name)
    }
}

fn kind_of(m: &Value) -> AttrKind {
    if let Some(vals) = m.get("enum_values").and_then(|v| v.as_array()) {
        return AttrKind::Enum(vals.iter().filter_map(|v| v.as_str().map(String::from)).collect());
    }
    match m.get("type").and_then(|t| t.as_str()) {
        Some("boolean") => AttrKind::Bool,
        Some("numeric") => AttrKind::Numeric {
            min: m.get("min").and_then(|v| v.as_f64()),
            max: m.get("max").and_then(|v| v.as_f64()),
            step: m.get("step").and_then(|v| v.as_f64()),
        },
        _ => AttrKind::Text,
    }
}

/// Parse the answers to `GET /devices/meta` and `GET /devices/cmeta`.
pub fn parse(meta: &Value, cmeta: &Value) -> Vec<EndpointMeta> {
    let mut out: Vec<EndpointMeta> = Vec::new();
    for dev in meta.as_array().into_iter().flatten() {
        let Some(device_id) = dev.get("id").and_then(|v| v.as_u64()) else { continue };
        for ep in dev.get("endpoints").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(endpoint_id) = ep.get("id").and_then(|v| v.as_u64()) else { continue };
            let attrs = ep.get("metadata").and_then(|v| v.as_array()).into_iter().flatten()
                .filter_map(|m| Some(AttrMeta {
                    name: m.get("name")?.as_str()?.to_string(),
                    permission: m.get("permission").and_then(|p| p.as_str()).unwrap_or("r").to_string(),
                    kind: kind_of(m),
                    unit: m.get("unit").and_then(|u| u.as_str()).map(String::from),
                    validity: m.get("validity").and_then(|u| u.as_str()).map(String::from),
                }))
                .collect();
            out.push(EndpointMeta { device_id, endpoint_id, attrs, cmds: Vec::new() });
        }
    }
    for dev in cmeta.as_array().into_iter().flatten() {
        let Some(device_id) = dev.get("id").and_then(|v| v.as_u64()) else { continue };
        for ep in dev.get("endpoints").and_then(|v| v.as_array()).into_iter().flatten() {
            let Some(endpoint_id) = ep.get("id").and_then(|v| v.as_u64()) else { continue };
            let cmds: Vec<CmdMeta> = ep.get("cmetadata").and_then(|v| v.as_array()).into_iter().flatten()
                .filter_map(|c| Some(CmdMeta {
                    name: c.get("name")?.as_str()?.to_string(),
                    permission: c.get("permission").and_then(|p| p.as_str()).unwrap_or("r").to_string(),
                    params: c.get("parameters").and_then(|v| v.as_array()).into_iter().flatten()
                        .filter_map(|p| Some(CmdParam { name: p.get("name")?.as_str()?.to_string(), kind: kind_of(p) }))
                        .collect(),
                }))
                .collect();
            match out.iter_mut().find(|e| e.device_id == device_id && e.endpoint_id == endpoint_id) {
                Some(e) => e.cmds = cmds,
                None => out.push(EndpointMeta { device_id, endpoint_id, attrs: Vec::new(), cmds }),
            }
        }
    }
    out
}

// ── Entities ────────────────────────────────────────────────────────────────

/// What pressing / setting the entity sends to the gateway.
#[derive(Debug, Clone, PartialEq)]
pub enum Write {
    /// `PUT /devices/{d}/endpoints/{e}/data` with `[{name, value}]`; `value`
    /// fixed for a button, taken from the MQTT payload otherwise.
    Data { attr: String, value: Option<Value> },
    /// `PUT …/cdata?name={cmd}` with the alarm code as `pwd` plus `extra`.
    Cdata { cmd: String, extra: serde_json::Map<String, Value> },
}

#[derive(Debug, Clone, PartialEq)]
pub struct EntitySpec {
    /// Unique per endpoint: the attribute name, or `cmd` / `attr_VALUE` for buttons.
    pub key: String,
    /// HA component: sensor, binary_sensor, number, select, switch, button.
    pub component: &'static str,
    pub name: String,
    /// Extra discovery fields (unit, device_class, options, min/max/step…).
    pub extra: Value,
    pub enabled_by_default: bool,
    /// Data point whose pushes feed this entity's state.
    pub state_attr: Option<String>,
    pub write: Option<Write>,
}

/// Data points never written from here.
const NEVER_WRITE: &[&str] = &["modeAsso"];
/// Commands never offered.
const NEVER_CMD: &[&str] = &["kernelDownloadForced", "alarmCmd", "zoneCmd", "partCmd"];
/// Values never offered as a button.
const NEVER_VALUE: &[&str] = &["MAINTENANCE", "PANIC", "TEST", "ASSO_START", "ASSO_DELETE"];

/// Data points a dedicated entity of the bridge already shows (cover, alarm
/// panel, their child sensors): created disabled, to keep the device page clean.
fn already_shown(attr: &str) -> bool {
    matches!(attr,
        "position" | "positionCmd" | "level" | "levelCmd" | "battDefect" | "obstacleDefect"
        | "thermicDefect" | "intrusion" | "onFavPos" | "alarmState" | "alarmMode")
}

fn ha_unit(unit: &str) -> Option<&'static str> {
    match unit {
        "degC" => Some("°C"),
        "%" => Some("%"),
        "W" => Some("W"),
        "Wh" => Some("Wh"),
        "kWh" => Some("kWh"),
        "VA" => Some("VA"),
        "V" => Some("V"),
        "A" => Some("A"),
        "s" => Some("s"),
        "min" => Some("min"),
        "ppm" => Some("ppm"),
        "lux" => Some("lx"),
        "dB" => Some("dB"),
        _ => None,
    }
}

fn binary_class(attr: &str) -> Option<&'static str> {
    let a = attr.to_ascii_lowercase();
    if a.contains("batt") { return Some("battery"); }
    if a.contains("autoprotect") { return Some("tamper"); }
    if a.contains("smoke") { return Some("smoke"); }
    if a.contains("water") { return Some("moisture"); }
    if a == "intrusion" || a.contains("intrusiondetect") { return Some("safety"); }
    if a.contains("defect") || a.contains("technical") || a.contains("issue") { return Some("problem"); }
    None
}

/// Readable name from a camelCase data point: "upDefect" → "Up defect".
pub fn label(attr: &str) -> String {
    let mut s = String::new();
    for (i, c) in attr.chars().enumerate() {
        if i == 0 {
            s.extend(c.to_uppercase());
        } else if c.is_ascii_uppercase() {
            s.push(' ');
            s.extend(c.to_lowercase());
        } else if c.is_ascii_digit() && !s.ends_with(|p: char| p.is_ascii_digit()) {
            s.push(' ');
            s.push(c);
        } else {
            s.push(c);
        }
    }
    s
}

/// Every entity for one endpoint, in metadata order.
pub fn entities(ep: &EndpointMeta) -> Vec<EntitySpec> {
    let mut out = Vec::new();
    for a in &ep.attrs {
        let shown = already_shown(&a.name);
        let can_write = a.writable() && !NEVER_WRITE.contains(&a.name.as_str());
        let unit = a.unit.as_deref().and_then(ha_unit);
        match (&a.kind, a.readable(), can_write) {
            // Read-write: one control that also shows the state.
            (AttrKind::Bool, true, true) => out.push(EntitySpec {
                key: a.name.clone(), component: "switch", name: label(&a.name),
                extra: json!({"payload_on": "true", "payload_off": "false", "state_on": "true", "state_off": "false"}),
                enabled_by_default: !shown, state_attr: Some(a.name.clone()),
                write: Some(Write::Data { attr: a.name.clone(), value: None }),
            }),
            (AttrKind::Numeric { min, max, step }, true, true) => out.push(EntitySpec {
                key: a.name.clone(), component: "number", name: label(&a.name),
                extra: json!({"min": min.unwrap_or(0.0), "max": max.unwrap_or(100.0), "step": step.unwrap_or(1.0),
                              "unit_of_measurement": unit, "mode": "box"}),
                enabled_by_default: !shown, state_attr: Some(a.name.clone()),
                write: Some(Write::Data { attr: a.name.clone(), value: None }),
            }),
            (AttrKind::Enum(vals), true, true) => out.push(EntitySpec {
                key: a.name.clone(), component: "select", name: label(&a.name),
                extra: json!({"options": vals.iter().filter(|v| !NEVER_VALUE.contains(&v.as_str())).collect::<Vec<_>>()}),
                enabled_by_default: !shown, state_attr: Some(a.name.clone()),
                write: Some(Write::Data { attr: a.name.clone(), value: None }),
            }),
            // Write-only enum: one button per value (FAVORIT1, START, UP_SLOW…).
            (AttrKind::Enum(vals), false, true) => {
                for v in vals.iter().filter(|v| !NEVER_VALUE.contains(&v.as_str())) {
                    out.push(EntitySpec {
                        key: format!("{}_{}", a.name, v), component: "button",
                        name: format!("{} {}", label(&a.name), v.to_lowercase().replace('_', " ")),
                        extra: json!({}), enabled_by_default: !shown, state_attr: None,
                        write: Some(Write::Data { attr: a.name.clone(), value: Some(json!(v)) }),
                    });
                }
            }
            (_, false, _) => {} // write-only number/text: no safe button to offer
            // Read-only.
            (AttrKind::Bool, true, false) => out.push(EntitySpec {
                key: a.name.clone(), component: "binary_sensor", name: label(&a.name),
                extra: json!({"device_class": binary_class(&a.name), "payload_on": "true", "payload_off": "false",
                              "entity_category": "diagnostic"}),
                enabled_by_default: !shown, state_attr: Some(a.name.clone()), write: None,
            }),
            (AttrKind::Numeric { .. }, true, false) => out.push(EntitySpec {
                key: a.name.clone(), component: "sensor", name: label(&a.name),
                extra: json!({"unit_of_measurement": unit,
                              "device_class": if unit == Some("°C") { Some("temperature") } else { None },
                              "state_class": "measurement"}),
                enabled_by_default: !shown, state_attr: Some(a.name.clone()), write: None,
            }),
            (AttrKind::Enum(vals), true, false) => out.push(EntitySpec {
                key: a.name.clone(), component: "sensor", name: label(&a.name),
                extra: json!({"device_class": "enum", "options": vals}),
                enabled_by_default: !shown, state_attr: Some(a.name.clone()), write: None,
            }),
            (AttrKind::Text, true, false) => out.push(EntitySpec {
                key: a.name.clone(), component: "sensor", name: label(&a.name), extra: json!({}),
                enabled_by_default: !shown, state_attr: Some(a.name.clone()), write: None,
            }),
            (AttrKind::Text, true, true) => {}
        }
    }
    for c in &ep.cmds {
        if !c.permission.contains('w') || NEVER_CMD.contains(&c.name.as_str()) {
            continue;
        }
        let others: Vec<&CmdParam> = c.params.iter().filter(|p| p.name != "pwd").collect();
        match others.as_slice() {
            // Code only (ackEventCmd, authentCmd): one button.
            [] => out.push(EntitySpec {
                key: c.name.clone(), component: "button", name: label(&c.name), extra: json!({}),
                enabled_by_default: true, state_attr: None,
                write: Some(Write::Cdata { cmd: c.name.clone(), extra: serde_json::Map::new() }),
            }),
            // One small numeric parameter (irvCmd irvId 1..4): one button per value.
            [p] => {
                if let AttrKind::Numeric { min: Some(lo), max: Some(hi), .. } = p.kind {
                    if hi - lo <= 8.0 {
                        for n in (lo as i64)..=(hi as i64) {
                            let mut extra = serde_json::Map::new();
                            extra.insert(p.name.clone(), json!(n));
                            out.push(EntitySpec {
                                key: format!("{}_{}", c.name, n), component: "button",
                                name: format!("{} {}", label(&c.name), n), extra: json!({}),
                                enabled_by_default: false, state_attr: None,
                                write: Some(Write::Cdata { cmd: c.name.clone(), extra }),
                            });
                        }
                    }
                }
            }
            _ => {} // several parameters: not a button
        }
    }
    out
}

/// Check a value from MQTT against the metadata and turn it into the JSON the
/// gateway expects. `None` = refused (out of range, unknown value, forbidden).
pub fn validate(a: &AttrMeta, payload: &str) -> Option<Value> {
    if !a.writable() || NEVER_WRITE.contains(&a.name.as_str()) {
        return None;
    }
    let p = payload.trim();
    match &a.kind {
        AttrKind::Bool => match p.to_ascii_lowercase().as_str() {
            "true" | "on" | "1" => Some(json!(true)),
            "false" | "off" | "0" => Some(json!(false)),
            _ => None,
        },
        AttrKind::Numeric { min, max, .. } => {
            let v: f64 = p.parse().ok()?;
            if min.is_some_and(|m| v < m) || max.is_some_and(|m| v > m) {
                return None;
            }
            Some(if v.fract() == 0.0 { json!(v as i64) } else { json!(v) })
        }
        AttrKind::Enum(vals) => {
            (vals.iter().any(|v| v == p) && !NEVER_VALUE.contains(&p)).then(|| json!(p))
        }
        AttrKind::Text => None,
    }
}

/// While a smoke detector reports smoke (fire reflex, law S1 bis), only orders
/// that open are let through: anything else could close a cover or move it
/// away from fully open.
pub fn allowed_during_smoke(attr: &str, value: &Value) -> bool {
    match attr {
        "positionCmd" => matches!(value.as_str(), Some("UP") | Some("UP_SLOW")),
        "position" => value.as_f64().is_some_and(|p| p >= 100.0),
        _ => false,
    }
}

/// MQTT state payload for a data point value.
pub fn state_payload(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Null => "None".to_string(),
        other => other.to_string(),
    }
}

/// Discovery topic and config for one entity.
pub fn discovery(prefix: &str, ep: &EndpointMeta, e: &EntitySpec) -> (String, Value) {
    let id = ep.mqtt_id();
    let uid = format!("{}_meta_{}_{}", prefix, id, e.key);
    let base = format!("{}/meta/{}/{}", prefix, id, e.key);
    let mut cfg = json!({
        "name": e.name,
        "unique_id": uid,
        "object_id": uid,
        "enabled_by_default": e.enabled_by_default,
        "availability_topic": format!("{}/status", prefix),
        "device": {"identifiers": id},
    });
    let obj = cfg.as_object_mut().expect("object");
    if let Some(attr) = &e.state_attr {
        obj.insert("state_topic".into(), json!(format!("{}/meta/{}/{}/state", prefix, id, attr)));
    }
    if e.write.is_some() {
        obj.insert("command_topic".into(), json!(format!("{}/set", base)));
        if e.component == "button" {
            obj.insert("payload_press".into(), json!("PRESS"));
        }
    }
    if let Some(extra) = e.extra.as_object() {
        for (k, v) in extra {
            if !v.is_null() {
                obj.insert(k.clone(), v.clone());
            }
        }
    }
    (format!("homeassistant/{}/{}/{}/config", e.component, prefix, uid).to_lowercase(), cfg)
}


// ── Runtime: load, publish, command ────────────────────────────────────────

use std::sync::Arc;

/// Read `/devices/meta` and `/devices/cmeta`, keep them in the bridge and
/// publish the discovery of every entity. Called once per Tydom session.
pub async fn load(
    tydom: &crate::tydom::TydomApi,
    bridge: &crate::bridge::Bridge,
    publisher: &crate::mqtt::MqttPublisher,
) -> Result<usize, String> {
    let meta = tydom.get("/devices/meta").await.map_err(|e| e.to_string())?.body.unwrap_or(Value::Null);
    let cmeta = tydom.get("/devices/cmeta").await.map_err(|e| e.to_string())?.body.unwrap_or(Value::Null);
    let parsed = parse(&meta, &cmeta);
    let prefix = publisher.topic_prefix().to_string();
    let mut count = 0;
    for ep in &parsed {
        for e in entities(ep) {
            let (topic, cfg) = discovery(&prefix, ep, &e);
            if publisher.publish_raw(&topic, &cfg.to_string()).await.is_ok() {
                count += 1;
            }
        }
    }
    *bridge.meta.write().unwrap_or_else(|e| e.into_inner()) = parsed;
    Ok(count)
}

/// True if the gateway declared this data point (or nothing is loaded yet:
/// before the metadata, nothing can be called unknown).
pub fn is_declared(bridge: &crate::bridge::Bridge, device_id: u64, endpoint_id: u64, name: &str) -> bool {
    let metas = bridge.meta.read().unwrap_or_else(|e| e.into_inner());
    metas.is_empty() || metas.iter().any(|ep| ep.device_id == device_id && ep.endpoint_id == endpoint_id && ep.attr(name).is_some())
}

/// Publish the state of a data point, if the gateway declared it.
pub async fn publish_state(
    bridge: &crate::bridge::Bridge,
    publisher: &crate::mqtt::MqttPublisher,
    device_id: u64,
    endpoint_id: u64,
    name: &str,
    value: &Value,
) {
    let known = bridge.meta.read().unwrap_or_else(|e| e.into_inner()).iter()
        .any(|ep| ep.device_id == device_id && ep.endpoint_id == endpoint_id && ep.attr(name).is_some_and(|a| a.readable()));
    if known {
        let topic = format!("{}/meta/{}_{}/{}/state", publisher.topic_prefix(), device_id, endpoint_id, name);
        let _ = publisher.publish_raw(&topic, &state_payload(value)).await;
    }
}

/// A command on `{prefix}/meta/{device}_{endpoint}/{key}/set`. Returns false if
/// the topic is not a metadata topic. Retained messages are never executed.
pub async fn handle_command(
    tydom: &Arc<crate::tydom::TydomApi>,
    bridge: &crate::bridge::Bridge,
    prefix: &str,
    topic: &str,
    payload: &str,
    retain: bool,
) -> bool {
    let Some(rest) = topic.strip_prefix(&format!("{}/meta/", prefix)) else { return false };
    let parts: Vec<&str> = rest.split('/').collect();
    let [id, key, "set"] = parts.as_slice() else { return true };
    if retain {
        log::warn!("meta: retained command on {} ignored", topic);
        return true;
    }
    let Some((d, e)) = id.split_once('_') else { return true };
    let (Ok(device_id), Ok(endpoint_id)) = (d.parse::<u64>(), e.parse::<u64>()) else { return true };
    let (spec, attr) = {
        let metas = bridge.meta.read().unwrap_or_else(|e| e.into_inner());
        let Some(ep) = metas.iter().find(|m| m.device_id == device_id && m.endpoint_id == endpoint_id) else {
            log::warn!("meta: {} is not a known endpoint", id);
            return true;
        };
        let spec = entities(ep).into_iter().find(|s| s.key == *key);
        let attr = spec.as_ref().and_then(|s| match &s.write {
            Some(Write::Data { attr, .. }) => ep.attr(attr).cloned(),
            _ => None,
        });
        (spec, attr)
    };
    let Some(spec) = spec else {
        log::warn!("meta: {} has no entity {}", id, key);
        return true;
    };
    // Fire reflex (law S1 bis): while there is smoke, only opening orders leave.
    if bridge.fire.blocks_closing() {
        let value = match &spec.write {
            Some(Write::Data { value: Some(v), .. }) => Some(v.clone()),
            Some(Write::Data { value: None, .. }) => attr.as_ref().and_then(|a| validate(a, payload)),
            _ => None,
        };
        let name = match &spec.write { Some(Write::Data { attr, .. }) => attr.as_str(), _ => "" };
        if !value.is_some_and(|v| allowed_during_smoke(name, &v)) {
            log::warn!("meta: {} {} refused — smoke present (S1 bis)", id, key);
            return true;
        }
    }
    match spec.write {
        Some(Write::Data { attr: name, value: Some(fixed) }) => {
            log::info!("meta: {} {} = {} (button)", id, name, fixed);
            if let Err(err) = tydom.set_data(device_id, endpoint_id, &name, fixed).await {
                log::warn!("meta: {} {} failed: {}", id, name, err);
            }
        }
        Some(Write::Data { attr: name, value: None }) => {
            match attr.as_ref().and_then(|a| validate(a, payload)) {
                Some(v) => {
                    log::info!("meta: {} {} = {}", id, name, v);
                    if let Err(err) = tydom.set_data(device_id, endpoint_id, &name, v).await {
                        log::warn!("meta: {} {} failed: {}", id, name, err);
                    }
                }
                None => log::warn!("meta: {} {} = {:?} refused by the metadata", id, name, payload),
            }
        }
        Some(Write::Cdata { cmd, extra }) => {
            let mut body = extra.clone();
            body.insert("pwd".into(), json!(bridge.alarm_config.pin));
            let url = format!("/devices/{}/endpoints/{}/cdata?name={}", device_id, endpoint_id, cmd);
            log::info!("meta: {} cdata {} {:?}", id, cmd, extra);
            if let Err(err) = tydom.put(&url, Value::Object(body)).await {
                log::warn!("meta: {} cdata {} failed: {}", id, cmd, err);
            }
        }
        None => {}
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shutter() -> EndpointMeta {
        let meta = json!([{"id": 10, "endpoints": [{"id": 20, "metadata": [
            {"name": "positionCmd", "permission": "w", "type": "string",
             "enum_values": ["DOWN", "UP", "STOP", "FAVORIT1", "FAVORIT2", "UP_SLOW", "DOWN_SLOW"]},
            {"name": "position", "permission": "rw", "type": "numeric", "min": 0, "max": 100, "step": 1, "unit": "%"},
            {"name": "recFav", "permission": "w", "type": "string", "enum_values": ["FAVORIT1", "FAVORIT2"]},
            {"name": "upDefect", "permission": "r", "type": "boolean", "unit": "boolean"},
            {"name": "localisation", "permission": "w", "type": "string", "enum_values": ["START"]},
            {"name": "modeAsso", "permission": "w", "type": "string", "enum_values": ["START"]}
        ]}]}]);
        parse(&meta, &json!([])).remove(0)
    }

    fn alarm() -> EndpointMeta {
        let meta = json!([{"id": 1, "endpoints": [{"id": 2, "metadata": [
            {"name": "gsmLevel", "permission": "r", "type": "numeric", "min": 0, "max": 15},
            {"name": "irv1State", "permission": "r", "type": "string", "enum_values": ["AVAILABLE", "UNAVAILABLE", "LOCKED"]},
            {"name": "systAutoProtect", "permission": "r", "type": "boolean"}
        ]}]}]);
        let cmeta = json!([{"id": 1, "endpoints": [{"id": 2, "cmetadata": [
            {"name": "alarmCmd", "permission": "w", "parameters": [{"name": "pwd"}, {"name": "value", "enum_values": ["ON"]}]},
            {"name": "ackEventCmd", "permission": "w", "parameters": [{"name": "pwd", "type": "hexstring"}]},
            {"name": "irvCmd", "permission": "w", "parameters": [{"name": "irvId", "type": "numeric", "min": 1, "max": 4}, {"name": "pwd"}]},
            {"name": "histo", "permission": "r", "parameters": [{"name": "type"}]},
            {"name": "kernelDownloadForced", "permission": "w", "parameters": [{"name": "pwd"}]}
        ]}]}]);
        parse(&meta, &cmeta).remove(0)
    }

    #[test]
    fn every_shutter_value_becomes_a_button_except_pairing() {
        let keys: Vec<String> = entities(&shutter()).into_iter().map(|e| e.key).collect();
        for k in ["positionCmd_UP_SLOW", "positionCmd_FAVORIT2", "recFav_FAVORIT1", "localisation_START", "upDefect", "position"] {
            assert!(keys.contains(&k.to_string()), "missing {k}");
        }
        assert!(!keys.iter().any(|k| k.starts_with("modeAsso")), "pairing must never be exposed");
    }

    #[test]
    fn alarm_commands_keep_arming_out() {
        let keys: Vec<String> = entities(&alarm()).into_iter().map(|e| e.key).collect();
        assert!(keys.contains(&"ackEventCmd".to_string()));
        assert!(keys.contains(&"irvCmd_1".to_string()) && keys.contains(&"irvCmd_4".to_string()));
        assert!(keys.contains(&"gsmLevel".to_string()) && keys.contains(&"irv1State".to_string()));
        for k in ["alarmCmd", "kernelDownloadForced", "histo"] {
            assert!(!keys.iter().any(|x| x.starts_with(k)), "{k} must not be exposed");
        }
    }

    #[test]
    fn writes_are_checked_against_metadata() {
        let s = shutter();
        assert_eq!(validate(s.attr("position").unwrap(), "42"), Some(json!(42)));
        assert_eq!(validate(s.attr("position").unwrap(), "101"), None);
        assert_eq!(validate(s.attr("positionCmd").unwrap(), "UP_SLOW"), Some(json!("UP_SLOW")));
        assert_eq!(validate(s.attr("positionCmd").unwrap(), "OPEN"), None);
        assert_eq!(validate(s.attr("modeAsso").unwrap(), "START"), None);
        assert_eq!(validate(s.attr("upDefect").unwrap(), "true"), None, "read-only");
    }

    #[test]
    fn discovery_attaches_to_the_existing_device() {
        let s = shutter();
        let e = entities(&s).into_iter().find(|e| e.key == "upDefect").unwrap();
        let (topic, cfg) = discovery("tydombridge", &s, &e);
        assert_eq!(topic, "homeassistant/binary_sensor/tydombridge/tydombridge_meta_10_20_updefect/config");
        assert_eq!(cfg["device"]["identifiers"], "10_20");
        assert_eq!(cfg["state_topic"], "tydombridge/meta/10_20/upDefect/state");
        assert_eq!(cfg["device_class"], "problem");
    }

    #[test]
    fn smoke_lets_only_opening_orders_through() {
        assert!(allowed_during_smoke("positionCmd", &json!("UP")));
        assert!(allowed_during_smoke("positionCmd", &json!("UP_SLOW")));
        assert!(allowed_during_smoke("position", &json!(100)));
        for (a, v) in [("positionCmd", json!("DOWN")), ("positionCmd", json!("STOP")), ("positionCmd", json!("FAVORIT1")),
                       ("position", json!(99)), ("recFav", json!("FAVORIT1")), ("localisation", json!("START"))] {
            assert!(!allowed_during_smoke(a, &v), "{a}={v} must be refused during smoke");
        }
    }

    #[test]
    fn labels_read_well() {
        assert_eq!(label("upDefect"), "Up defect");
        assert_eq!(label("irv1State"), "Irv 1 state");
        assert_eq!(label("ackEventCmd"), "Ack event cmd");
    }
}
