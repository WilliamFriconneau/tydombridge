# Tyxal+ Alarm — Protocol Read and Verified

This page describes what the panel actually does, from two sources:

- the code of the Tydom Android app 4.20 (decompiled);
- tests on a real Tyxal+ panel behind a Tydom 1.0 (firmware 03.15.31, radio module 01.04.33 / battery 04.00.50), on 9 November 2026.

The following replaces earlier deductions where they contradict each other (see "Corrections" at the bottom).

## Commands (`cdata`)

All go through `PUT /devices/{device}/endpoints/{endpoint}/cdata?name={command}`, with the alarm code in `pwd` (hexstring of 6).

| Command | Body | Role |
|---|---|---|
| `alarmCmd` | `{"value": V, "pwd": …}` | full arming or disarming |
| `zoneCmd` | `{"value": V, "pwd": …, "zones": [1, 2]}` | adds (`ON`, `FORCED_ON`) or removes (`OFF`) zones, numbered from 1 |
| `ackEventCmd` | `{"pwd": …}` | acknowledges panel events |
| `authentCmd` | `{"pwd": …}` | checks a code without changing anything |
| `irvCmd` | `{"irvId": 1..4, "pwd": …}` | commands a video detector (untested: none installed) |
| `kernelDownloadForced` | `{"pwd": …}` | forces firmware download (never exposed by the bridge) |
| `histo` (read) | `GET …cdata?name=histo&type=T&indexStart=0&nbElem=N` | history, see below |
| `label` (read) | `GET …cdata?name=label` | names of zones, codes, products |

Declared `value` values: `ON`, `OFF`, `FORCED_ON`, `MAINTENANCE`, `PANIC`. The bridge never sends `MAINTENANCE`; `PANIC` exists only behind the panic button.

## The gateway response

Each command receives a response, about 0.6 s later, on `PUT /devices/cdata`. The identifiers are in the body, not in the address:

```json
[{"id": D, "endpoints": [{"id": E, "error": 0,
  "cdata": [{"name": "zoneCmd", "values": {"result": "DENIED", "authent": "USER"}}]}]}]
```

| `result` | Meaning |
|---|---|
| `ACK` | accepted |
| `DENIED` | refused (fault on a product in the zone, wrong code…) |
| `DENIED_INSTALL_CODE` | requires the installer code |
| `NO_ACK` | no response from the radio panel |

`authent` is `USER` for a good code, `WRONG_PWD` for a bad one. The official app waits for this response before continuing: on `DENIED`, it offers "Arming refused. Do you want to force arming?" and only sends a `FORCED_ON`. It never repeats a command.

Until version 2.3.14, the bridge did not read this response: it only accepted addresses `/devices/{d}/endpoints/{e}/cdata` and discarded this one. It thought the panel was silent and repeated its commands; each repetition makes the panel beep.

## The event that follows

About 1 s after the response, a `cdata:eventAlarm` arrives:

| Event | When |
|---|---|
| `arret` | disarming |
| `marcheTotale` | full arming (often sent twice) |
| `marcheZone` | zones added (`zones` = added zones, numbered from 0) |
| `arretZone` | zones removed |
| `refusMiseEnMarche` | arming refused, with the refused zones |
| `demarrage` | gateway restart |
| `preAlarm`, `intrusion` | trigger |

The event carries the author (`accessCode.id` and `role`, or the product: remote control, badge) and the date according to the panel clock, which may run several minutes ahead.

## Measured sequences

| Command | Response | Event | Pushed state |
|---|---|---|---|
| `alarmCmd OFF` | `ACK` | `arret` | `alarmMode=OFF`, zones OFF |
| `zoneCmd ON [1]`, product with low battery in zone 1 | `DENIED` | `refusMiseEnMarche` zone 1 | none |
| `zoneCmd FORCED_ON [1]` | `ACK` | `marcheZone` zone 1 | `alarmMode=ZONE`, `zone1State=ON` |
| `zoneCmd ON [2]`, alarm already on zone 1, zone 2 without fault | `ACK` | `marcheZone` zone 2 | `zone2State=ON` |
| `zoneCmd OFF [2]` from zones 1 + 2 | `ACK` | `arretZone` zone 2 | `zone2State=OFF` |
| `zoneCmd OFF [2, 3]` from full arming | `ACK` | `arretZone` zones 2 and 3 | `alarmMode=ZONE`, zone 1 only |
| `zoneCmd ON [1]`, zone 1 already armed | `ACK` | `marcheZone` | nothing changes |
| `alarmCmd ON`, product with low battery | `DENIED` | `refusMiseEnMarche` all zones | none |
| `alarmCmd FORCED_ON` | `ACK` | `marcheTotale` | `alarmMode=ON`, all zones ON |
| `authentCmd` correct code | `ACK`, `USER` | none | none |
| `authentCmd` wrong code | `DENIED`, `WRONG_PWD` | none | none |
| `ackEventCmd` | `ACK` | none | none |
| `alarmCmd MAINTENANCE`, disarmed, user code | `DENIED`, `USER` | none | none |
| `alarmCmd MAINTENANCE`, disarmed, installer code | `ACK`, `INSTALLER` | none | `alarmMode=MAINTENANCE` |
| `alarmCmd OFF` from maintenance, user code | `ACK`, `USER` | none | `alarmMode=OFF` |

Observed specifics:

- refusal only concerns zones containing the faulty product; another zone arms without forcing;
- after a forced arming, the panel may still emit a `refusMiseEnMarche` to report the fault, and the state briefly passes through "disarmed" before returning to "armed";
- a repeated command only beeps;
- `systBatteryDefect` stays true until the battery is replaced; acknowledgment does not clear it.

## Switching from one mode to another

`zoneCmd` adds with `ON` and removes with `OFF`, from partial arming as well as full arming. No transition needs a complete disarm.

With home = zone 1, night = zones 1 and 2, away = all:

| From → to | Commands sent by the bridge |
|---|---|
| disarmed → home | `zoneCmd ON [1]` |
| disarmed → night | `zoneCmd ON [1, 2]` |
| disarmed → away | `alarmCmd ON` |
| home → night | `zoneCmd ON [2]` |
| night → home | `zoneCmd OFF [2]` |
| away → home | `zoneCmd OFF [2, 3]` |
| away → night | `zoneCmd OFF [3]` |
| home or night → away | `alarmCmd ON` |
| all → disarmed | `alarmCmd OFF` |

The bridge first adds missing zones, then removes extra ones: the house is never less protected in between. The calculation is in `src/alarm/transition.rs` (`plan`).

## The radio after an alarm command

An alarm command occupies the X3D radio. On 9 November 2026, on disarm, the bridge chained the command, an acknowledgment and two `refresh/all` (which query each product by radio); 5 s later, five shutter commands were accepted by the gateway (200) and never executed, and the acknowledgment received `NO_ACK` after 10 s. Since 3.2.1: no acknowledgment on disarm (except after a trigger), no `refresh/all` to wait for state (panel messages suffice; only one if missing after 6 s), and a shutter command waits 3 s after the last exchange with the alarm.

## Forcing and acknowledgment, in the bridge

For each arming command:

1. if the panel holds an unacknowledged event (`unackedEvent`, or after a trigger), `ackEventCmd` first;
2. the command goes as `ON`, or directly as `FORCED_ON` if `alarm_force_arm_always` is active;
3. on `DENIED` (or no response, if the panel did not move), a single `FORCED_ON`;
4. if `FORCED_ON` is still refused, `ackEventCmd` then a final `FORCED_ON`.

By default, an arming command from HA therefore arms the panel. If a `FORCED_ON` was used and a fault is present, the "Degraded mode" sensor turns on and the event says "The alarm armed in forced mode", with the cause: product, fault and zone, taken from `OPEN_ISSUES` or `CURRENT_DEFECTS` history.

Each command waits for its response (at most 10 s) before the next. A new command, especially a disarm, stops the current sequence. At the end of the sequence, the bridge rereads the state; if it is not reached, it says so (`arm_failed`).

Forcing arms over an opening left open. This is intended: an HA command must be obeyed, and the fault is announced.

## Maintenance mode

The app sends `alarmCmd` with `{"pwd": code, "value": "MAINTENANCE"}`, from alarm settings, behind a screen that distinguishes the roles `USER`, `SIMPLE_USER`, `ADVANCED_USER` and `INSTALLER`. With a `USER` role code, the panel answers `DENIED`; with the installer code, `ACK` (`authent: INSTALLER`). It is exited with `alarmCmd OFF`, the user code suffices.

In the bridge: "Maintenance" button (refused if the alarm is armed, greyed out during maintenance) and "End of maintenance" button (always available). The code used is `alarm_maintenance_code`, or failing that `alarm_pin`. During maintenance (`alarmMode=MAINTENANCE`), the alarm panel is published unavailable in HA. To rearm from maintenance, the bridge disarms first.

Do not try random codes: the panel may lock out (`authent: LOCKED`).

## History (`histo`)

Types: `OPEN_ISSUES`, `AUTOPROTECTION`, `CURRENT_DEFECTS`, `INACTIVE_PRODUCTS`, `UNACKED_EVENTS`, `EVENTS`, `ON_OFF`, `ALL`. The response arrives as `cdata:histo`, one message per entry.

- empty list: `{"index": …, "nbElemTot": 0, "step": 0}`;
- current fault: `{"defects": ["pile"], "product": {"nameCustom": …, "typeLong": "DMB", "typeShort": "DMB"}, "nbElemTot": 1, …}`;
- event: `{"event": {"name": "refusMiseEnMarche", "date": …, "accessCode": {"id": 1, "role": "USER"}, "zones": [{"id": 0, "nameCustom": …}]}, "index": n, "step": n}`.

`ALL` mixes refusals, gateway starts and other events; `ON_OFF` may be empty.

The bridge reads `ALL` (30 entries) at startup, 20 s after each panel event or response other than `ACK`, and from the "Read panel history" button. Each entry never seen before is written to `alarm_history.log` (data folder), one JSON line per entry, oldest first: `read_ts` (read time), `why`, `panel_date` (panel date), `name`, `entry`. An entry is identified without `index`, `step` or `nbElemTot`, which change on each new event. Never during an alarm command, nor while the radio is busy.

## `label`

```json
{"accessCodes": [{"id": 0, "role": "INSTALLER"}, {"id": 1, "role": "USER"}, …],
 "irVideo": [], "products": [], "system": {"nameCustom": …},
 "zones": [{"id": 0, "nameCustom": …}, {"id": 1, "nameCustom": …}, {"id": 3}, …]}
```

Zones are numbered from 0 here and in events, from 1 in `zoneCmd` and `zoneNState`.

## Corrections

- "`zoneCmd` only adds zones" (captures of 26/06/2026): false, `zoneCmd OFF` removes zones.
- "From full arming, `zoneCmd` is ignored": false on this firmware, `zoneCmd OFF` works from `alarmMode=ON`.
- "A single command is refused silently" (04 and 06/11/2026): the panel answered `DENIED`, but the bridge did not read the response.
- "Two commands 50 ms apart arm despite the fault": not reproduced; it is `FORCED_ON` that arms.
