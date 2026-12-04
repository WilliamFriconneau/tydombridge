# API locale Tydom — référence tirée de l'application officielle

Source : l'application Tydom Android 4.20 (décompilée), recoupée par des lectures sur une Tydom 1.0 (firmware 03.15.31) le 9 novembre 2026. Le transport (WebSocket TLS, digest, HTTP dans le WebSocket, `Transac-Id`) est décrit dans [Tydom-Protocol](Tydom-Protocol.md) ; l'alarme dans [Alarme-Protocole](Alarme-Protocole.md).

## Sessions

`GET /configs/gateway/status` donne le nombre de sessions ouvertes : 2 locales au plus (`"local": {"connections": "1/2"}`), 10 par le relais `mediation.tydom.com` (`"mediation": {"connections": "1/10"}`). Le pont en local et l'application (ou un outil) par le relais peuvent donc travailler en même temps.

## Ce que l'application sait demander

L'application range chaque requête dans une file de tâches (`bu.n0`). La liste complète, qui est aussi la liste des fonctions de l'API :

| Domaine | Tâches |
|---|---|
| Appareils | `GET_DEVICES`, `GET_DEVICES_META`, `GET_DEVICE_META`, `GET_DEVICE_CMETA`, `GET_DEVICES_DATA`, `GET_DEVICE_DATA`, `GET_ENDPOINT_DATA`, `GET_DEVICE_ACCESS`, `GET_ENDPOINT_ACCESS`, `SET_DEVICE_DATA`, `SET_DEVICE_DATA_AND_WAIT_IDLE`, `GET_DEVICE_CDATA`, `SET_DEVICE_CDATA`, `DELETE_DEVICE`, `DELETE_ENDPOINT`, `PUT_UPDATE_DEVICE`, `PUT_UPDATE_ENDPOINT`, `DISCOVER` |
| Pièces (areas) | `GET_AREAS`, `GET_AREAS_META`, `GET_AREA_META`, `GET_AREA_CMETA`, `GET_AREAS_DATA`, `GET_AREA_DATA`, `GET_AREA_ACCESS`, `SET_AREA_DATA`, `GET_AREA_CDATA`, `SET_AREA_CDATA`, `DELETE_AREA`, `PUT_UPDATE_AREA`, `POST_AREA`, `DISCOVER_AREA`, `STOP_AREA_DISCOVER`, `POST_AREA_PRODUCT_LINK` |
| Fichiers de configuration | `GET/POST_GROUP_FILE`, `GET/POST_MOMENT_FILE`, `POST_MOMENT_ANTICIPATION_FILE`, `GET/POST_SCENARIO_FILE`, `GET/POST_SITE_FILE`, `GET_BIOCLIMATIC_FILE`, `GET/POST_TRIGGER_FILE`, `GET/POST_COLLECT_FILE`, `GET_COLLECT_CONFIG_FILE`, `GET_IS_COLLECT_ACTIVATED`, anciens fichiers (`GET_TYDOM_OLD_FILE`, `GET_CONFIG_OLD_FILE`, `GET_MOM_OLD_FILE`), migration (`POST_BDD_MIGRATE_FILE`, `GET/POST_INFO_MIGRATE_FILE`) |
| Actions | `PUT_SCENARIO`, `PUT_GROUP_DATA`, `PUT_TRIGGER`, `PUT_SUSPEND_MOMENT`, `GET_SUSPEND_MOMENT`, `PUT_ABSENCE`, `GET_ABSENCE`, `POST_EVENT_HOME_ABSENCE`, `PUT_HOME_HVAC`, `GET_HOME_HVAC`, `POST/PUT/DELETE_BIOCLIMATIC_AGENTS`, `PUT_BIOCLIMATIC_CONFIG`, `PUT_OUT_TEMPERATURE_SOURCE` |
| Passerelle | `GET_INFO`, `GET/PUT_GEOLOC`, `PUT_CLOCK`, `GET/PUT_PASSWORD`, `GET/PUT_TYDOM_LED`, `PUT_REBOOT`, `FACTORY_RESET`, `GET_API_MODE`, `GET_GATEWAY_CAPABILITIES`, `POST/DELETE_REFRESH_ALL`, mises à jour (`PUT_UPDATE`, `PUT_UPDATE_VERSION`, `PUT_UPDATE_SETUP`, `GET_UPDATE_STATUS`, `GET_DEVICES_UPDATE_STATUS`, `PUT_DEVICES_UPDATE`) |
| Réseau | `GET/PUT_NETWORK`, `GET_NETWORK_STATUS`, `GET_NETWORK_STATUS_V2`, `GET/PUT_NETWORK_CONFIG_V2`, `GET/PUT_WIFI_CONFIG`, `GET/PUT_WIFI_SCAN`, `GET/PUT_MODEM_CONFIG`, `GET_MODEM_STATUS`, `GET_AVAILABLE_NETS` |
| Protocoles radio | `GET_PROTOCOL`, `GET_PROTOCOL_INFO`, `GET_PROTOCOLS`, `POST_PROTOCOLS_INSTALL`, `POST_COLLECT_INSTALL`, `PUT_PROTOCOLS`, `DELETE_PROTOCOLS` |
| Comptes et partenaires | `GET/POST/DELETE_CLAIM`, `POST/DELETE_LINK`, `GET_PARTNERS`, `UPDATE_PARTNER`, `DELETE_PARTNER` |

Dans l'application, l'adresse de chaque requête est chiffrée (AES-CBC, clé reconstituée par partage de secret de Shamir à l'exécution). Les adresses ci-dessous viennent du décodeur de réponses de l'application et des lectures sur la passerelle.

## Adresses vérifiées (lecture)

| Adresse | Réponse (Tydom 1.0) |
|---|---|
| `GET /info` | versions (`mainVersionSW`, `keyVersionSW`, `keyVersionStack`, `bootVersion`), `productName`, `apiMode`, `clock`, `geoloc`, taille de chaque fichier de configuration, `updateAvailable` |
| `GET /ping` | 200 |
| `GET /devices/meta` | description de chaque point de donnée (voir plus bas) |
| `GET /devices/cmeta` | description de chaque commande complexe |
| `GET /devices/data` | valeurs actuelles |
| `GET /devices/access` | droits d'accès par point |
| `GET /areas/meta`, `/areas/cmeta`, `/areas/data`, `/areas/access` | pareil pour les pièces (vide s'il n'y en a pas) |
| `GET /configs/file` | noms, usages, pictos des points, groupes, scénarios, moments, pièces |
| `GET /groups/file` | membres de chaque groupe |
| `GET /scenarios/file` | scénarios (`scn`) |
| `GET /moments/file` | programmes horaires (voir plus bas) |
| `GET /moments/suspend` | `{"to": 0}` : programmes suspendus jusqu'à cette date |
| `GET /protocols` | protocoles : `X3D` (installé, actif), `ZIGBEE` (disponible), `X3DV`, `PltService`, `HTTP` |
| `GET /configs/gateway/capabilities` | limites (128 appareils, 16 pièces, 27 groupes, 16 scénarios, 16 déclencheurs, 24 rendez-vous par jour…) |
| `GET /configs/gateway/geoloc` | latitude, longitude (en millionièmes de degré), fuseau, heure d'été |
| `GET /configs/gateway/clock` | heure, source (`ntp`), jour, lever et coucher du soleil |
| `GET /configs/gateway/led` | couleurs (`OK`, `error`, `local`) et puissance de la LED |
| `GET /configs/gateway/api_mode` | `{"apiMode": "true"}` |
| `GET /configs/gateway/update`, `/update/status` | `{"firmwareDownloaded": "false"}` |
| `GET /configs/gateway/status` | sessions, mémoire (`heap`), contenu de la base (appareils, groupes, scénarios, prochain moment), dates du dernier arrêt et du démarrage |
| `GET /configs/gateway/network/status` | accès internet, état IP, puce Ethernet |
| `GET /configs/gateway/network/v2/status` | IP, masque, passerelle, DNS, DHCP |
| `GET /configs/gateway/maintenance` | identifiant de maintenance |
| `GET /configs/gateway/local_claim` | dernier accès local, `status` |
| `GET /home/hvac` | mode chauffage global de la maison |
| `GET /configs/gateway/80211/*`, `/modem/*` | 404 sur une Tydom 1.0 (pas de Wi-Fi ni de modem) |
| `GET /configs/gateway/password` | 403 |

Le décodeur de l'application connaît aussi : `/configs/gateway/{reboot, factory_reset, watchdog, passphrase, mapping/eeprom, mapping/extflash, maintenance/{id}}`, `/protocols/zigbee/{info, network}`, `/protocols/{p}/{info, mappings?type=&profile=}`. Le pont ne les appelle pas.

## Métadonnées : `meta` et `cmeta`

Chaque point de donnée est décrit ainsi :

```json
{"name": "position", "permission": "rw", "type": "numeric", "min": 0, "max": 100, "step": 1, "unit": "%", "validity": "DATA_POLLING"}
{"name": "positionCmd", "permission": "w", "type": "string", "enum_values": ["DOWN", "UP", "STOP", "FAVORIT1", "FAVORIT2", "UP_SLOW", "DOWN_SLOW"], "validity": "INFINITE"}
{"name": "upDefect", "permission": "r", "type": "boolean", "unit": "boolean", "validity": "STATUS_POLLING"}
```

et chaque commande complexe :

```json
{"name": "irvCmd", "permission": "w", "parameters": [{"name": "irvId", "type": "numeric", "min": 1, "max": 4}, {"name": "pwd", "type": "hexstring", "size": 6}]}
```

L'application construit ses écrans à partir de ces deux réponses. Le pont 3.0 aussi : voir [MQTT](MQTT.md#entités-tirées-des-métadonnées).

Attention : la passerelle déclare la même liste pour tous les moteurs d'un type. Des volets X3D déclarent `UP_SLOW` et `DOWN_SLOW`, acceptent l'ordre (200) et ne bougent pas.

## Volets X3D

Points : `position` (rw), `positionCmd` (w : `DOWN`, `UP`, `STOP`, `FAVORIT1`, `FAVORIT2`, `UP_SLOW`, `DOWN_SLOW`), `recFav` (w : mémorise la position actuelle comme favori 1 ou 2), `onFavPos` (r), `localisation` (w, `START` : le volet bouge un peu pour être repéré), `modeAsso` (w, `START` : mode association, jamais exposé), défauts `thermicDefect`, `upDefect`, `downDefect`, `obstacleDefect`, `battDefect`, `intrusion` (r).

Mesures : de 100 à 0 % en 24 s environ ; la position est poussée en cours de mouvement (par exemple 91, 11, 7, puis 0).

## Programmes (moments)

```json
{"apiVersion": 1,
 "mom": [{"id": M, "epAct": […], "grpAct": […], "scnAct": […], "areaAct": […]}],
 "rdv": [{"id": R, "momId": M, "astro": "pm", "shift": 116, "limit": "23:54"}],
 "prog": [{"id": 0, "mon": [{"rdvId": R}], "tue": […], …}],
 "event": [{"progId": 0, "rRule": []}]}
```

Un rendez-vous (`rdv`) est une heure fixe ou astronomique (`astro` `am` = lever, `pm` = coucher, décalé de `shift` minutes, borné par `limit`). Ses actions sont dans le moment (`epAct` pour un point, `grpAct` pour un groupe, `scnAct` pour un scénario). Un moment sans action ne fait rien.

## Usages connus de l'application

`shutter`, `awning`, `window`, `windowFrench`, `windowSliding`, `windowFPI`, `windowCPI`, `windowOthers`, `belmDoor`, `garage_door`, `gate`, `light`, `plug`, `hvac`, `boiler`, `electric`, `alarm`, `sensor_qai`, `weather`, `boxPartner`, `others`.

Énumérations utiles (classe `endpointmodel.models`) :

| Sujet | Valeurs |
|---|---|
| ordre de volet | `DOWN`, `UP`, `STOP`, `UP_SLOW`, `DOWN_SLOW`, `FAVORIT1`, `FAVORIT2`, `TOGGLE` |
| ordre de portail | `STOP`, `CLOSE`, `OPEN`, `OPEN_SLOW`, `CLOSE_SLOW`, `FAVORIT` |
| état d'ouvrant | `OPENED`, `CLOSED`, `FS_OPENED`, `PARTIAL`, `INTERMEDIATE`, `MOVING`, `MULTIPLE` |
| mode d'alarme | `OFF`, `ON`, `MAINTENANCE`, `ZONE`, `PART`, `TEST` |
| état d'alarme | `OFF`, `ON`, `DELAYED`, `QUIET` |
| ordre d'alarme | `OFF`, `ON`, `FORCED_ON`, `ACK`, `PANIC` |
| résultat de commande | `ACK`, `DENIED`, `DENIED_INSTALL_CODE`, `NO_ACK` |
| historique | `OPEN_ISSUES`, `AUTOPROTECTION`, `CURRENT_DEFECTS`, `INACTIVE_PRODUCTS`, `UNACKED_EVENTS`, `EVENTS`, `ON_OFF`, `ALL` |
| détecteur vidéo | `AVAILABLE`, `LOCKED`, `UNAVAILABLE` |
| niveau thermique | `STOP`, `ANTI_FROST`, `ECO`, `COMFORT`, `AUTO`, `MEDIO`, `MODERATO`, `ABSENCE`, `NO_REGUL`, `NOT_USED` |
| mode HVAC | `STOP`, `HEATING`, `COOLING`, `AUTO`, `DRYING`, `VENTILATING` |
| dérogation | `UNTIL_SCHED`, `ENDLESS` |
| qualité d'air | `HEALTHY`, `FINE`, `FAIR`, `POOR`, `UNHEALTHY` |
| météo | `DAY_*`, `NIGHT_*` (`CLEAR_SKY`, `FEW_CLOUDS`, `SCATTERED_CLOUDS`, `BROKEN_CLOUDS`, `SHOWER_RAIN`, `RAIN`, `THUNDERSTORM`, `SNOW`, `MIST`), `UNAVAILABLE` |

Points lus par les modèles de l'application, par famille :

- défauts (tous appareils) : `battDefect`, `battCriticLevel`, `battFlatLevel`, `batteryCmdDefect`, `cmdDefect`, `defectState`, `disconnected`, `inactiveProduct`, `loadDefect`, `maintenanceNeeded`, `networkDefect`, `obstacleDefect`, `obstacleSlopeDefect`, `openSlopeDefect`, `closeSlopeDefect`, `upDefect`, `downDefect`, `productionDefect`, `setpointLimitDefect`, `techSmokeDefect`, `techWaterDefect`, `tempIncrDefect`, `tempIncrStopDefect`, `tempSensorDefect`, `tempSensorOpenCirc`, `tempSensorShortCut`, `thermicDefect`, `thermicSlopeDefect`, `technicalDefect`, `calibrationStatusDefect`, `calibRequested`, `closeRequested`, `intrusion`, `openingDetected`, `antifrostOn`, `absence`, `scheduleOnEquipmt` ;
- ouvrants : `position`, `positionCmd`, `slope`, `slopeCmd`, `openState`, `openStateStr`, `openCmdStr`, `intrusionDetect`, `podPosition`, `setClosure` ;
- lumière : `level`, `levelCmd`, `colorXY`, `colorMode`, `miredTemperatureW` ;
- prise : `plugCmd`, `level` ;
- chauffage : `setpoint`, `localSetpoint`, `currentSetpoint`, `heatSetpoint`, `coolSetpoint`, `masterAbsSetpoint`, `overrideSetpoint`, `overrideThermicLevel`, `overrideRemainingTime`, `localSetpRemainingTime`, `thermicLevel`, `thermicCtrl`, `hvacMode`, `masterMode`, `localMode`, `comfortMode`, `useMode`, `boost`, `speed`, `authorization`, `jobs`, `ambientTemperature`, `temperature`, `hygroIn`, `outTemperature` ;
- énergie : `energyInstantTotElecP`, `energyIndexTi1`, `emicAsso`, `oms` ;
- capteurs : `airQuality`, `airQualitySensor`, `lightPower`, `connectivity`, `online`, `cumulativeRunningTime`, `softVersion`.

## Messages inconnus

Depuis la 3.0, le pont écrit en entier dans son journal, sur une ligne `UNKNOWN`, tout message de la passerelle qu'il ne sait pas lire : message illisible, push sans traitement, `cdata` sans code, événement d'alarme inconnu, point de donnée absent des métadonnées. Ces lignes servent à compléter cette page.
