# TydomBridge — Wiki

Gateway between Delta Dore Tydom boxes and home automation ecosystems (Apple HomeKit, Home Assistant over MQTT).

## Navigation

| Page | Content |
|------|---------|
| [Installation](Installation.md) | Install TydomBridge on OpenWrt |
| [Configuration](Configuration.md) | Configure via LuCI (Tydom, Alarm, MQTT, HomeKit) |
| [HomeKit](HomeKit.md) | Pairing and use with Apple Home / Home Assistant |
| [MQTT](MQTT.md) | MQTT bridge to Home Assistant or another broker |
| [Alarm](Alarme.md) | Alarm setup, modes, forcing |
| [Alarm protocol](Alarme-Protocole.md) | Commands, responses and panel events, measured |
| [Tydom API](Tydom-API.md) | Complete local API, derived from the official app |
| [Troubleshooting](Depannage.md) | Common issues and solutions |
| [Development](Developpement.md) | Build, architecture, contribution |

## Overview

```
Tydom box (192.168.x.x:443)
       │  TLS WebSocket + Digest Auth
       ▼
  tydombridge (OpenWrt)
       │
       ├── HAP server :3702 ──► Apple Home
       ├── HAP server :3703 ──► Home Assistant (via HomeKit integration)
       ├── MQTT broker ──────► Home Assistant / home automation
       └── HTTP admin :8080 ──► Configuration panel
```

## Features

- **Multi-bridge HomeKit**: multiple independent HAP bridges on different ports
- **Tydom alarm**: exposed as a HomeKit security system (Home / Night / Away armed states)
- **Shutters, lights, thermostats, sensors**: synchronized automatically
- **MQTT**: publishes each device's state
- **Native LuCI**: configuration interface integrated into OpenWrt 24+
- **Persistence**: configuration and HomeKit pairing survive firmware updates

## Versions

| Version | Notes |
|---------|-------|
| 3.3.0 | "Tydom" panel in HA: connection map, devices, gateway, network, statistics, capabilities (read-only) |
| 3.2.1 | Radio spared after an alarm command (no acknowledgment on disarm, no full reread, shutters held for 3 s) |
| 3.2.0 | "Maintenance" and "End of maintenance" buttons, alarm unavailable during maintenance, separate maintenance code |
| 3.1.0 | Transitions between modes without disarming (`zoneCmd ON/OFF`), each command waits for its ACK/DENIED, forcing then acknowledgment if refused |
| 3.0.0 | Entities derived from metadata, ACK/DENIED response read, forced arming from the start as an option, unknown messages logged |
| 1.0.7 | Static musl binary — critical fix for OpenWrt |
| 1.0.6 | Infinite watchdog, crashloop fixed |
| 1.0.5 | Modern LuCI (menu.d + ACL + JS view) |
| 0.2.x  | Older LuCI CBI versions |
