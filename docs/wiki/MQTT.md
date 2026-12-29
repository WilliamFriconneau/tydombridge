# MQTT

TydomBridge publishes each Tydom device to an MQTT broker, with Home Assistant automatic discovery (`homeassistant/<component>/<prefix>/<id>/config`). The default prefix is `tydombridge`. A device is identified by `<device_id>_<endpoint_id>`.

## Availability

`<prefix>/status` is `online` or `offline` (retained message, and MQTT last will). All entities depend on it.

## Dedicated entities

| Device | State topics | Command topics |
|---|---|---|
| Alarm | `alarm_control_panel/<id>/state`, `…/attributes` | `alarm_control_panel/<id>/set_alarm_state` (`ARM_AWAY`, `ARM_HOME`, `ARM_NIGHT`, `DISARM`) |
| Alarm buttons | | `button/<id>/panic`, `button/<id>/ack`, `button/<id>/maintenance`, `button/<id>/maintenance_end` |
| Degraded mode | `binary_sensor/<id>_degraded/state` | |
| Fault reported by the panel | `sensor/<id>_defect/state` (plain-text phrase) | |
| Triggered zone | `binary_sensor/alarm_zone_<n>_triggered/state` | |
| Shutter | `cover/<id>/current_position`, `…/attributes` | `cover/<id>/set_position` (0-100), `cover/<id>/set_positionCmd` (`UP`, `DOWN`, `STOP`) |
| Light | `light/<id>/current_level` | `light/<id>/set_level`, `light/<id>/set_levelCmd` |
| Plug, switch | `switch/<id>/state` | `switch/<id>/set_state` |
| Lock | `lock/<id>/state` | `lock/<id>/set_state` |
| Thermostat | `climate/<id>/…` | `set_temperature`, `set_mode`, `set_preset_mode` |
| Scenario | | `scene/scene_<id>/set` |
| Fire reflex | `fire_reflex/state` | |
| Bridge | | `bridge/refresh/set` (reread the gateway), `bridge/kill/set` (restart the bridge) |

Alarm commands are received with QoS 0, and a retained message is never executed: nothing is replayed when the broker reconnects.

## Entities derived from metadata

Since 3.0, each data point and each command declared by the gateway (`/devices/meta`, `/devices/cmeta`, see [Tydom-API](Tydom-API.md)) becomes an entity attached to the same HA device. Everything the gateway offers can therefore be read and written, including for a device type the bridge does not know.

| Declared point | Entity |
|---|---|
| Read boolean | `binary_sensor` (class inferred from name: battery, tamper, smoke, water, problem) |
| Read number | `sensor` (unit converted: `degC` → °C…) |
| Read enumeration or text | `sensor` (enumeration with its values) |
| Read-write boolean | `switch` |
| Read-write number | `number` (bounds and step from the gateway) |
| Read-write enumeration | `select` |
| Write-only enumeration | one `button` per value (`recFav` FAVORIT1, `localisation` START…) |
| Command with code only (`ackEventCmd`, `authentCmd`) | `button` |
| Command with a small numeric parameter (`irvCmd` 1 to 4) | one `button` per value, disabled by default |

Topics: state `<prefix>/meta/<id>/<point>/state`, command `<prefix>/meta/<id>/<key>/set`. Entities that duplicate a dedicated entity (position, already exposed faults, alarm state) are created disabled.

Guardrails:

- never exposed: `modeAsso` (pairing), `kernelDownloadForced` (firmware), `alarmCmd`, `zoneCmd`, `partCmd` (arming goes through the alarm panel and its refusal logic); never a `MAINTENANCE`, `PANIC`, `TEST` button;
- each value is checked against metadata (enumeration value, bounds) before being sent;
- during smoke detection (fire reflex), only `positionCmd` `UP` / `UP_SLOW` and `position` 100 pass;
- QoS 0 commands, retained messages ignored.

## Slow shutter speed

`cover_slow` (`off`, `down`, `all`) replaces `DOWN` with `DOWN_SLOW` (and `UP` with `UP_SLOW` with `all`), as well as position 0 or 100. `cover_slow_only` restricts it to certain shutters by name. Only full movements can be slow. On the X3D shutters tested on 9 November 2026, `DOWN_SLOW` is accepted but ignored by the motor: the option stays `off` until a motor proves it.
