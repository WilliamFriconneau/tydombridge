# Tydom Local API — Reference Derived from the Official App

Source: Tydom Android app 4.20 (decompiled), cross-checked with readings on a Tydom 1.0 (firmware 03.15.31) on 9 November 2026. Transport (TLS WebSocket, digest, HTTP inside WebSocket, `Trans-ID`) is described in [Tydom Protocol](Tydom-Protocol.md); the alarm in [Alarm protocol](Alarme-Protocole.md).

## Sessions

`GET /configs/gateway/status` gives the number of open sessions: at most 2 local (`"local": {"connections": "1/2"}`), 10 through the `mediation.tydom.com` relay (`"mediation": {"connections": "1/10"}`). The local bridge and the app (or a tool) through the relay can therefore work at the same time.

## What the app can request

The app puts each request in a task queue (`bu.n0`). The complete list, which is also the list of API functions:

| Domain | Tasks |
|---|---|
| Devices | `GET_DEVICES`, `GET_DEVICES_META`, `GET_DEVICE_META`, `GET_DEVICE_CMETA`, `GET_DEVICES_DATA`, `GET_DEVICE_DATA`, `GET_ENDPOINT_DATA`, `GET_DEVICE_ACCESS`, `GET_ENDPOINT_ACCESS`, `SET_DEVICE_DATA`, `SET_DEVICE_DATA_AND_WAIT_IDLE`, `GET_DEVICE_CDATA`, `SET_DEVICE_CDATA`, `DELETE_DEVICE`, `DELETE_ENDPOINT`, `PUT_UPDATE_DEVICE`, `PUT_UPDATE_ENDPOINT`, `DISCOVER` |
| Rooms (areas) | `GET_AREAS`, `GET_AREAS_META`, `GET_AREA_META`, `GET_AREA_CMETA`, `GET_AREAS_DATA`, `GET_AREA_DATA`, `GET_AREA_ACCESS`, `SET_AREA_DATA`, `GET_AREA_CDATA`, `SET_AREA_CDATA`, `DELETE_AREA`, `PUT_UPDATE_AREA`, `POST_AREA`, `DISCOVER_AREA`, `STOP_AREA_DISCOVER`, `POST_AREA_PRODUCT_LINK` |
| Configuration files | `GET/POST_GROUP_FILE`, `GET/POST_MOMENT_FILE`, `POST_MOMENT_ANTICIPATION_FILE`, `GET/POST_SCENARIO_FILE`, `GET/POST_SITE_FILE`, `GET_BIOCLIMATIC_FILE`, `GET/POST_TRIGGER_FILE`, `GET/POST_COLLECT_FILE`, `GET_COLLECT_CONFIG_FILE`, `GET_IS_COLLECT_ACTIVATED`, old files (`GET_TYDOM_OLD_FILE`, `GET_CONFIG_OLD_FILE`, `GET_MOM_OLD_FILE`), migration (`POST_BDD_MIGRATE_FILE`, `GET/POST_INFO_MIGRATE_FILE`) |
| Actions | `PUT_SCENARIO`, `PUT_GROUP_DATA`, `PUT_TRIGGER`, `PUT_SUSPEND_MOMENT`, `GET_SUSPEND_MOMENT`, `PUT_ABSENCE`, `GET_ABSENCE`, `POST_EVENT_HOME_ABSENCE`, `PUT_HOME_HVAC`, `GET_HOME_HVAC`, `POST/PUT/DELETE_BIOCLIMATIC_AGENTS`, `PUT_BIOCLIMATIC_CONFIG`, `PUT_OUT_TEMPERATURE_SOURCE` |
| Gateway | `GET_INFO`, `GET/PUT_GEOLOC`, `PUT_CLOCK`, `GET/PUT_PASSWORD`, `GET/PUT_TYDOM_LED`, `PUT_REBOOT`, `FACTORY_RESET`, `GET_API_MODE`, `GET_GATEWAY_CAPABILITIES`, `POST/DELETE_REFRESH_ALL`, updates (`PUT_UPDATE`, `PUT_UPDATE_VERSION`, `PUT_UPDATE_SETUP`, `GET_UPDATE_STATUS`, `GET_DEVICES_UPDATE_STATUS`, `PUT_DEVICES_UPDATE`) |
| Network | `GET/PUT_NETWORK`, `GET_NETWORK_STATUS`, `GET_NETWORK_STATUS_V2`, `GET/PUT_NETWORK_CONFIG_V2`, `GET/PUT_WIFI_CONFIG`, `GET/PUT_WIFI_SCAN`, `GET/PUT_MODEM_CONFIG`, `GET_MODEM_STATUS`, `GET_AVAILABLE_NETS` |
| Radio protocols | `GET_PROTOCOL`, `GET_PROTOCOL_INFO`, `GET_PROTOCOLS`, `POST_PROTOCOLS_INSTALL`, `POST_COLLECT_INSTALL`, `PUT_PROTOCOLS`, `DELETE_PROTOCOLS` |
| Accounts and partners | `GET/POST/DELETE_CLAIM`, `POST/DELETE_LINK`, `GET_PARTNERS`, `UPDATE_PARTNER`, `DELETE_PARTNER` |

In the app, each request's address is encrypted (AES-CBC, key reconstructed at runtime by Shamir secret sharing). The addresses below come from the app's response decoder and readings on the gateway.

## Verified addresses (read)

| Address | Response (Tydom 1.0) |
|---|---|
| `GET /info` | versions (`mainVersionSW`, `keyVersionSW`, `keyVersionStack`, `bootVersion`), `productName`, `apiMode`, `clock`, `geoloc`, size of each configuration file, `updateAvailable` |
| `GET /ping` | 200 |
| `GET /devices/meta` | description of each data point (see below) |
| `GET /devices/cmeta` | description of each complex command |
| `GET /devices/data` | current values |
| `GET /devices/access` | access rights per point |
| `GET /areas/meta`, `/areas/cmeta`, `/areas/data`, `/areas/access` | same for rooms (empty if none) |
| `GET /configs/file` | names, uses, icons of points, groups, scenarios, moments, rooms |
| `GET /groups/file` | members of each group |
| `GET /scenarios/file` | scenarios (`scn`) |
| `GET /moments/file` | time schedules (see below) |
| `GET /moments/suspend` | `{"to": 0}`: schedules suspended until that date |
| `GET /protocols` | protocols: `X3D` (installed, active), `ZIGBEE` (available), `X3DV`, `PltService`, `HTTP` |
| `GET /configs/gateway/capabilities` | limits (128 devices, 16 rooms, 27 groups, 16 scenarios, 16 triggers, 24 appointments per day…) |
| `GET /configs/gateway/geoloc` | latitude, longitude (in millionths of a degree), timezone, daylight saving |
| `GET /configs/gateway/clock` | time, source (`ntp`), day, sunrise and sunset |
| `GET /configs/gateway/led` | colors (`OK`, `error`, `local`) and LED power |
| `GET /configs/gateway/api_mode` | `{"apiMode": "true"}` |
| `GET /configs/gateway/update`, `/update/status` | `{"firmwareDownloaded": "false"}` |
| `GET /configs/gateway/status` | sessions, memory (`heap`), database contents (devices, groups, scenarios, next moment), last stop and start dates |
| `GET /configs/gateway/network/status` | internet access, IP state, Ethernet chip |
| `GET /configs/gateway/network/v2/status` | IP, mask, gateway, DNS, DHCP |
| `GET /configs/gateway/maintenance` | maintenance identifier |
| `GET /configs/gateway/local_claim` | last local access, `status` |
| `GET /home/hvac` | global home heating mode |
| `GET /configs/gateway/80211/*`, `/modem/*` | 404 on a Tydom 1.0 (no Wi-Fi or modem) |
| `GET /configs/gateway/password` | 403 |

The app's decoder also knows: `/configs/gateway/{reboot, factory_reset, watchdog, passphrase, mapping/eeprom, mapping/extflash, maintenance/{id}}`, `/protocols/zigbee/{info, network}`, `/protocols/{p}/{info, mappings?type=&profile=}`. The bridge does not call them.

## Metadata: `meta` and `cmeta`

Each data point is described as follows:

```json
{"name": "position", "permission": "rw", "type": "numeric", "min": 0, "max": 100, "step": 1, "unit": "%", "validity": "DATA_POLLING"}
{"name": "positionCmd", "permission": "w", "type": "string", "enum_values": ["DOWN", "UP", "STOP", "FAVORIT1", "FAVORIT2", "UP_SLOW", "DOWN_SLOW"], "validity": "INFINITE"}
{"name": "upDefect", "permission": "r", "type": "boolean", "unit": "boolean", "validity": "STATUS_POLLING"}
```

and each complex command:

```json
{"name": "irvCmd", "permission": "w", "parameters": [{"name": "irvId", "type": "numeric", "min": 1, "max": 4}, {"name": "pwd", "type": "hexstring", "size": 6}]}
```

The app builds its screens from these two responses. Bridge 3.0 does too: see [MQTT](MQTT.md#entities-derived-from-metadata).

Caution: the gateway declares the same list for all motors of a type. Some X3D shutters declare `UP_SLOW` and `DOWN_SLOW`, accept the command (200) and do not move.

## X3D shutters

Points: `position` (rw), `positionCmd` (w: `DOWN`, `UP`, `STOP`, `FAVORIT1`, `FAVORIT2`, `UP_SLOW`, `DOWN_SLOW`), `recFav` (w: stores the current position as favorite 1 or 2), `onFavPos` (r), `localisation` (w, `START`: the shutter moves a little to be identified), `modeAsso` (w, `START`: pairing mode, never exposed), faults `thermicDefect`, `upDefect`, `downDefect`, `obstacleDefect`, `battDefect`, `intrusion` (r).

Measurements: from 100 to 0% in about 24 s; position is pushed during movement (for example 91, 11, 7, then 0).

## Schedules (moments)

```json
{"apiVersion": 1,
 "mom": [{"id": M, "epAct": […], "grpAct": […], "scnAct": […], "areaAct": […]}],
 "rdv": [{"id": R, "momId": M, "astro": "pm", "shift": 116, "limit": "23:54"}],
 "prog": [{"id": 0, "mon": [{"rdvId": R}], "tue": […], …}],
 "event": [{"progId": 0, "rRule": []}]}
```

An appointment (`rdv`) is a fixed or astronomical time (`astro` `am` = sunrise, `pm` = sunset, shifted by `shift` minutes, bounded by `limit`). Its actions are in the moment (`epAct` for a point, `grpAct` for a group, `scnAct` for a scenario). A moment without actions does nothing.

## Known app uses

`shutter`, `awning`, `window`, `windowFrench`, `windowSliding`, `windowFPI`, `windowCPI`, `windowOthers`, `belmDoor`, `garage_door`, `gate`, `light`, `plug`, `hvac`, `boiler`, `electric`, `alarm`, `sensor_qai`, `weather`, `boxPartner`, `others`.

Useful enumerations (class `endpointmodel.models`):

| Topic | Values |
|---|---|
| shutter command | `DOWN`, `UP`, `STOP`, `UP_SLOW`, `DOWN_SLOW`, `FAVORIT1`, `FAVORIT2`, `TOGGLE` |
| gate command | `STOP`, `CLOSE`, `OPEN`, `OPEN_SLOW`, `CLOSE_SLOW`, `FAVORIT` |
| opening state | `OPENED`, `CLOSED`, `FS_OPENED`, `PARTIAL`, `INTERMEDIATE`, `MOVING`, `MULTIPLE` |
| alarm mode | `OFF`, `ON`, `MAINTENANCE`, `ZONE`, `PART`, `TEST` |
| alarm state | `OFF`, `ON`, `DELAYED`, `QUIET` |
| alarm command | `OFF`, `ON`, `FORCED_ON`, `ACK`, `PANIC` |
| command result | `ACK`, `DENIED`, `DENIED_INSTALL_CODE`, `NO_ACK` |
| history | `OPEN_ISSUES`, `AUTOPROTECTION`, `CURRENT_DEFECTS`, `INACTIVE_PRODUCTS`, `UNACKED_EVENTS`, `EVENTS`, `ON_OFF`, `ALL` |
| video detector | `AVAILABLE`, `LOCKED`, `UNAVAILABLE` |
| thermal level | `STOP`, `ANTI_FROST`, `ECO`, `COMFORT`, `AUTO`, `MEDIO`, `MODERATO`, `ABSENCE`, `NO_REGUL`, `NOT_USED` |
| HVAC mode | `STOP`, `HEATING`, `COOLING`, `AUTO`, `DRYING`, `VENTILATING` |
| override | `UNTIL_SCHED`, `ENDLESS` |
| air quality | `HEALTHY`, `FINE`, `FAIR`, `POOR`, `UNHEALTHY` |
| weather | `DAY_*`, `NIGHT_*` (`CLEAR_SKY`, `FEW_CLOUDS`, `SCATTERED_CLOUDS`, `BROKEN_CLOUDS`, `SHOWER_RAIN`, `RAIN`, `THUNDERSTORM`, `SNOW`, `MIST`), `UNAVAILABLE` |

Points read by the app's models, by family:

- faults (all devices): `battDefect`, `battCriticLevel`, `battFlatLevel`, `batteryCmdDefect`, `cmdDefect`, `defectState`, `disconnected`, `inactiveProduct`, `loadDefect`, `maintenanceNeeded`, `networkDefect`, `obstacleDefect`, `obstacleSlopeDefect`, `openSlopeDefect`, `closeSlopeDefect`, `upDefect`, `downDefect`, `productionDefect`, `setpointLimitDefect`, `techSmokeDefect`, `techWaterDefect`, `tempIncrDefect`, `tempIncrStopDefect`, `tempSensorDefect`, `tempSensorOpenCirc`, `tempSensorShortCut`, `thermicDefect`, `thermicSlopeDefect`, `technicalDefect`, `calibrationStatusDefect`, `calibRequested`, `closeRequested`, `intrusion`, `openingDetected`, `antifrostOn`, `absence`, `scheduleOnEquipmt`;
- openings: `position`, `positionCmd`, `slope`, `slopeCmd`, `openState`, `openStateStr`, `openCmdStr`, `intrusionDetect`, `podPosition`, `setClosure`;
- light: `level`, `levelCmd`, `colorXY`, `colorMode`, `miredTemperatureW`;
- plug: `plugCmd`, `level`;
- heating: `setpoint`, `localSetpoint`, `currentSetpoint`, `heatSetpoint`, `coolSetpoint`, `masterAbsSetpoint`, `overrideSetpoint`, `overrideThermicLevel`, `overrideRemainingTime`, `localSetpRemainingTime`, `thermicLevel`, `thermicCtrl`, `hvacMode`, `masterMode`, `localMode`, `comfortMode`, `useMode`, `boost`, `speed`, `authorization`, `jobs`, `ambientTemperature`, `temperature`, `hygroIn`, `outTemperature`;
- energy: `energyInstantTotElecP`, `energyIndexTi1`, `emicAsso`, `oms`;
- sensors: `airQuality`, `airQualitySensor`, `lightPower`, `connectivity`, `online`, `cumulativeRunningTime`, `softVersion`.

## Unknown messages

Since 3.0, the bridge writes in full to its log, on an `UNKNOWN` line, any gateway message it cannot parse: unreadable message, unhandled push, `cdata` without a code, unknown alarm event, data point absent from metadata. These lines are used to complete this page.
