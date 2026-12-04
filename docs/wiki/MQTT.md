# MQTT

TydomBridge publie chaque appareil Tydom vers un broker MQTT, avec la découverte automatique de Home Assistant (`homeassistant/<composant>/<préfixe>/<id>/config`). Le préfixe par défaut est `tydombridge`. Un appareil est identifié par `<device_id>_<endpoint_id>`.

## Disponibilité

`<préfixe>/status` vaut `online` ou `offline` (message retenu, et testament MQTT). Toutes les entités en dépendent.

## Entités dédiées

| Appareil | Sujets d'état | Sujets de commande |
|---|---|---|
| Alarme | `alarm_control_panel/<id>/state`, `…/attributes` | `alarm_control_panel/<id>/set_alarm_state` (`ARM_AWAY`, `ARM_HOME`, `ARM_NIGHT`, `DISARM`) |
| Boutons d'alarme | | `button/<id>/panic`, `button/<id>/ack`, `button/<id>/maintenance`, `button/<id>/maintenance_end` |
| Mode dégradé | `binary_sensor/<id>_degraded/state` | |
| Défaut signalé par la centrale | `sensor/<id>_defect/state` (phrase en clair) | |
| Zone déclenchée | `binary_sensor/alarm_zone_<n>_triggered/state` | |
| Volet | `cover/<id>/current_position`, `…/attributes` | `cover/<id>/set_position` (0-100), `cover/<id>/set_positionCmd` (`UP`, `DOWN`, `STOP`) |
| Lumière | `light/<id>/current_level` | `light/<id>/set_level`, `light/<id>/set_levelCmd` |
| Prise, interrupteur | `switch/<id>/state` | `switch/<id>/set_state` |
| Serrure | `lock/<id>/state` | `lock/<id>/set_state` |
| Thermostat | `climate/<id>/…` | `set_temperature`, `set_mode`, `set_preset_mode` |
| Scénario | | `scene/scene_<id>/set` |
| Réflexe incendie | `fire_reflex/state` | |
| Pont | | `bridge/refresh/set` (relire la passerelle), `bridge/kill/set` (redémarrer le pont) |

Les commandes d'alarme sont reçues en QoS 0, et un message retenu n'est jamais exécuté : rien n'est rejoué au retour du broker.

## Entités tirées des métadonnées

Depuis la 3.0, chaque point de donnée et chaque commande que la passerelle déclare (`/devices/meta`, `/devices/cmeta`, voir [Tydom-API](Tydom-API.md)) devient une entité rattachée au même appareil HA. On lit et on écrit donc tout ce que la passerelle offre, y compris pour un type d'appareil que le pont ne connaît pas.

| Point déclaré | Entité |
|---|---|
| booléen en lecture | `binary_sensor` (classe déduite du nom : pile, autoprotection, fumée, eau, problème) |
| nombre en lecture | `sensor` (unité convertie : `degC` → °C…) |
| énumération ou texte en lecture | `sensor` (énumération avec ses valeurs) |
| booléen en lecture-écriture | `switch` |
| nombre en lecture-écriture | `number` (bornes et pas de la passerelle) |
| énumération en lecture-écriture | `select` |
| énumération en écriture seule | un `button` par valeur (`recFav` FAVORIT1, `localisation` START…) |
| commande avec le code seul (`ackEventCmd`, `authentCmd`) | `button` |
| commande avec un petit paramètre numérique (`irvCmd` 1 à 4) | un `button` par valeur, désactivé par défaut |

Sujets : état `<préfixe>/meta/<id>/<point>/state`, commande `<préfixe>/meta/<id>/<clé>/set`. Les entités qui doublent une entité dédiée (position, défauts déjà exposés, état d'alarme) sont créées désactivées.

Garde-fous :

- jamais exposés : `modeAsso` (association), `kernelDownloadForced` (firmware), `alarmCmd`, `zoneCmd`, `partCmd` (l'armement passe par le panneau d'alarme et sa logique de refus) ; jamais de bouton `MAINTENANCE`, `PANIC`, `TEST` ;
- chaque valeur est contrôlée contre les métadonnées (valeur d'énumération, bornes) avant d'être envoyée ;
- pendant une détection de fumée (réflexe incendie), seuls `positionCmd` `UP` / `UP_SLOW` et `position` 100 passent ;
- commandes en QoS 0, messages retenus ignorés.

## Vitesse lente des volets

`cover_slow` (`off`, `down`, `all`) remplace `DOWN` par `DOWN_SLOW` (et `UP` par `UP_SLOW` avec `all`), ainsi qu'une position 0 ou 100. `cover_slow_only` limite à certains volets par leur nom. Seuls les déplacements complets peuvent être lents. Sur les volets X3D essayés le 9 novembre 2026, `DOWN_SLOW` est accepté mais ignoré par le moteur : l'option reste à `off` tant qu'un moteur ne l'a pas prouvée.
