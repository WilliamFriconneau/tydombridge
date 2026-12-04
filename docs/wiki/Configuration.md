# Configuration

La configuration se fait entièrement via **Services → TydomBridge** dans LuCI.
L'interface est divisée en 5 onglets.

---

## Onglet Statut

Vue en temps réel. Mise à jour automatique toutes les 10 secondes.

| Indicateur | Description |
|-----------|-------------|
| Service | Version en cours, état (En ligne / Hors ligne) |
| Box Tydom | Connexion établie ou en attente, MAC, mode, dernière sync |
| Appareils | Nombre d'appareils Tydom synchronisés |
| Clients HomeKit | Nombre de contrôleurs HomeKit connectés |

**QR codes** : chaque bridge HomeKit affiche son QR code de jumelage. Cliquer sur "↓ Télécharger SVG" pour sauvegarder.

**Boutons** : ↺ Redémarrer, ■ Arrêter, → Panneau admin (port 8080).

> Si le statut affiche "Service hors ligne" et que la MAC n'est pas configurée, un message guide vers l'onglet Tydom.

---

## Onglet Tydom

Connexion à la box Delta Dore.

| Champ | Description | Exemple |
|-------|-------------|---------|
| Adresse MAC | 12 caractères, sans séparateur. Visible dans l'app Tydom ou sur l'étiquette. | `001A25XXXXXX` |
| Mot de passe | Mot de passe du compte Tydom | |
| IP locale | IP de la box sur le réseau local. Laisser vide pour utiliser mDNS (`<MAC>.local`) | `192.168.1.X` |
| Mode | `Local uniquement` / `Auto (local puis cloud)` / `Cloud uniquement` | `Local uniquement` |

**Recommandation** : utiliser le mode **Local uniquement** pour éviter la dépendance au cloud Delta Dore.

La MAC se trouve :
- Dans l'app Tydom : Paramètres → Ma Tydom → Infos
- Sur l'étiquette au dos de la box
- Format habituel : `001A25XXXXXX`

---

## Onglet MQTT

Publication de l'état des appareils vers un broker MQTT (optionnel).

| Champ | Description | Défaut |
|-------|-------------|--------|
| Activer MQTT | Active/désactive le bridge MQTT | Off |
| Broker | Adresse IP ou hostname du broker | `127.0.0.1` |
| Port | Port TCP du broker | `1883` |
| Identifiant | Login MQTT (optionnel) | |
| Mot de passe | Mot de passe MQTT (optionnel) | |
| Préfixe de topic | Préfixe des topics publiés | `tydom` |

Format des topics publiés : `<préfixe>/<device_id>/state`

Voir [MQTT](MQTT.md) pour les détails d'intégration avec Home Assistant.

---

## Onglet Alarme

Configuration du système d'alarme Tydom dans HomeKit.

| Champ | Description | Défaut |
|-------|-------------|--------|
| Nom dans HomeKit | Nom affiché dans l'app Maison | `Alarme Maison` |
| Code PIN alarme | Code numérique pour armer/désarmer | |
| Mode bridge | `Proxy` (commandes HomeKit → Tydom) ou `Passthrough` (lecture seule) | `Proxy` |
| Auto-acknowledge | Acquitte les défauts automatiquement avant armement | ✓ activé |
| Zones Domicile | Numéros de zones pour le mode "Domicile" HomeKit. Vide = toutes les zones | |
| Zones Nuit | Numéros de zones pour le mode "Nuit" HomeKit | |
| Zones Absence | Numéros de zones pour le mode "Absence" HomeKit | |

**Mode Proxy** (recommandé) : TydomBridge reçoit les commandes HomeKit et les traduit en commandes Tydom.

**Auto-acknowledge** : avant d'armer, acquitte automatiquement les défauts mineurs (ex: capteur ouvert). Recommandé pour éviter les blocages.

**Zones** : si vide, toutes les zones Tydom sont armées. Séparer les numéros par des virgules : `1,2`.

L'alarme est détectée automatiquement dans la liste des appareils Tydom — pas besoin de l'identifier manuellement.

Voir [Alarme](Alarme.md) pour les détails.

---

## Onglet HomeKit

Configuration des bridges HomeKit et du serveur HTTP.

### Écoute panneau admin
Port du serveur HTTP. Défaut : `0.0.0.0:8080`.

### Bridges HomeKit

Chaque bridge est un accessoire HomeKit indépendant, visible dans l'app Maison.

| Colonne | Description |
|---------|-------------|
| Nom | Nom affiché dans HomeKit |
| PIN jumelage | Code PIN affiché en vert — à saisir lors du jumelage (ou scanner le QR code) |
| port XXXX | Port TCP utilisé par ce bridge |

**Ajouter un bridge** : cliquer sur "+ Ajouter un bridge". Le port et le PIN sont générés automatiquement.

**Supprimer un bridge** : cliquer sur ✕. Les données de jumelage existantes dans `/etc/tydombridge/bridge_N.json` ne sont pas supprimées automatiquement.

> ⚠ Ne pas modifier le PIN d'un bridge déjà jumelé — cela invalide le jumelage et nécessite de re-jumeler tous les appareils.

---

## Configuration UCI directe

La configuration est stockée dans `/etc/config/tydombridge`. Elle peut être éditée directement :

```bash
uci show tydombridge
uci set tydombridge.config.tydom_mac='001A25XXXXXX'
uci set tydombridge.config.tydom_password='votre_mot_de_passe'
uci commit tydombridge
/etc/init.d/tydombridge restart
```

### Structure UCI

```
config tydombridge 'config'        # Configuration principale
    option tydom_mac       '001A25XXXXXX'
    option tydom_password  '...'
    option tydom_local_ip  '192.168.1.X'
    option connection_mode 'local'
    option http_bind       '0.0.0.0:8080'
    option alarm_name      'Alarme Maison'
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

config homekit_bridge              # Bridge HomeKit (une section par bridge)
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

## Add-on Home Assistant

| Option | Défaut | Rôle |
|---|---|---|
| `tydom_mac` | | adresse MAC de la passerelle (12 caractères) |
| `tydom_password` | | mot de passe de la passerelle |
| `tydom_hosts` | | adresses essayées dans l'ordre, séparées par des virgules |
| `alarm_name`, `alarm_pin` | | nom et code de l'alarme |
| `alarm_zones_home`, `alarm_zones_night`, `alarm_zones_away` | `1`, `1,2`, vide | zones de chaque mode (vide = tout) |
| `alarm_force_arm` | `true` | un armement refusé est forcé (`FORCED_ON`) |
| `alarm_force_arm_always` | `false` | l'armement part directement en `FORCED_ON` |
| `alarm_maintenance_code` | vide | code des boutons de maintenance (installateur ou maître) ; vide = `alarm_pin` |
| `cover_slow`, `cover_slow_only` | `off`, vide | vitesse lente des volets, voir [MQTT](MQTT.md#vitesse-lente-des-volets) |
| `mqtt_host`, `mqtt_port`, `mqtt_user`, `mqtt_password`, `mqtt_topic_prefix` | | broker |
| `fire_reflex`, `smoke_detectors` | | réflexe incendie (ouvre les volets sur fumée confirmée) |
| `healthcheck_url`, `healthcheck_ha_url` | | sondes de vie externes |
| `log_level` | `info` | niveau du journal |

## Page de visualisation

L'add-on ajoute un panneau « Tydom » dans la barre latérale de Home Assistant (ingress). Lecture seule, rafraîchie toutes les 10 s :

- carte des connexions : broker MQTT, pont, passerelle (IP, MAC, sessions locales), relais Delta Dore (sessions, accès internet), appareils X3D ;
- appareils : état (alarme et zones, position des volets), défauts en cours ;
- passerelle : modèle, versions, heure, lever et coucher du soleil, mise à jour, protocoles, LED, dates d'arrêt et de démarrage ;
- réseau de la passerelle : IP, masque, passerelle, DNS, DHCP, accès internet ;
- statistiques : durée de marche, mémoire, reconnexions, dernier message, mode dégradé, base de la passerelle, zones ;
- capacités : limites de la passerelle (appareils, pièces, groupes, scénarios, programmes).

La page (`/`) et ses données (`/api/view`) ne répondent qu'au proxy ingress de HA, ou avec l'en-tête `X-Tydom-Auth` : les adresses ne sont pas lisibles depuis le réseau sans mot de passe. Les informations de la passerelle sont relues au plus toutes les 5 minutes (lectures locales, sans trafic radio).

