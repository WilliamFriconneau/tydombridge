# TydomBridge — Wiki

Passerelle entre les boxs Delta Dore Tydom et les écosystèmes domotiques (Apple HomeKit, Home Assistant via MQTT).

## Navigation

| Page | Contenu |
|------|---------|
| [Installation](Installation.md) | Installer TydomBridge sur OpenWrt |
| [Configuration](Configuration.md) | Configurer via LuCI (Tydom, Alarme, MQTT, HomeKit) |
| [HomeKit](HomeKit.md) | Jumelage et utilisation avec Apple Home / Home Assistant |
| [MQTT](MQTT.md) | Bridge MQTT vers Home Assistant ou autre broker |
| [Alarme](Alarme.md) | Configuration de l'alarme, modes, forçage |
| [Alarme-Protocole](Alarme-Protocole.md) | Commandes, réponses et événements de la centrale, mesurés |
| [Tydom-API](Tydom-API.md) | API locale complète, tirée de l'application officielle |
| [Dépannage](Depannage.md) | Problèmes courants et solutions |
| [Développement](Developpement.md) | Build, architecture, contribution |

## Vue d'ensemble

```
Box Tydom (192.168.x.x:443)
       │  WebSocket TLS + Digest Auth
       ▼
  tydombridge (OpenWrt)
       │
       ├── HAP server :3702 ──► Apple Home
       ├── HAP server :3703 ──► Home Assistant (via intégration HomeKit)
       ├── MQTT broker ──────► Home Assistant / domotique
       └── HTTP admin :8080 ──► Panneau de configuration
```

## Fonctionnalités

- **Multi-bridge HomeKit** : plusieurs bridges HAP indépendants sur des ports différents
- **Alarme Tydom** : exposée comme système de sécurité HomeKit (Armé domicile / nuit / absence)
- **Volets, lumières, thermostats, capteurs** : synchronisés automatiquement
- **MQTT** : publication de l'état de chaque appareil
- **LuCI natif** : interface de configuration intégrée à OpenWrt 24+
- **Persistance** : configuration et jumelage HomeKit survivent aux mises à jour firmware

## Versions

| Version | Notes |
|---------|-------|
| 3.3.0 | Panneau « Tydom » dans HA : carte des connexions, appareils, passerelle, réseau, statistiques, capacités (lecture seule) |
| 3.2.1 | Radio ménagée après un ordre d'alarme (pas d'acquittement au désarmement, pas de relecture complète, volets retenus 3 s) |
| 3.2.0 | Boutons « Maintenance » et « Fin de maintenance », alarme indisponible pendant la maintenance, code de maintenance à part |
| 3.1.0 | Passages entre modes sans désarmement (`zoneCmd ON/OFF`), chaque commande attend son ACK/DENIED, forçage puis acquittement si refus |
| 3.0.0 | Entités tirées des métadonnées, réponse ACK/DENIED lue, armement forcé d'emblée en option, messages inconnus journalisés |
| 1.0.7 | Binary musl statique — correction critique pour OpenWrt |
| 1.0.6 | Watchdog infini, crashloop corrigé |
| 1.0.5 | LuCI moderne (menu.d + ACL + JS view) |
| 0.2.x  | Anciennes versions LuCI CBI |
