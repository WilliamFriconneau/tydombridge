# Dépannage

## Le service ne démarre pas

### Diagnostic rapide

```bash
# 1. Vérifier que le binary existe
ls -la /opt/bin/tydombridge

# 2. Tester en direct (affiche les logs dans le terminal)
/opt/bin/tydombridge

# 3. Vérifier l'état via procd
/etc/init.d/tydombridge status

# 4. Voir les logs système
logread | grep tydom | tail -30
```

### "not found" alors que le fichier existe

**Cause** : binary compilé pour glibc (`ld-linux-aarch64.so.1`) alors qu'OpenWrt utilise musl (`ld-musl-aarch64.so.1`).

**Solution** : installer la version `aarch64-unknown-linux-musl` (v1.0.7+). Le binary statique musl fonctionne sur toute version d'OpenWrt.

```bash
# Vérifier le type de binary
file /opt/bin/tydombridge
# → ELF ... statically linked  ← correct (musl statique)
# → ELF ... interpreter /lib/ld-linux-aarch64.so.1  ← mauvais (glibc)
```

### Crash loop (redémarrage en boucle)

```bash
logread | grep -i procd | grep tydom
# → "crash loop N crashes" → le binary plante au démarrage
```

**Causes possibles** :
1. Configuration absente ou invalide (MAC Tydom vide) → vérifier onglet Tydom dans LuCI
2. Port déjà utilisé → `netstat -tlnp | grep 370`
3. Binary glibc sur musl → voir section ci-dessus

Avec v1.0.7, le service démarre même sans configuration (il logge un warning et attend).

---

## HomeKit — aucun appareil détecté

### Vérifier que le bridge est annoncé via mDNS

```bash
# Sur un Mac/Linux du même réseau
dns-sd -B _hap._tcp local
# ou
avahi-browse -t _hap._tcp
```

Si le bridge n'apparaît pas :
1. Vérifier que le service tourne : `logread | grep mDNS`
2. Vérifier le firewall OpenWrt (voir ci-dessous)
3. Vérifier que le routeur ne bloque pas le multicast mDNS (port 5353 UDP)

### Firewall OpenWrt — QR code ne fonctionne pas / bridge non découvert

Par défaut sur OpenWrt 24, les ports HAP (3702, 3703...) peuvent être bloqués pour les connexions entrantes depuis le LAN vers l'INPUT du routeur.

**Solution — ouvrir les ports HAP dans le firewall** :

```bash
# Méthode 1 : accepter toutes les connexions depuis le LAN vers le routeur (INPUT)
# (déjà fait par défaut sur OpenWrt si la zone lan a target ACCEPT)

# Méthode 2 : règle spécifique si nécessaire
uci add firewall rule
uci set firewall.@rule[-1].name='Allow-HomeKit-HAP'
uci set firewall.@rule[-1].target='ACCEPT'
uci set firewall.@rule[-1].src='lan'
uci set firewall.@rule[-1].dest_port='3702 3703 3704 3705'
uci set firewall.@rule[-1].proto='tcp'
uci commit firewall && service firewall restart
```

**Vérifier les règles iptables actives** :
```bash
iptables -L INPUT -n -v | grep -E "3702|3703|ACCEPT"
```

**Vérifier que mDNS multicast passe** :
```bash
# Le trafic mDNS utilise 224.0.0.251:5353 UDP
tcpdump -i br-lan host 224.0.0.251 and port 5353
# → Doit montrer des paquets quand on lance une découverte HomeKit
```

### QR code scanné mais "accessoire non trouvé"

1. Le service est-il démarré ? `logread | grep "HAP server listening"`
2. Le port est-il accessible ? `telnet 192.168.1.X 3702` (doit se connecter)
3. Le bridge est-il déjà jumelé ? → supprimer `/etc/tydombridge/bridge_0.json` et redémarrer

---

## Panneau admin inaccessible (port 8080)

Le firewall OpenWrt bloque par défaut les accès depuis le LAN vers le port 8080 du routeur.

```bash
uci add firewall rule
uci set firewall.@rule[-1].name='Allow-TydomBridge-Admin'
uci set firewall.@rule[-1].target='ACCEPT'
uci set firewall.@rule[-1].src='lan'
uci set firewall.@rule[-1].dest_port='8080'
uci set firewall.@rule[-1].proto='tcp'
uci commit firewall && service firewall restart
```

---

## LuCI — page TydomBridge vide ou absente

```bash
# Invalider le cache LuCI
rm -f /tmp/luci-indexcache* /tmp/luci-modulecache*

# Vérifier que les fichiers sont en place
ls /usr/share/luci/menu.d/luci-app-tydombridge.json
ls /www/luci-static/resources/view/tydombridge/tydombridge.js
```

Si les fichiers manquent, réinstaller l'IPK.

---

## Connexion Tydom échoue

```bash
logread | grep tydom | grep -i "connect\|error\|fail" | tail -20
```

**Causes fréquentes** :

| Symptôme | Cause | Solution |
|----------|-------|---------|
| `TCP connect refused` | IP locale incorrecte ou box éteinte | Vérifier l'IP dans LuCI → Tydom |
| `TLS handshake failed` | Certificat expiré ou box trop ancienne | Passer en mode Cloud |
| `401 Unauthorized` | Mauvais mot de passe | Vérifier le mot de passe Tydom |
| `MAC must be 12 characters` | MAC incorrecte | Vérifier (12 chars, sans séparateurs) |

---

## Commandes utiles

```bash
# Logs en temps réel
logread -f | grep -i tydom

# Redémarrer le service
/etc/init.d/tydombridge restart

# Voir la configuration UCI complète
uci show tydombridge

# Vérifier les ports en écoute
netstat -tlnp | grep -E "3702|3703|8080"

# Vérifier le binaire
file /opt/bin/tydombridge
/opt/bin/tydombridge --version 2>/dev/null || echo "pas d'option --version"
```
