# Tydom MQTT Bridge

A bridge between a **Delta Dore Tydom** gateway (Tyxal+ alarm, covers, lights) and **Home Assistant**, over MQTT. It is a
single static Rust program and runs as a Home Assistant OS add-on or on any Linux machine.

> Not affiliated with Delta Dore. The Tydom protocol is undocumented; this work comes from reading the traffic of a
> gateway and from other open projects listed below.

## Features

- **Local connection** to the gateway (WebSocket over TLS, digest authentication), or through the Delta Dore relay;
  several gateway addresses tried in order, automatic reconnection and watchdogs.
- **Home Assistant MQTT discovery**: one entity per attribute and per command the gateway declares.
- **Tyxal+ alarm**: arm away / home / night by zones, disarm, panic, acknowledgement; each order waits for the panel's
  ACK or DENIED; optional forced arming; a "degraded mode" sensor; who armed or disarmed; the zone and detector that
  triggered; an append-only audit log.
- **Covers**: position, stop, optional slow moves, a watchdog for orders that had no effect.
- **Fire reflex**: opens every cover when smoke detectors (zigbee2mqtt) confirm a fire, even when Home Assistant is down.
- **Read-only diagnostics**: a JSON API and a small page (Home Assistant ingress), `/api/health` for watchdogs.

## Install

### Home Assistant OS add-on

Add the repository `https://github.com/WilliamFriconneau/ha-addons` in *Settings → Add-ons → Add-on store → ⋮ →
Repositories*, then install **TydomBridge**. The add-on downloads the release binary of its version and checks it
against the published `SHA256SUMS`. It needs an MQTT broker (the Mosquitto add-on).

### Binary

Each [release](../../releases) holds static Linux programs (`tydombridge-linux-x64`, `tydombridge-linux-arm64`) and
their checksums. Configuration is read from environment variables: see [`.env.example`](.env.example).

```sh
sha256sum -c --ignore-missing SHA256SUMS
set -a; . ./.env; set +a
./tydombridge-linux-x64
```

### From source

```sh
cargo test --locked
cargo build --release --locked
```

## Documentation

French notes in [`docs/wiki`](docs/wiki): [installation](docs/wiki/Installation.md),
[configuration](docs/wiki/Configuration.md), [MQTT](docs/wiki/MQTT.md), [alarm](docs/wiki/Alarme.md),
[alarm protocol](docs/wiki/Alarme-Protocole.md), [Tydom protocol](docs/wiki/Tydom-Protocol.md),
[Tydom API](docs/wiki/Tydom-API.md), [troubleshooting](docs/wiki/Depannage.md),
[development](docs/wiki/Developpement.md). Some pages still describe the former OpenWrt and HomeKit deployment.

## Credits

Protocol knowledge also comes from [hass-deltadore-tydom-component](https://github.com/CyrilP/hass-deltadore-tydom-component)
and [homebridge-tydom](https://github.com/mgcrea/homebridge-tydom).

## License

[GNU Affero General Public License v3.0](LICENSE).
