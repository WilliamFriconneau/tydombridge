# Configuration

Configuration is done entirely via **Services → TydomBridge** in LuCI.
The interface is divided into 5 tabs.

---

## Status tab

Real-time view. Automatically refreshed every 10 seconds.

| Indicator | Description |
|-----------|-------------|
| Service | Current version, state (Online / Offline) |
| Tydom box | Connection established or pending, MAC, mode, last sync |
| Devices | Number of synchronized Tydom devices |
| HomeKit clients | Number of connected HomeKit controllers |

**QR codes**: each HomeKit bridge displays its pairing QR code. Click "↓ Download SVG" to save it.

**Buttons**: ↺ Restart, ■ Stop, → Admin panel (port 8080).

> If the status shows "Service offline" and the MAC is not configured, a message points to the Tydom tab.

---

## Tydom tab

Connection to the Delta Dore box.

| Field | Description | Example |
|-------|-------------|---------|
| MAC address | 12 characters, no separator. Visible in the Tydom app or on the label. | `001A25XXXXXX` |
| Password | Tydom account password | |
| Local IP | Box IP on the local network. Leave empty to use mDNS (`<MAC>.local`) | `192.168.1.X` |
| Mode | `Local only` / `Auto (local then cloud)` / `Cloud only` | `Local only` |

**Recommendation**: use **Local only** mode to avoid dependence on the Delta Dore cloud.

The MAC is found:
- In the Tydom app: Settings → My Tydom → Info
- On the label on the back of the box
- Usual format: `001A25XXXXXX`

---

## MQTT tab

Publishing device states to an MQTT broker (optional).

| Field | Description | Default |
|-------|-------------|--------|
| Enable MQTT | Enables/disables the MQTT bridge | Off |
| Broker | Broker IP address or hostname | `127.0.0.1` |
| Port | Broker TCP port | `1883` |
| Username | MQTT login (optional) | |
| Password | MQTT password (optional) | |
| Topic prefix | Prefix of published topics | `tydom` |

Published topic format: `<prefix>/<device_id>/state`

See [MQTT](MQTT.md) for details on Home Assistant integration.

---

## Alarm tab

Configuration of the Tydom alarm system in HomeKit.

| Field | Description | Default |
|-------|-------------|--------|
| HomeKit name | Name shown in the Home app | `Home Alarm` |
| Alarm PIN | Numeric code to arm/disarm | |
| Bridge mode | `Proxy` (HomeKit commands → Tydom) or `Passthrough` (read-only) | `Proxy` |
| Auto-acknowledge | Automatically acknowledges faults before arming | ✓ enabled |
| Home zones | Zone numbers for HomeKit "Home" mode. Empty = all zones | |
| Night zones | Zone numbers for HomeKit "Night" mode | |
| Away zones | Zone numbers for HomeKit "Away" mode | |

**Proxy mode** (recommended): TydomBridge receives HomeKit commands and translates them into Tydom commands.

**Auto-acknowledge**: before arming, automatically acknowledges minor faults (e.g. open sensor). Recommended to avoid blockages.

**Zones**: if empty, all Tydom zones are armed. Separate numbers with commas: `1,2`.

The alarm is detected automatically in the Tydom device list — no manual identification needed.

See [Alarm](Alarme.md) for details.

---

## HomeKit tab

Configuration of HomeKit bridges and the HTTP server.

### Admin panel listener
HTTP server port. Default: `0.0.0.0:8080`.

### HomeKit bridges

Each bridge is an independent HomeKit accessory, visible in the Home app.

| Column | Description |
|---------|-------------|
| Name | Name shown in HomeKit |
| Pairing PIN | PIN code shown in green — enter when pairing (or scan the QR code) |
| port XXXX | TCP port used by this bridge |

**Add a bridge**: click "+ Add a bridge". The port and PIN are generated automatically.

**Remove a bridge**: click ✕. Existing pairing data in `/etc/tydombridge/bridge_N.json` is not deleted automatically.

> ⚠ Do not change the PIN of an already paired bridge — it invalidates pairing and requires re-pairing all devices.

---

## Direct UCI configuration

Configuration is stored in `/etc/config/tydombridge`. It can be edited directly:

```bash
uci show tydombridge
uci set tydombridge.config.tydom_mac='001A25XXXXXX'
uci set tydombridge.config.tydom_password='votre_mot_de_passe'
uci commit tydombridge
/etc/init.d/tydombridge restart
```

### UCI structure

```
config tydombridge 'config'        # Main configuration
    option tydom_mac       '001A25XXXXXX'
    option tydom_password  '...'
    option tydom_local_ip  '192.168.1.X'
    option connection_mode 'local'
    option http_bind       '0.0.0.0:8080'
    option alarm_name      'Home Alarm'
    option alarm_pin       '...'
    option alarm_bridge_mode 'Proxy'
    option alarm_auto_ack  '1'
    option alarm_zones_home  ''
    option alarm_zones_night ''
    option alarm_zones_away  ''
    option mqtt_enabled    '0'
    option mqtt_broker     '127.0.0.1'
    option mqtt_port       '1883'
    option mqtt_username   ''
    option mqtt_password   ''
    option mqtt_topic_prefix 'tydom'

config homekit_bridge              # HomeKit bridge (one section per bridge)
    option name      'Tydom Bridge'
    option port      '3702'
    option pin       '031-45-154'
    option setup_id  'TYDM'

config homekit_bridge
    option name      'Tydom Bridge HA'
    option port      '3703'
    option pin       '031-45-154'
    option setup_id  'TYDH'
```

## Home Assistant add-on

| Option | Default | Role |
|---|---|---|
| `tydom_mac` | | gateway MAC address (12 characters) |
| `tydom_password` | | gateway password |
| `tydom_hosts` | | addresses tried in order, comma-separated |
| `alarm_name`, `alarm_pin` | | alarm name and code |
| `alarm_zones_home`, `alarm_zones_night`, `alarm_zones_away` | `1`, `1,2`, empty | zones for each mode (empty = all) |
| `alarm_force_arm` | `true` | a refused arming is forced (`FORCED_ON`) |
| `alarm_force_arm_always` | `false` | arming starts directly with `FORCED_ON` |
| `alarm_maintenance_code` | empty | code for maintenance buttons (installer or master); empty = `alarm_pin` |
| `cover_slow`, `cover_slow_only` | `off`, empty | slow shutter speed, see [MQTT](MQTT.md#slow-shutter-speed) |
| `mqtt_host`, `mqtt_port`, `mqtt_user`, `mqtt_password`, `mqtt_topic_prefix` | | broker |
| `fire_reflex`, `smoke_detectors` | | fire reflex (opens shutters on confirmed smoke) |
| `healthcheck_url`, `healthcheck_ha_url` | | external liveness probes |
| `log_level` | `info` | log level |

## Visualization page

The add-on adds a "Tydom" panel in the Home Assistant sidebar (ingress). Read-only, refreshed every 10 s:

- connection map: MQTT broker, bridge, gateway (IP, MAC, local sessions), Delta Dore relay (sessions, internet access), X3D devices;
- devices: state (alarm and zones, shutter positions), current faults;
- gateway: model, versions, time, sunrise and sunset, update, protocols, LED, stop and start dates;
- gateway network: IP, mask, gateway, DNS, DHCP, internet access;
- statistics: uptime, memory, reconnections, last message, degraded mode, gateway database, zones;
- capabilities: gateway limits (devices, rooms, groups, scenarios, schedules).

The page (`/`) and its data (`/api/view`) answer only to the HA ingress proxy, or with the `X-Tydom-Auth` header: the addresses cannot be read from the network without a password. Gateway information is reread at most every 5 minutes (local reads, no radio traffic).
