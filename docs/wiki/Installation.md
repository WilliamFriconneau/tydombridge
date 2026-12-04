# Installation

## Prérequis

| Élément | Requis |
|---------|--------|
| Router | Architecture **aarch64_cortex-a53** (routeur OpenWrt compatible) |
| OpenWrt | **23.05+** ou **24.10+** (LuCI JS moderne) |
| RAM | ≥ 256 MB recommandé |
| Flash | ~8 MB libres pour le binary |
| Box Tydom | Delta Dore Tydom 1.0 ou 2.0 (connexion locale ou cloud) |

> **Note architecture** : le binary est compilé pour musl libc (statique). Il ne fonctionnera pas sur d'autres architectures sans recompilation.

## Télécharger l'IPK

Depuis les [Releases GitHub](../../releases/) ou en compilant depuis les sources (voir [Développement](Developpement.md)).

Le fichier s'appelle : `tydombridge_X.Y.Z_aarch64_cortex-a53.ipk`

## Installer via LuCI

1. **System → Software → Upload Package**
2. Sélectionner le fichier `.ipk`
3. Cliquer sur **Upload & Install**

L'interface LuCI apparaît automatiquement dans **Services → TydomBridge** après installation.

## Installer en ligne de commande

```bash
# Depuis ton PC (adapter l'IP du routeur)
scp tydombridge_1.0.7_aarch64_cortex-a53.ipk root@<adresse-du-routeur>:/tmp/

# Sur le routeur
opkg install /tmp/tydombridge_1.0.7_aarch64_cortex-a53.ipk
```

Si une ancienne version est déjà installée :
```bash
opkg remove tydombridge
opkg install /tmp/tydombridge_1.0.7_aarch64_cortex-a53.ipk
```

## Ce que l'IPK installe

| Chemin | Description |
|--------|-------------|
| `/opt/bin/tydombridge` | Binary principal (statique musl, ~7 MB) |
| `/etc/init.d/tydombridge` | Script procd (démarrage automatique) |
| `/etc/config/tydombridge` | Configuration UCI (ne sera jamais écrasée par une mise à jour) |
| `/usr/share/luci/menu.d/luci-app-tydombridge.json` | Menu LuCI |
| `/usr/share/rpcd/acl.d/luci-app-tydombridge.json` | Droits LuCI (UCI read/write) |
| `/www/luci-static/resources/view/tydombridge/tydombridge.js` | Interface LuCI |
| `/etc/sysupgrade.conf.d/tydombridge` | Sauvegarde automatique lors des mises à jour firmware |

## Premier démarrage

Après installation, le service démarre automatiquement. Aller dans **Services → TydomBridge** dans LuCI, puis :

1. Onglet **Tydom** : saisir la MAC et le mot de passe
2. Onglet **HomeKit** : vérifier les bridges (2 par défaut)
3. Cliquer **Save & Apply**
4. Onglet **Statut** : vérifier que la connexion Tydom s'établit

## Ouvrir le port firewall (panneau admin)

Le panneau d'administration sur le port 8080 est bloqué par défaut par le firewall OpenWrt. Pour y accéder depuis le LAN :

```bash
uci add firewall rule
uci set firewall.@rule[-1].name='Allow-TydomBridge-Admin'
uci set firewall.@rule[-1].target='ACCEPT'
uci set firewall.@rule[-1].src='lan'
uci set firewall.@rule[-1].dest_port='8080'
uci set firewall.@rule[-1].proto='tcp'
uci commit firewall && service firewall restart
```

Ou via **Network → Firewall → Traffic Rules** dans LuCI.

## Persistance lors des mises à jour firmware (sysupgrade)

Les données suivantes sont automatiquement sauvegardées lors d'un sysupgrade OpenWrt :
- `/etc/config/tydombridge` — configuration UCI (identifiants Tydom, bridges, alarme, MQTT)
- `/etc/tydombridge/` — données de jumelage HomeKit (ne pas supprimer, sinon re-jumelage requis)

## Désinstaller

```bash
opkg remove tydombridge
# Supprimer la config si désiré (attention : perd le jumelage HomeKit)
rm -rf /etc/tydombridge /etc/config/tydombridge
```
