# Alarme Tyxal+ — protocole lu et vérifié

Cette page décrit ce que fait réellement la centrale, à partir de deux sources :

- le code de l'application Tydom Android 4.20 (décompilée) ;
- des essais sur une vraie centrale Tyxal+ derrière une Tydom 1.0 (firmware 03.15.31, module radio 01.04.33 / pile 04.00.50), le 9 novembre 2026.

Ce qui suit remplace les déductions antérieures quand elles se contredisent (voir « Corrections » en bas).

## Commandes (`cdata`)

Toutes passent par `PUT /devices/{device}/endpoints/{endpoint}/cdata?name={commande}`, avec le code d'alarme en `pwd` (hexstring de 6).

| Commande | Corps | Rôle |
|---|---|---|
| `alarmCmd` | `{"value": V, "pwd": …}` | armement total ou désarmement |
| `zoneCmd` | `{"value": V, "pwd": …, "zones": [1, 2]}` | ajoute (`ON`, `FORCED_ON`) ou retire (`OFF`) des zones, numérotées à partir de 1 |
| `ackEventCmd` | `{"pwd": …}` | acquitte les événements de la centrale |
| `authentCmd` | `{"pwd": …}` | vérifie un code, sans rien changer |
| `irvCmd` | `{"irvId": 1..4, "pwd": …}` | commande un détecteur vidéo (non essayé : aucun installé) |
| `kernelDownloadForced` | `{"pwd": …}` | force le téléchargement du firmware (jamais exposé par le pont) |
| `histo` (lecture) | `GET …cdata?name=histo&type=T&indexStart=0&nbElem=N` | historique, voir plus bas |
| `label` (lecture) | `GET …cdata?name=label` | noms des zones, des codes, des produits |

Valeurs de `value` déclarées : `ON`, `OFF`, `FORCED_ON`, `MAINTENANCE`, `PANIC`. Le pont n'envoie jamais `MAINTENANCE` ; `PANIC` n'existe que derrière le bouton panique.

## La réponse de la passerelle

Chaque commande reçoit une réponse, environ 0,6 s après, sur `PUT /devices/cdata`. Les identifiants sont dans le corps, pas dans l'adresse :

```json
[{"id": D, "endpoints": [{"id": E, "error": 0,
  "cdata": [{"name": "zoneCmd", "values": {"result": "DENIED", "authent": "USER"}}]}]}]
```

| `result` | Sens |
|---|---|
| `ACK` | accepté |
| `DENIED` | refusé (défaut sur un produit de la zone, mauvais code…) |
| `DENIED_INSTALL_CODE` | exige le code installateur |
| `NO_ACK` | pas de réponse de la centrale radio |

`authent` vaut `USER` pour un bon code, `WRONG_PWD` pour un mauvais. L'application officielle attend cette réponse avant toute suite : sur `DENIED`, elle propose « Mise en marche refusée. Voulez-vous forcer la mise en marche ? » et n'envoie qu'un `FORCED_ON`. Elle ne répète jamais un ordre.

Jusqu'à la version 2.3.14, le pont ne lisait pas cette réponse : il n'acceptait que les adresses `/devices/{d}/endpoints/{e}/cdata` et jetait celle-ci. Il croyait la centrale muette et répétait ses ordres ; chaque répétition fait biper la centrale.

## L'événement qui suit

Environ 1 s après la réponse arrive un `cdata:eventAlarm` :

| Événement | Quand |
|---|---|
| `arret` | désarmement |
| `marcheTotale` | armement total (souvent envoyé deux fois) |
| `marcheZone` | zones ajoutées (`zones` = celles ajoutées, numérotées à partir de 0) |
| `arretZone` | zones retirées |
| `refusMiseEnMarche` | armement refusé, avec les zones refusées |
| `demarrage` | redémarrage de la passerelle |
| `preAlarm`, `intrusion` | déclenchement |

L'événement porte l'auteur (`accessCode.id` et `role`, ou le produit : télécommande, badge) et la date selon l'horloge de la centrale, qui peut avancer de plusieurs minutes.

## Séquences mesurées

| Ordre | Réponse | Événement | État poussé |
|---|---|---|---|
| `alarmCmd OFF` | `ACK` | `arret` | `alarmMode=OFF`, zones OFF |
| `zoneCmd ON [1]`, produit à pile faible dans la zone 1 | `DENIED` | `refusMiseEnMarche` zone 1 | aucun |
| `zoneCmd FORCED_ON [1]` | `ACK` | `marcheZone` zone 1 | `alarmMode=ZONE`, `zone1State=ON` |
| `zoneCmd ON [2]`, alarme déjà en zone 1, zone 2 sans défaut | `ACK` | `marcheZone` zone 2 | `zone2State=ON` |
| `zoneCmd OFF [2]` depuis zones 1 + 2 | `ACK` | `arretZone` zone 2 | `zone2State=OFF` |
| `zoneCmd OFF [2, 3]` depuis l'armement total | `ACK` | `arretZone` zones 2 et 3 | `alarmMode=ZONE`, zone 1 seule |
| `zoneCmd ON [1]`, zone 1 déjà armée | `ACK` | `marcheZone` | rien ne change |
| `alarmCmd ON`, produit à pile faible | `DENIED` | `refusMiseEnMarche` toutes zones | aucun |
| `alarmCmd FORCED_ON` | `ACK` | `marcheTotale` | `alarmMode=ON`, toutes zones ON |
| `authentCmd` bon code | `ACK`, `USER` | aucun | aucun |
| `authentCmd` mauvais code | `DENIED`, `WRONG_PWD` | aucun | aucun |
| `ackEventCmd` | `ACK` | aucun | aucun |
| `alarmCmd MAINTENANCE`, désarmée, code utilisateur | `DENIED`, `USER` | aucun | aucun |
| `alarmCmd MAINTENANCE`, désarmée, code installateur | `ACK`, `INSTALLER` | aucun | `alarmMode=MAINTENANCE` |
| `alarmCmd OFF` depuis la maintenance, code utilisateur | `ACK`, `USER` | aucun | `alarmMode=OFF` |

Particularités observées :

- le refus ne concerne que les zones qui contiennent le produit en défaut ; une autre zone s'arme sans forcer ;
- après un armement forcé, la centrale peut encore émettre un `refusMiseEnMarche` pour signaler le défaut, et l'état passe une seconde par « désarmé » avant de revenir à « armé » ;
- un ordre répété ne fait que biper ;
- `systBatteryDefect` reste vrai tant que la pile n'est pas changée ; l'acquittement ne l'efface pas.

## Passer d'un mode à l'autre

`zoneCmd` ajoute avec `ON` et retire avec `OFF`, depuis un armement partiel comme depuis l'armement total. Aucun passage n'a besoin d'un désarmement complet.

Avec la configuration jour = zone 1, nuit = zones 1 et 2, absence = tout :

| De → vers | Commandes envoyées par le pont |
|---|---|
| désarmé → jour | `zoneCmd ON [1]` |
| désarmé → nuit | `zoneCmd ON [1, 2]` |
| désarmé → absent | `alarmCmd ON` |
| jour → nuit | `zoneCmd ON [2]` |
| nuit → jour | `zoneCmd OFF [2]` |
| absent → jour | `zoneCmd OFF [2, 3]` |
| absent → nuit | `zoneCmd OFF [3]` |
| jour ou nuit → absent | `alarmCmd ON` |
| tout → désarmé | `alarmCmd OFF` |

Le pont ajoute d'abord les zones manquantes, puis retire celles en trop : la maison n'est jamais moins protégée entre les deux. Le calcul est dans `src/alarm/transition.rs` (`plan`).

## La radio après un ordre d'alarme

Un ordre d'alarme occupe la radio X3D. Le 9 novembre 2026, au désarmement, le pont a enchaîné l'ordre, un acquittement et deux `refresh/all` (qui interrogent chaque produit par radio) ; 5 s plus tard, cinq ordres de volets ont été acceptés par la passerelle (200) et jamais exécutés, et l'acquittement a reçu `NO_ACK` au bout de 10 s. Depuis la 3.2.1 : plus d'acquittement au désarmement (sauf après un déclenchement), plus de `refresh/all` pour attendre l'état (les messages de la centrale suffisent ; un seul s'il manque au bout de 6 s), et un ordre de volet attend 3 s après le dernier échange avec l'alarme.

## Forçage et acquittement, dans le pont

Pour chaque commande qui arme :

1. si la centrale garde un événement non acquitté (`unackedEvent`, ou après un déclenchement), `ackEventCmd` d'abord ;
2. l'ordre part en `ON`, ou directement en `FORCED_ON` si `alarm_force_arm_always` est actif ;
3. sur `DENIED` (ou sans réponse, si la centrale n'a pas bougé), un seul `FORCED_ON` ;
4. si `FORCED_ON` est encore refusé, `ackEventCmd` puis un dernier `FORCED_ON`.

Par défaut, un ordre d'armement venu de HA arme donc la centrale. Si un `FORCED_ON` a servi et qu'un défaut est présent, le capteur « Mode dégradé » s'allume et l'événement dit « L'alarme s'est armée en forcé », avec la cause : produit, défaut et zone, tirés de l'historique `OPEN_ISSUES` ou `CURRENT_DEFECTS`.

Chaque commande attend sa réponse (10 s au plus) avant la suivante. Un nouvel ordre, un désarmement surtout, arrête la séquence en cours. Au bout de la séquence, le pont relit l'état ; s'il n'est pas atteint, il le dit (`arm_failed`).

Le forçage arme par-dessus une ouverture restée ouverte. C'est voulu : un ordre de HA doit être obéi, et le défaut est annoncé.

## Mode maintenance

L'application envoie `alarmCmd` avec `{"pwd": code, "value": "MAINTENANCE"}`, depuis les réglages de l'alarme, derrière un écran qui distingue les rôles `USER`, `SIMPLE_USER`, `ADVANCED_USER` et `INSTALLER`. Avec un code de rôle `USER`, la centrale répond `DENIED` ; avec le code installateur, `ACK` (`authent: INSTALLER`). On en sort avec `alarmCmd OFF`, le code utilisateur suffit.

Dans le pont : bouton « Maintenance » (refusé si l'alarme est armée, grisé pendant la maintenance) et bouton « Fin de maintenance » (toujours disponible). Le code utilisé est `alarm_maintenance_code`, ou à défaut `alarm_pin`. Pendant la maintenance (`alarmMode=MAINTENANCE`), le panneau d'alarme est publié indisponible dans HA. Pour réarmer depuis la maintenance, le pont désarme d'abord.

Ne pas essayer de codes au hasard : la centrale peut se verrouiller (`authent: LOCKED`).

## Historique (`histo`)

Types : `OPEN_ISSUES`, `AUTOPROTECTION`, `CURRENT_DEFECTS`, `INACTIVE_PRODUCTS`, `UNACKED_EVENTS`, `EVENTS`, `ON_OFF`, `ALL`. La réponse arrive en `cdata:histo`, un message par entrée.

- liste vide : `{"index": …, "nbElemTot": 0, "step": 0}` ;
- défaut en cours : `{"defects": ["pile"], "product": {"nameCustom": …, "typeLong": "DMB", "typeShort": "DMB"}, "nbElemTot": 1, …}` ;
- événement : `{"event": {"name": "refusMiseEnMarche", "date": …, "accessCode": {"id": 1, "role": "USER"}, "zones": [{"id": 0, "nameCustom": …}]}, "index": n, "step": n}`.

`ALL` mélange les refus, les démarrages de la passerelle et les autres événements ; `ON_OFF` peut être vide.

Le pont lit `ALL` (30 entrées) au démarrage, 20 s après chaque événement de la centrale ou réponse autre que `ACK`, et depuis le bouton « Lire l'historique de la centrale ». Chaque entrée encore jamais vue est écrite dans `alarm_history.log` (dossier de données), une ligne JSON par entrée, la plus ancienne d'abord : `read_ts` (heure de lecture), `why`, `panel_date` (date de la centrale), `name`, `entry`. Une entrée s'identifie sans `index`, `step` ni `nbElemTot`, qui bougent à chaque nouvel événement. Jamais pendant un ordre d'alarme, ni tant que la radio est occupée.

## `label`

```json
{"accessCodes": [{"id": 0, "role": "INSTALLER"}, {"id": 1, "role": "USER"}, …],
 "irVideo": [], "products": [], "system": {"nameCustom": …},
 "zones": [{"id": 0, "nameCustom": …}, {"id": 1, "nameCustom": …}, {"id": 3}, …]}
```

Les zones sont numérotées à partir de 0 ici et dans les événements, à partir de 1 dans `zoneCmd` et `zoneNState`.

## Corrections

- « `zoneCmd` ne fait qu'ajouter des zones » (captures du 26/06/2026) : faux, `zoneCmd OFF` retire des zones.
- « Depuis l'armement total, `zoneCmd` est ignoré » : faux sur ce firmware, `zoneCmd OFF` fonctionne depuis `alarmMode=ON`.
- « Un ordre seul est refusé sans bruit » (04 et 06/11/2026) : la centrale répondait `DENIED`, mais le pont ne lisait pas la réponse.
- « Deux ordres à 50 ms arment malgré le défaut » : non reproduit ; c'est `FORCED_ON` qui arme.
