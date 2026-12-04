# Alarme Tydom

## Détection automatique

L'alarme Tydom (TYXAL+) est détectée automatiquement dans la liste des appareils. Aucun identifiant à saisir manuellement.

## Modes HomeKit → Tydom

| Mode HomeKit | Action Tydom |
|-------------|--------------|
| Désarmé | Désarmement total |
| Domicile (Stay) | Armement partiel — zones configurées dans "Zones Domicile" |
| Nuit (Sleep) | Armement partiel — zones configurées dans "Zones Nuit" |
| Absence (Away) | Armement total — zones configurées dans "Zones Absence" |

Si les zones ne sont pas configurées (vide), **toutes les zones** sont armées.

## Mode Proxy (recommandé)

Le mode **Proxy** est la configuration standard :
- TydomBridge reçoit les commandes HomeKit
- Les traduit en commandes Tydom (armer zone 1, armer zone 2, etc.)
- Lit l'état en retour et met à jour HomeKit

Le mode **Passthrough** (lecture seule) n'envoie pas de commandes à Tydom. Utile pour monitoring uniquement.

## Forçage et acquittement

Le détail, mesuré sur une vraie centrale, est dans [Alarme-Protocole](Alarme-Protocole.md). En résumé :

- chaque commande reçoit une réponse `ACK` ou `DENIED` de la passerelle ; le pont l'attend avant la suite ;
- un armement refusé (produit en défaut, pile faible, ouverture restée ouverte) est forcé une fois avec `FORCED_ON` ; si c'est encore refusé, le pont acquitte les événements et force une dernière fois ;
- avec `alarm_force_arm_always`, l'armement part directement en `FORCED_ON` : plus de bip de refus ;
- si un `FORCED_ON` a servi alors qu'un défaut est présent, le capteur « Mode dégradé » s'allume et l'événement dit « L'alarme s'est armée en forcé », suivi de la cause ;
- après un déclenchement, ou s'il reste un événement non acquitté, le pont acquitte avant d'armer ;
- un ordre d'armement venu de HA arme la centrale ; seul `alarm_force_arm: false` permet de laisser un refus en l'état.

## Zones et passages entre modes

Chaque mode HA correspond à une liste de zones (`alarm_zones_home`, `alarm_zones_night`, `alarm_zones_away` ; vide = armement total). Pour passer d'un mode à l'autre, le pont ajoute les zones manquantes (`zoneCmd ON`) puis retire celles en trop (`zoneCmd OFF`), sans jamais tout désarmer :

| De → vers (jour = 1, nuit = 1,2, absent = tout) | Commandes |
|---|---|
| désarmé → jour / nuit | `zoneCmd ON [1]` / `[1, 2]` |
| jour → nuit | `zoneCmd ON [2]` |
| nuit → jour | `zoneCmd OFF [2]` |
| absent → jour / nuit | `zoneCmd OFF [2, 3]` / `[3]` |
| jour, nuit → absent | `alarmCmd ON` |
| tout → désarmé | `alarmCmd OFF` |

## Code PIN alarme

Le code PIN est le code numérique de l'alarme (4 à 6 chiffres selon le modèle). Ce n'est pas le PIN HomeKit (qui est le code de jumelage du bridge).

```
PIN alarme = code pour armer/désarmer via télécommande ou digicode
PIN HomeKit = code de jumelage affiché dans LuCI (~031-45-154)
```

## Dépannage alarme

**L'alarme n'apparaît pas dans HomeKit** :
- Vérifier que l'alarme est bien reconnue : onglet Statut → nombre d'appareils > 0
- Redémarrer le service après configuration

**L'armement échoue** :
- le journal du pont donne la réponse de la passerelle à chaque commande (`zoneCmd answered DENIED`, `authent=WRONG_PWD` pour un mauvais code) ;
- vérifier le code d'alarme ;
- l'événement `arm_failed` et le capteur de défaut disent la cause.

**État incorrect** :
- Les push Tydom (notifications en temps réel) sont supportés et prioritaires sur le polling
- Vérifier logs : `logread | grep -i "alarm\|tydom"` pour voir les events cdata reçus

## Référence technique : états Tydom → HA

### Mapping alarmMode / alarmState → HA alarm_control_panel

| Priorité | Condition | HA state |
|----------|-----------|----------|
| 1 | `alarmSOS = true` | `triggered` (override tout) |
| 2 | `alarmState ∈ {ON, QUIET, ALARM}` | `triggered` |
| 3 | `alarmState = DELAYED` | `pending` |
| 4 | `alarmMode ∈ {ON, VACATION, CUSTOM}` | `armed_away` |
| 5 | `alarmMode ∈ {ZONE, PART, HOME_ARM, NIGHT_ARM}` | `armed_home` |
| 6 | `alarmMode ∈ {OFF, MAINTENANCE}` | `disarmed` |

> **MAINTENANCE** : l'entité HA passe en `unavailable` (via `availability_topic` per-device). Un sensor `Tydom Mode` affiche la valeur brute envoyée par la box.

### Zone IDs dans les events cdata

Les events `marcheZone` envoient des IDs **0-basés** (`{"id": 0}` = zone 1). La config `ALARM_ZONES_HOME/NIGHT` utilise des IDs **1-basés**. Le bridge normalise automatiquement (+1 sur chaque ID d'event).

### Events cdata reçus de Tydom

| event.name | Effet |
|-----------|-------|
| `arret` | → disarmed + auto-ACK |
| `marcheTotale` | → armed_away |
| `marcheZone` | → armed_home ou armed_night selon zones |
| `preAlarm` | → pending (délai d'entrée) |
| `intrusion` | → triggered + watchdog déclenché |
