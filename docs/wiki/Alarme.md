# Tydom Alarm

## Automatic detection

The Tydom alarm (TYXAL+) is detected automatically in the device list. No manual identifier entry required.

## HomeKit → Tydom modes

| HomeKit mode | Tydom action |
|-------------|--------------|
| Disarmed | Full disarm |
| Home (Stay) | Partial arming — zones configured in "Home Zones" |
| Night (Sleep) | Partial arming — zones configured in "Night Zones" |
| Away (Away) | Full arming — zones configured in "Away Zones" |

If zones are not configured (empty), **all zones** are armed.

## Proxy mode (recommended)

**Proxy** mode is the standard configuration:
- TydomBridge receives HomeKit commands
- Translates them into Tydom commands (arm zone 1, arm zone 2, etc.)
- Reads state back and updates HomeKit

**Passthrough** mode (read-only) sends no commands to Tydom. Useful for monitoring only.

## Forcing and acknowledgment

Details, measured on a real panel, are in [Alarm protocol](Alarme-Protocole.md). In short:

- each command receives an `ACK` or `DENIED` response from the gateway; the bridge waits for it before continuing;
- a refused arming (product in fault, low battery, opening left open) is forced once with `FORCED_ON`; if still refused, the bridge acknowledges events and forces one last time;
- with `alarm_force_arm_always`, arming starts directly with `FORCED_ON`: no more refusal beep;
- if a `FORCED_ON` was used while a fault is present, the "Degraded mode" sensor turns on and the event says "The alarm armed in forced mode", followed by the cause;
- after a trigger, or if an unacknowledged event remains, the bridge acknowledges before arming;
- an arming order from HA arms the panel; only `alarm_force_arm: false` leaves a refusal in place.

## Zones and transitions between modes

Each HA mode corresponds to a list of zones (`alarm_zones_home`, `alarm_zones_night`, `alarm_zones_away`; empty = full arming). To switch from one mode to another, the bridge adds missing zones (`zoneCmd ON`) then removes extra ones (`zoneCmd OFF`), without ever disarming everything:

| From → to (day = 1, night = 1,2, away = all) | Commands |
|---|---|
| disarmed → day / night | `zoneCmd ON [1]` / `[1, 2]` |
| day → night | `zoneCmd ON [2]` |
| night → day | `zoneCmd OFF [2]` |
| away → day / night | `zoneCmd OFF [2, 3]` / `[3]` |
| day, night → away | `alarmCmd ON` |
| all → disarmed | `alarmCmd OFF` |

## Alarm PIN code

The PIN code is the alarm's numeric code (4 to 6 digits depending on the model). It is not the HomeKit PIN (which is the bridge pairing code).

```
Alarm PIN = code to arm/disarm via remote control or keypad
HomeKit PIN = pairing code shown in LuCI (~031-45-154)
```

## Alarm troubleshooting

**The alarm does not appear in HomeKit**:
- Check that the alarm is recognized: Status tab → device count > 0
- Restart the service after configuration

**Arming fails**:
- the bridge log gives the gateway response for each command (`zoneCmd answered DENIED`, `authent=WRONG_PWD` for a wrong code);
- check the alarm code;
- the `arm_failed` event and the fault sensor give the cause.

**Incorrect state**:
- Tydom pushes (real-time notifications) are supported and take priority over polling
- Check logs: `logread | grep -i "alarm\|tydom"` to see received cdata events

## Technical reference: Tydom → HA states

### AlarmMode / alarmState → HA alarm_control_panel mapping

| Priority | Condition | HA state |
|----------|-----------|----------|
| 1 | `alarmSOS = true` | `triggered` (overrides everything) |
| 2 | `alarmState ∈ {ON, QUIET, ALARM}` | `triggered` |
| 3 | `alarmState = DELAYED` | `pending` |
| 4 | `alarmMode ∈ {ON, VACATION, CUSTOM}` | `armed_away` |
| 5 | `alarmMode ∈ {ZONE, PART, HOME_ARM, NIGHT_ARM}` | `armed_home` |
| 6 | `alarmMode ∈ {OFF, MAINTENANCE}` | `disarmed` |

> **MAINTENANCE**: the HA entity goes to `unavailable` (via per-device `availability_topic`). A `Tydom Mode` sensor shows the raw value sent by the box.

### Zone IDs in cdata events

`marcheZone` events send **0-based** IDs (`{"id": 0}` = zone 1). The `ALARM_ZONES_HOME/NIGHT` config uses **1-based** IDs. The bridge normalizes automatically (+1 on each event ID).

### cdata events received from Tydom

| event.name | Effect |
|-----------|-------|
| `arret` | → disarmed + auto-ACK |
| `marcheTotale` | → armed_away |
| `marcheZone` | → armed_home or armed_night depending on zones |
| `preAlarm` | → pending (entry delay) |
| `intrusion` | → triggered + watchdog triggered |
