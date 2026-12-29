# Tydom Protocol — Complete Reference

Documentation of communications between TydomBridge and the Delta Dore Tydom box,
based on analysis of tydom2mqtt, node-tydom-client, hass-deltadore-tydom-component,
and direct observations (v1.0.42).

---

## Connection

### Transport

- **Protocol**: WebSocket over TLS (port 443)
- **Local host**: `192.168.x.x:443` (Tydom box IP)
- **Cloud host**: `mediation.tydom.com:443`
- **TLS**: SSL_OP_LEGACY_SERVER_CONNECT required in local mode (older-generation TLS box)
- **Certificate verification**: disabled (`SSL_VERIFY_NONE`)

### Authentication — HTTP Digest (RFC 7616)

The connection happens in 3 phases:

**Phase 1 — Auth challenge (simple HTTP GET)**
```
GET /mediation/client?mac=<MAC>&appli=1 HTTP/1.1
→ 401 Unauthorized + WWW-Authenticate: Digest realm="...", nonce="...", qop="auth"
```

**Phase 2 — Digest header calculation**
```
HA1 = MD5("<MAC>:<realm>:<password>")
HA2 = MD5("GET:/mediation/client?mac=<MAC>&appli=1")
response = MD5("<HA1>:<nonce>:<nc>:<cnonce>:<qop>:<HA2>")
```
The username is the **box MAC** (e.g. `001a25xxxxxx`), the password is the **Tydom password**.

**Phase 3 — WebSocket upgrade with Authorization**
```
GET /mediation/client?mac=<MAC>&appli=1 HTTP/1.1
Upgrade: websocket
Connection: Upgrade
Authorization: Digest username="<MAC>", ...
```

### HTTP-over-WebSocket

Tydom encapsulates HTTP messages in WebSocket Binary frames.
Format: a classic HTTP message (request or response) sent as a binary payload.

In remote mode (cloud), requests are prefixed with `\x02` (STX byte).

### Multiplexing — Transac-Id

Each request includes a `Transac-Id: <timestamp><counter>` header to match
the response. Push notifications (asynchronous Tydom PUTs) have no Transac-Id.

**Single-connection architecture**: the Tydom box is a small device that supports
only one WebSocket connection. TydomBridge therefore uses a single connection with
two logical "channels" via the read/write split:
- **Writer**: sends HTTP-over-WebSocket requests
- **Reader** (message pump): reads ALL incoming messages and routes them:
  - Response with known `Transac-Id` → forwarded to the pending `request()` via oneshot channel
  - `PUT /devices/.../data` without Transac-Id → push callback → store update

### Chunked Transfer Encoding

Tydom responses may use chunked encoding. The client must parse
and strip chunk headers (`<hex_size>\r\n<data>\r\n`) from the body.

---

## Tydom REST API (over WebSocket)

### Reading all devices

```
GET /devices/data
→ [{id, name, endpoints: [{id, error, data: [{name, validity, value}]}]}]
```

### Config / endpoint names

```
GET /configs/file
→ {endpoints: [{id_device, id_endpoint, name, ...}]}
```

### Device command — data

```
PUT /devices/{device_id}/endpoints/{endpoint_id}/data
Content-Type: application/json
[{"name": "<data_point>", "value": "<value>"}]
```

### Device command — cdata (complex commands)

```
PUT /devices/{device_id}/endpoints/{endpoint_id}/cdata?name=<cmd_name>
Content-Type: application/json
{...body...}
```

---

## Push Notifications (real time)

The Tydom box sends real-time push notifications over the persistent WebSocket.
Format: `PUT /devices/{device_id}/endpoints/{endpoint_id}/data HTTP/1.1`
with the same body as GET responses.

**Triggers**: physical movement of a shutter, alarm state change, etc.

TydomBridge maintains a dedicated WebSocket connection for these push notifications,
with automatic reconnection (backoff 2s → max 30s locally).

---

## Commands by device type

### Shutters / Blinds (WindowCovering)

| Data Point | Type | Values | Description |
|------------|------|---------|-------------|
| `position` | 0-100 | int | Position (0=closed, 100=open) — **direct command** |
| `positionCmd` | string | `UP`, `DOWN`, `STOP` | Movement command |
| `slope` | 0-100 | int | Tilt (venetian blinds) |
| `obstacleDefect` | bool | — | Obstacle detection |

```json
// Go to 50%
[{"name": "position", "value": "50"}]

// Stop
[{"name": "positionCmd", "value": "STOP"}]
```

> **Important**: `positionCmd` does NOT accept a numeric value.
> Always use `position` for a numeric value.

### Dimmable lights (DimmableLight)

| Data Point | Type | Description |
|------------|------|-------------|
| `level` | 0-100 | Brightness (0=off, 100=full) |
| `levelCmd` | string | Last command |

```json
[{"name": "level", "value": "75"}]
```

### ON/OFF lights and plugs (OnOffLight / OnOffPluginUnit)

```json
[{"name": "level", "value": "100"}]  // ON
[{"name": "level", "value": "0"}]    // OFF
// or for plugs:
[{"name": "plugCmd", "value": "ON"}]
[{"name": "plugCmd", "value": "OFF"}]
```

### Gates / Garage doors (GarageDoor)

```json
[{"name": "levelCmd", "value": "ON"}]   // Open
[{"name": "levelCmd", "value": "OFF"}]  // Close
[{"name": "levelCmd", "value": "STOP"}] // Stop
```

### Automatic doors / Intercom (DoorLock)

```json
[{"name": "podPosition", "value": "OPEN"}]
[{"name": "podPosition", "value": "CLOSE"}]
```

### Thermostats

| Data Point | Type | Values | Description |
|------------|------|---------|-------------|
| `setpoint` | float | 8.0-30.0 | Temperature setpoint |
| `temperature` | float | read-only | Ambient temperature |
| `hvacMode` | string | `NORMAL`, `STOP`, `ANTI_FROST` | Operating mode |
| `thermicLevel` | string | `ANTI_FROST`, `ECO`, `MODERATO`, `MEDIO`, `COMFORT`, `STOP` | Thermal level |
| `authorization` | string | `HEATING`, `STOP` | Heating authorization |

```json
// Setpoint 21°C
[{"name": "setpoint", "value": "21.5"}]

// Eco mode
[{"name": "thermicLevel", "value": "ECO"}]
```

### Alarm (AlarmPanel)

#### Read states (push/poll)

| Field | Values | Description |
|-------|---------|-------------|
| `alarmMode` | `OFF`, `ON`, `ZONE`, `PART`, `MAINTENANCE` | Arming mode |
| `alarmState` | `OFF`, `ON`, `DELAYED`, `QUIET`, `ALARM` | Current state |
| `alarmSOS` | bool | **SOS active** — absolute priority → HA `triggered` even if alarmMode=OFF |
| `zone1State`…`zone8State` | `ON`, `OFF`, `UNUSED` | State per zone (modern system) |
| `part1State`…`part4State` | `ON`, `OFF`, `UNUSED` | State per partition (legacy system, CTX60) |
| `systOpenIssue` | bool | System opening problem |

**alarmMode → HA state mapping** (decreasing priority):

| alarmMode | alarmState | HA state |
|-----------|-----------|----------|
| any | (if `alarmSOS=true`) | `triggered` |
| any | `ON`, `QUIET`, `ALARM` | `triggered` |
| any | `DELAYED` | `pending` |
| `ON`, `VACATION`, `CUSTOM` | `OFF` | `armed_away` |
| `ZONE`, `PART`, `HOME_ARM` | `OFF` | zone-based ↓ |
| `NIGHT_ARM` | `OFF` | `armed_night` (direct, no zones) |
| `OFF`, `MAINTENANCE` | `OFF` | `disarmed` (MAINTENANCE → entity unavailable in HA) |

**Zone-based HA state (v1.0.151+)** — for `alarmMode=ZONE` only:

`alarmMode=ZONE` does not distinguish armed_home from armed_night.
The decision is made by comparing active zones (`zone1State`…`zone8State`) with the config:

| Active zones | Config comparison | HA state |
|---|---|---|
| exactly `zones_home` | match | `armed_home` |
| exactly `zones_night` | match | `armed_night` |
| other known combination | no match | `armed_custom_bypass` |
| empty zones (push not yet received) | fallback | `armed_home` |

Config (env vars): `ALARM_ZONES_HOME=1` → `zones_home=[1]`; `ALARM_ZONES_NIGHT=1,2` → `zones_night=[1,2]`.

**cdata events (eventAlarm)** — format `{ "event": { "name": "<type>", "zones": [...] } }`:

| event.name | Description | Zone IDs |
|-----------|-------------|----------|
| `arret` | Disarm | — |
| `marcheTotale` | Full arming (away) | — |
| `marcheZone` | Partial arming | 0-based in the event → +1 for config comparison |
| `preAlarm` | Entry delay (`DELAYED`) | — |
| `intrusion` | Intrusion detected (`triggered`) | — |

> **⚠ Zone IDs**: in `marcheZone` events, Tydom sends **0-based** IDs (`{"id": 0}` = zone 1). The `ALARM_ZONES_HOME/NIGHT` config uses **1-based** IDs. The bridge normalizes automatically.

#### Commands

**Full arming (away)**
```
PUT /cdata?name=alarmCmd
{"value": "ON", "pwd": "<code>"}
```

**Disarm**
```
PUT /cdata?name=alarmCmd
{"value": "OFF", "pwd": "<code>"}
```

**Panic**
```
PUT /cdata?name=alarmCmd
{"value": "PANIC", "pwd": "<code>"}
```

**Partial arming (zones)**
```
PUT /cdata?name=zoneCmd
{"value": "ON", "pwd": "<code>", "zones": [1, 2]}
```
> `zones` is a **JSON array** of integers. Supports multiple zones in a single call (e.g. `[1,2]` to arm zones 1 and 2 simultaneously). Format confirmed by homebridge-tydom (non-legacy) and official app capture.

**Event ACK / reset**
```
PUT /cdata?name=ackEventCmd
{"pwd": "<code>"}
```

#### Event history (`histo`, read-only)

Confirmed in the alarm endpoint's `cmeta` (MITM capture of the official app) and implemented in
[`hass-deltadore-tydom-component`](https://github.com/CyrilP/hass-deltadore-tydom-component)
(`tydom_client.py::get_historic_cdata` + `tydom_devices.py::get_events`/`_format_alarm_event`).

**Request**
```
GET /devices/<id>/endpoints/<id>/cdata?name=histo&type=<TYPE>&indexStart=<N>&nbElem=<N>
```

| Parameter | Type / values | Description |
|-----------|---------------|-------------|
| `type` | `ALL`, `EVENTS`, `UNACKED_EVENTS`, `OPEN_ISSUES`, `ON_OFF`, … (depending on firmware) | History type filter |
| `indexStart` | numeric (0-1023 depending on model) | Pagination offset |
| `nbElem` | numeric (1-50 or 1-1024 depending on model) | Number of items to return |

**Response** — one item per history entry:
```json
{
  "name": "histo",
  "parameters": {"type": "<TYPE>", "nbElem": 10, "indexStart": 0},
  "values": {
    "step": 0,
    "nbElemTot": 1,
    "index": 0,
    "event": {
      "name": "<event_name>",
      "date": "<ISO8601>",
      "zones": [...],
      "accessCode": {"nameCustom": "<...>"},
      "product": {"nameCustom": "<...>", "nameStd": "<...>", "number": "<...>", "typeLong": "<...>"}
    }
  }
}
```

→ Each event contains: name (same values as `eventAlarm` pushes —
`arret`/`marcheTotale`/`marcheZone`/`intrusion`/…), date, concerned zones,
access code used (with its custom name) and the triggering product.
Allows reconstructing the complete history without depending on the real-time stream
(useful in addition to `audit_log.rs`, which captures only events seen
live since bridge startup).

#### HAP ↔ Tydom mapping

| HAP SecuritySystemTargetState | Tydom command |
|-------------------------------|---------------|
| 0 = StayArm (home) | `zoneCmd ON` with HOME config zones |
| 1 = AwayArm (away) | `alarmCmd ON` |
| 2 = NightArm | `zoneCmd ON` with NIGHT config zones |
| 3 = Disarmed | `alarmCmd OFF` |

---

## Keepalive and updates

### Single-connection architecture (v1.0.42+)

TydomBridge uses **one WebSocket connection**:

- **`POST /refresh/all` every 30s** (keepalive)
  - Keeps the TCP connection active
  - Causes Tydom to push fresh state for ALL devices via the pump
  - The `200 OK` response confirms the connection is alive
  - If timeout → disconnect and automatic reconnect (backoff 2s → 30s)

- **Message pump** (background task on the same connection)
  - Receives all incoming WebSocket messages
  - Routes by `Transac-Id`: responses to pending requests
  - `PUT /devices/.../data` without match → `update_from_tydom_push()` → HAP EVENT push

> **Why `POST /refresh/all` and not WS Ping?**
> The Tydom box is a small device. A standard WS Ping only keeps TCP open
> but does not refresh device states. `POST /refresh/all` does both.

### Startup sequence

```
1. connect() → TLS + Digest Auth + WebSocket upgrade → split(writer, reader)
2. spawn message_pump(reader) ← starts listening immediately
3. GET /configs/file         → device names (routed by transac-id)
4. POST /refresh/all         → Tydom refreshes its internal state
5. GET /devices/data         → read complete initial state (6 kB typically)
6. load_devices()            → DeviceStore filled → HomeKit sees the 9 accessories
7. loop: every 30s POST /refresh/all (keepalive + push updates)
```

### Path of a real-time update

```
Shutter moves physically
  → Tydom box push: PUT /devices/{id}/endpoints/{ep}/data [{name:"position",value:"75"}]
  → message pump receives (no transac-id → no pending match)
  → handle_push_notification() → bridge.update_from_tydom_push()
  → DeviceStore updated → DeviceEvent::DeviceUpdated
  → HapConn.build_hap_event() → EVENT/1.0 200 OK to subscribed clients
  → Apple Home / Home Assistant sees the update in <1s
```

---

## Environment variables

| Variable | Default | Description |
|----------|--------|-------------|
| `TYDOM_MAC` | — | Tydom box MAC |
| `TYDOM_PASSWORD` | — | Tydom password |
| `TYDOM_LOCAL_IP` | — | Box local IP |
| `TYDOM_CONNECTION_MODE` | `local` | `local` / `cloud` / `auto` |
| `HOMEKIT_BRIDGES` | auto | JSON array of HAP bridges |
| `ALARM_PIN` | — | Alarm PIN code |
| `ALARM_BRIDGE_MODE` | `Proxy` | Alarm bridge mode |
| `HTTP_BIND` | `0.0.0.0:8080` | Admin panel bind address |

---

## References

- `src/tydom/client.rs` — TLS/WebSocket connection, Digest auth, HTTP-over-WS
- `src/tydom/mod.rs` — TydomClient: connection, keepalive, auto reconnect
- `src/bridge/mod.rs` — DeviceStore, update_from_tydom_push, events_tx
- `src/bridge/device.rs` — Device types, AlarmState, clusters
- `examples/sources/tydom2mqtt/` — Reference Python implementation
- `examples/sources/node-tydom-client/` — Reference TypeScript client
