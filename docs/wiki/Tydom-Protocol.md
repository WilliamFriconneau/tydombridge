# Protocole Tydom — Référence complète

Documentation des communications entre TydomBridge et la box Delta Dore Tydom,
fondée sur l'analyse de tydom2mqtt, node-tydom-client, hass-deltadore-tydom-component
et les observations directes (v1.0.42).

---

## Connexion

### Transport

- **Protocole** : WebSocket over TLS (port 443)
- **Host local** : `192.168.x.x:443` (IP de la box Tydom)
- **Host cloud** : `mediation.tydom.com:443`
- **TLS** : SSL_OP_LEGACY_SERVER_CONNECT requis en mode local (box TLS ancienne génération)
- **Vérification certificat** : désactivée (`SSL_VERIFY_NONE`)

### Authentification — HTTP Digest (RFC 7616)

La connexion se fait en 3 phases :

**Phase 1 — Défi Auth (HTTP GET simple)**
```
GET /mediation/client?mac=<MAC>&appli=1 HTTP/1.1
→ 401 Unauthorized + WWW-Authenticate: Digest realm="...", nonce="...", qop="auth"
```

**Phase 2 — Calcul du header Digest**
```
HA1 = MD5("<MAC>:<realm>:<password>")
HA2 = MD5("GET:/mediation/client?mac=<MAC>&appli=1")
response = MD5("<HA1>:<nonce>:<nc>:<cnonce>:<qop>:<HA2>")
```
Le username est le **MAC de la box** (ex: `001a25xxxxxx`), le password est le **mot de passe Tydom**.

**Phase 3 — Upgrade WebSocket avec Authorization**
```
GET /mediation/client?mac=<MAC>&appli=1 HTTP/1.1
Upgrade: websocket
Connection: Upgrade
Authorization: Digest username="<MAC>", ...
```

### HTTP-over-WebSocket

Tydom encapsule des messages HTTP dans des frames WebSocket Binary.
Format : un message HTTP classique (requête ou réponse) envoyé comme payload binaire.

En mode remote (cloud), les requêtes sont préfixées par `\x02` (STX byte).

### Multiplexage — Transac-Id

Chaque requête inclut un header `Transac-Id: <timestamp><counter>` pour matcher
la réponse. Les push notifications (PUT asynchrones du Tydom) n'ont pas de Transac-Id.

**Architecture connexion unique** : la box Tydom est un petit appareil qui supporte
une seule connexion WebSocket. TydomBridge utilise donc une seule connexion avec
deux "canaux" logiques via le split read/write :
- **Writer** : send des requêtes HTTP-over-WebSocket
- **Reader** (message pump) : lit TOUS les messages entrants et route :
  - Réponse avec `Transac-Id` connu → forwarded au `request()` en attente via oneshot channel
  - `PUT /devices/.../data` sans Transac-Id → push callback → mise à jour du store

### Chunked Transfer Encoding

Les réponses Tydom peuvent utiliser le chunked encoding. Le client doit parser
et retirer les headers de chunks (`<hex_size>\r\n<data>\r\n`) du body.

---

## API REST Tydom (sur WebSocket)

### Lecture de tous les devices

```
GET /devices/data
→ [{id, name, endpoints: [{id, error, data: [{name, validity, value}]}]}]
```

### Config / noms des endpoints

```
GET /configs/file
→ {endpoints: [{id_device, id_endpoint, name, ...}]}
```

### Commande device — données

```
PUT /devices/{device_id}/endpoints/{endpoint_id}/data
Content-Type: application/json
[{"name": "<data_point>", "value": "<value>"}]
```

### Commande device — cdata (commandes complexes)

```
PUT /devices/{device_id}/endpoints/{endpoint_id}/cdata?name=<cmd_name>
Content-Type: application/json
{...body...}
```

---

## Push Notifications (temps réel)

La box Tydom envoie des notifications push en temps réel via le WebSocket persistant.
Format : `PUT /devices/{device_id}/endpoints/{endpoint_id}/data HTTP/1.1`
avec le même body que les réponses GET.

**Déclencheurs** : mouvement physique d'un volet, changement d'état alarme, etc.

TydomBridge maintient une connexion WebSocket dédiée pour ces push notifications,
avec reconnexion automatique (backoff 2s → max 30s en local).

---

## Commandes par type d'appareil

### Volets / Stores (WindowCovering)

| Data Point | Type | Valeurs | Description |
|------------|------|---------|-------------|
| `position` | 0-100 | int | Position (0=fermé, 100=ouvert) — **commande directe** |
| `positionCmd` | string | `UP`, `DOWN`, `STOP` | Commande de mouvement |
| `slope` | 0-100 | int | Inclinaison (stores vénitiens) |
| `obstacleDefect` | bool | — | Détection d'obstacle |

```json
// Aller à 50%
[{"name": "position", "value": "50"}]

// Stop
[{"name": "positionCmd", "value": "STOP"}]
```

> **Important** : `positionCmd` n'accepte PAS de valeur numérique.
> Toujours utiliser `position` pour une valeur numérique.

### Lumières dimmables (DimmableLight)

| Data Point | Type | Description |
|------------|------|-------------|
| `level` | 0-100 | Luminosité (0=éteint, 100=plein) |
| `levelCmd` | string | Dernière commande |

```json
[{"name": "level", "value": "75"}]
```

### Lumières ON/OFF et prises (OnOffLight / OnOffPluginUnit)

```json
[{"name": "level", "value": "100"}]  // ON
[{"name": "level", "value": "0"}]    // OFF
// ou pour les prises :
[{"name": "plugCmd", "value": "ON"}]
[{"name": "plugCmd", "value": "OFF"}]
```

### Portails / Portes de garage (GarageDoor)

```json
[{"name": "levelCmd", "value": "ON"}]   // Ouvrir
[{"name": "levelCmd", "value": "OFF"}]  // Fermer
[{"name": "levelCmd", "value": "STOP"}] // Stop
```

### Portes automatiques / Interphone (DoorLock)

```json
[{"name": "podPosition", "value": "OPEN"}]
[{"name": "podPosition", "value": "CLOSE"}]
```

### Thermostats

| Data Point | Type | Valeurs | Description |
|------------|------|---------|-------------|
| `setpoint` | float | 8.0-30.0 | Consigne de température |
| `temperature` | float | lecture seule | Température ambiante |
| `hvacMode` | string | `NORMAL`, `STOP`, `ANTI_FROST` | Mode de fonctionnement |
| `thermicLevel` | string | `ANTI_FROST`, `ECO`, `MODERATO`, `MEDIO`, `COMFORT`, `STOP` | Niveau thermique |
| `authorization` | string | `HEATING`, `STOP` | Autorisation de chauffe |

```json
// Consigne 21°C
[{"name": "setpoint", "value": "21.5"}]

// Mode éco
[{"name": "thermicLevel", "value": "ECO"}]
```

### Alarme (AlarmPanel)

#### États lus (push/poll)

| Champ | Valeurs | Description |
|-------|---------|-------------|
| `alarmMode` | `OFF`, `ON`, `ZONE`, `PART`, `MAINTENANCE` | Mode d'armement |
| `alarmState` | `OFF`, `ON`, `DELAYED`, `QUIET`, `ALARM` | État actuel |
| `alarmSOS` | bool | **SOS actif** — priorité absolue → HA `triggered` même si alarmMode=OFF |
| `zone1State`…`zone8State` | `ON`, `OFF`, `UNUSED` | État par zone (système moderne) |
| `part1State`…`part4State` | `ON`, `OFF`, `UNUSED` | État par partition (ancien système, CTX60) |
| `systOpenIssue` | bool | Problème d'ouverture système |

**alarmMode → HA state mapping** (priorité décroissante) :

| alarmMode | alarmState | HA state |
|-----------|-----------|----------|
| any | (si `alarmSOS=true`) | `triggered` |
| any | `ON`, `QUIET`, `ALARM` | `triggered` |
| any | `DELAYED` | `pending` |
| `ON`, `VACATION`, `CUSTOM` | `OFF` | `armed_away` |
| `ZONE`, `PART`, `HOME_ARM` | `OFF` | zone-based ↓ |
| `NIGHT_ARM` | `OFF` | `armed_night` (direct, sans zones) |
| `OFF`, `MAINTENANCE` | `OFF` | `disarmed` (MAINTENANCE → entité unavailable dans HA) |

**Zone-based HA state (v1.0.151+)** — pour `alarmMode=ZONE` uniquement :

`alarmMode=ZONE` ne distingue pas armed_home de armed_night.
La décision se fait en comparant les zones actives (`zone1State`…`zone8State`) avec la config :

| Zones actives | Comparaison config | HA state |
|---|---|---|
| exactement `zones_home` | match | `armed_home` |
| exactement `zones_night` | match | `armed_night` |
| autre combinaison connue | aucun match | `armed_custom_bypass` |
| zones vides (push pas encore reçu) | fallback | `armed_home` |

Config (env vars) : `ALARM_ZONES_HOME=1` → `zones_home=[1]` ; `ALARM_ZONES_NIGHT=1,2` → `zones_night=[1,2]`.

**Events cdata (eventAlarm)** — format `{ "event": { "name": "<type>", "zones": [...] } }` :

| event.name | Description | Zone IDs |
|-----------|-------------|----------|
| `arret` | Désarmement | — |
| `marcheTotale` | Armement total (absent) | — |
| `marcheZone` | Armement partiel | 0-basé dans l'event → +1 pour comparaison config |
| `preAlarm` | Délai d'entrée (`DELAYED`) | — |
| `intrusion` | Intrusion détectée (`triggered`) | — |

> **⚠ Zone IDs** : dans les events `marcheZone`, Tydom envoie des IDs **0-basés** (`{"id": 0}` = zone 1). La config `ALARM_ZONES_HOME/NIGHT` utilise des IDs **1-basés**. Le bridge normalise automatiquement.

#### Commandes

**Armement total (absence)**
```
PUT /cdata?name=alarmCmd
{"value": "ON", "pwd": "<code>"}
```

**Désarmement**
```
PUT /cdata?name=alarmCmd
{"value": "OFF", "pwd": "<code>"}
```

**Panic**
```
PUT /cdata?name=alarmCmd
{"value": "PANIC", "pwd": "<code>"}
```

**Armement partiel (zones)**
```
PUT /cdata?name=zoneCmd
{"value": "ON", "pwd": "<code>", "zones": [1, 2]}
```
> `zones` est un **tableau JSON** d'entiers. Supporte plusieurs zones en un seul appel (ex: `[1,2]` pour armer zones 1 et 2 simultanément). Format confirmé par homebridge-tydom (non-legacy) et capture app officielle.

**ACK événement / réinitialisation**
```
PUT /cdata?name=ackEventCmd
{"pwd": "<code>"}
```

#### Historique des événements (`histo`, lecture seule)

Confirmé dans le `cmeta` de l'endpoint alarme (capture MITM de l'app officielle) et implémenté dans
[`hass-deltadore-tydom-component`](https://github.com/CyrilP/hass-deltadore-tydom-component)
(`tydom_client.py::get_historic_cdata` + `tydom_devices.py::get_events`/`_format_alarm_event`).

**Requête**
```
GET /devices/<id>/endpoints/<id>/cdata?name=histo&type=<TYPE>&indexStart=<N>&nbElem=<N>
```

| Paramètre | Type / valeurs | Description |
|-----------|---------------|-------------|
| `type` | `ALL`, `EVENTS`, `UNACKED_EVENTS`, `OPEN_ISSUES`, `ON_OFF`, … (selon firmware) | Filtre du type d'historique |
| `indexStart` | numeric (0-1023 selon modèle) | Offset de pagination |
| `nbElem` | numeric (1-50 ou 1-1024 selon modèle) | Nombre d'éléments à retourner |

**Réponse** — un élément par entrée d'historique :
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

→ Chaque événement contient : nom (mêmes valeurs que les `eventAlarm` push —
`arret`/`marcheTotale`/`marcheZone`/`intrusion`/…), date, zones concernées,
code d'accès utilisé (avec son nom personnalisé) et le produit déclencheur.
Permet de reconstituer l'historique complet sans dépendre du flux temps réel
(utile en complément de `audit_log.rs`, qui ne capture que les événements vus
en direct depuis le démarrage du bridge).

#### Correspondance HAP ↔ Tydom

| HAP SecuritySystemTargetState | Tydom command |
|-------------------------------|---------------|
| 0 = StayArm (domicile) | `zoneCmd ON` avec zones config HOME |
| 1 = AwayArm (absence) | `alarmCmd ON` |
| 2 = NightArm | `zoneCmd ON` avec zones config NIGHT |
| 3 = Disarmed | `alarmCmd OFF` |

---

## Keepalive et mise à jour

### Architecture connexion unique (v1.0.42+)

TydomBridge utilise **une seule connexion WebSocket** :

- **`POST /refresh/all` toutes les 30s** (keepalive)
  - Maintient la connexion TCP active
  - Cause Tydom à pousser l'état frais de TOUS les devices via le pump
  - La réponse `200 OK` confirme que la connexion est vivante
  - Si timeout → déconnexion et reconnexion automatique (backoff 2s → 30s)

- **Message pump** (tâche de fond sur la même connexion)
  - Reçoit tous les messages WebSocket entrants
  - Route par `Transac-Id` : réponses aux requêtes en cours
  - `PUT /devices/.../data` sans match → `update_from_tydom_push()` → HAP EVENT push

> **Pourquoi `POST /refresh/all` et pas WS Ping ?**
> La box Tydom est un petit appareil. Un WS Ping standard garde juste le TCP ouvert
> mais ne rafraîchit pas l'état des devices. `POST /refresh/all` fait les deux.

### Séquence de démarrage

```
1. connect() → TLS + Digest Auth + WebSocket upgrade → split(writer, reader)
2. spawn message_pump(reader) ← commence à écouter immédiatement
3. GET /configs/file         → noms des devices (routed par transac-id)
4. POST /refresh/all         → Tydom rafraîchit son état interne
5. GET /devices/data         → lecture état initial complet (6 kB typiquement)
6. load_devices()            → DeviceStore rempli → HomeKit voit les 9 accessories
7. boucle : every 30s POST /refresh/all (keepalive + push updates)
```

### Chemin d'une mise à jour temps réel

```
Volet bouge physiquement
  → Tydom box push : PUT /devices/{id}/endpoints/{ep}/data [{name:"position",value:"75"}]
  → message pump reçoit (pas de transac-id → pas de pending match)
  → handle_push_notification() → bridge.update_from_tydom_push()
  → DeviceStore mis à jour → DeviceEvent::DeviceUpdated
  → HapConn.build_hap_event() → EVENT/1.0 200 OK aux clients subscribed
  → Apple Home / Home Assistant voit la mise à jour en <1s
```

---

## Variables d'environnement

| Variable | Défaut | Description |
|----------|--------|-------------|
| `TYDOM_MAC` | — | MAC de la box Tydom |
| `TYDOM_PASSWORD` | — | Mot de passe Tydom |
| `TYDOM_LOCAL_IP` | — | IP locale de la box |
| `TYDOM_CONNECTION_MODE` | `local` | `local` / `cloud` / `auto` |
| `HOMEKIT_BRIDGES` | auto | JSON array de bridges HAP |
| `ALARM_PIN` | — | Code PIN de l'alarme |
| `ALARM_BRIDGE_MODE` | `Proxy` | Mode pont alarme |
| `HTTP_BIND` | `0.0.0.0:8080` | Bind du panneau admin |

---

## Références

- `src/tydom/client.rs` — Connexion TLS/WebSocket, Digest auth, HTTP-over-WS
- `src/tydom/mod.rs` — TydomClient : connexion, keepalive, reconnexion auto
- `src/bridge/mod.rs` — DeviceStore, update_from_tydom_push, events_tx
- `src/bridge/device.rs` — Types d'appareils, AlarmState, clusters
- `examples/sources/tydom2mqtt/` — Implémentation Python de référence (MrWiWi)
- `examples/sources/node-tydom-client/` — Client TypeScript de référence
