# Développement

## Architecture

```
src/
├── main.rs              # Point d'entrée tokio::main
├── bridge/
│   ├── mod.rs           # Bridge : DeviceStore partagé, compteurs atomiques
│   ├── config.rs        # Config : lecture env vars, validation, MqttConfig
│   └── ...              # Types d'appareils, conversion from_tydom()
├── tydom/
│   ├── client.rs        # TydomClient : WebSocket TLS + Digest Auth
│   └── mod.rs           # TydomPoller : polling 30s, mise à jour DeviceStore
├── alarm/
│   └── mod.rs           # AlarmWorkarounds : Proxy/Passthrough, auto-ACK
├── homekit/
│   ├── mod.rs           # HomeKitMultiBridge, persistance /etc/tydombridge/
│   ├── server.rs        # HapServer + HapConn (TCP brut, chiffrement HAP)
│   ├── crypto.rs        # SRP-6a, X25519, Ed25519, ChaCha20-Poly1305
│   ├── tlv.rs           # TLV8 : [tag:u8][len:u8][value]
│   ├── mdns.rs          # mDNS advertising _hap._tcp.local.
│   └── accessory.rs     # HapAccessory, bridge_device_to_hap
└── http_server.rs       # Axum : panneau admin + API /api/*
```

## Build

### Dépendances

- Rust stable (1.70+)
- `cross` : cross-compilation via Docker/Podman
- Podman ou Docker

### Build local (dev, x86_64)

```bash
cargo check          # Vérification rapide (toujours 0 warnings)
cargo build          # Debug
cargo build --release
cargo test           # ~41 tests
```

### Build IPK pour OpenWrt (aarch64)

```bash
bash buildipk.sh
# → releases/tydombridge_X.Y.Z_aarch64_cortex-a53.ipk
```

**⚠ Cible obligatoire** : `aarch64-unknown-linux-musl` (musl statique)

**Ne jamais utiliser** `aarch64-unknown-linux-gnu` (glibc) → le binary produira un message "not found" sur OpenWrt même si le fichier existe, car le dynamic linker `/lib/ld-linux-aarch64.so.1` n'existe pas (OpenWrt utilise `/lib/ld-musl-aarch64.so.1`).

La compilation avec musl produit un binary **entièrement statique** (~7 MB) qui ne dépend d'aucune bibliothèque partagée sauf `ca-bundle` pour la vérification des certificats TLS.

### Variables de version

Synchroniser à chaque release :
- `Cargo.toml` → `version = "X.Y.Z"`
- `buildipk.sh` → `IPK_VERSION="X.Y.Z"`

Convention : incrémenter le patch (Z) à chaque session de modifications.

## LuCI — architecture moderne (OpenWrt 23+/24)

L'interface LuCI utilise l'architecture JS moderne, comme `luci-app-mosquitto` :

| Fichier | Rôle |
|---------|------|
| `usr/share/luci/menu.d/luci-app-tydombridge.json` | Entrée de menu |
| `usr/share/rpcd/acl.d/luci-app-tydombridge.json` | Droits UCI (read/write tydombridge) |
| `www/luci-static/resources/view/tydombridge/tydombridge.js` | Vue complète |

**Ne pas utiliser** l'ancienne architecture CBI (controller.lua + model/cbi/) — incompatible avec OpenWrt 24.

### Structure du JS

```javascript
return view.extend({
    load()          // Charge UCI + crée section 'config' si absente
    render()        // form.Map → NamedSection('config') avec 5 onglets
    renderBridges() // Widget custom pour les sections homekit_bridge
    fetchStatus()   // XHR vers /api/status et /api/connections
    updateStatus()  // Met à jour le DOM du statut
})
```

## HAP (HomeKit Accessory Protocol)

Implémentation custom en Rust (sans bibliothèque externe HAP).

### Flux de jumelage (Pair-Setup)

```
Client                    TydomBridge
  │─── POST /pair-setup M1 ───►│  TLV8: state=1, method=0
  │◄─── M2 (salt, B) ──────────│  SRP-6a : génère sel + ephemeral public B
  │─── M3 (A, M1_proof) ──────►│  SRP-6a : vérifie M1, calcule M2
  │◄─── M4 (M2_proof) ─────────│
  │─── M5 (encrypted LTPK) ───►│  X25519 session key, Ed25519 LTPK client
  │◄─── M6 (encrypted LTPK) ───│  Ed25519 LTPK serveur
```

### Chiffrement de session (Pair-Verify + données)

- **X25519** : échange de clé Diffie-Hellman (`x25519-dalek` avec `static_secrets`)
- **HKDF-SHA512** : dérivation des clés de session
- **ChaCha20-Poly1305** : chiffrement de chaque frame HAP
- Frame format : `[LE u16 longueur][ChaCha20-Poly1305(plaintext)] + 16 bytes tag AAD`

### SRP-6a (Pair-Setup)

Le crate `srp` gère les calculs de groupe (G_3072). M1 et M2 sont calculés manuellement selon la spec HAP :
```
K  = SHA512(premaster_secret)
M1 = SHA512(H(N)⊕H(g) | H(username) | salt | A | B | K)
M2 = SHA512(A | M1 | K)
```

## Particularités OpenWrt

### musl vs glibc

OpenWrt utilise **musl libc** (pas glibc). Les binaries compilés avec `aarch64-unknown-linux-gnu` échouent silencieusement (le fichier existe, `ls` le montre, mais l'exécution retourne "not found" car le dynamic linker glibc est absent).

Solution : toujours compiler avec `aarch64-unknown-linux-musl`.

### /var est tmpfs

Sur OpenWrt, `/var` est un lien symbolique vers `/tmp` (tmpfs). Ne pas stocker de données persistantes dans `/var/lib/`. TydomBridge utilise `/etc/tydombridge/` pour la persistance du jumelage.

### procd — service manager

```sh
# Comportement watchdog configuré dans l'init.d :
procd_set_param respawn 3600 5 0
# threshold=3600s, timeout=5s, retry=0 (infini)
```

Si `retry` est 0, procd redémarre le service indéfiniment. Le service ne doit jamais `exit()` sur une erreur de configuration — seulement logger un warning.

### UCI — configuration

```
/etc/config/tydombridge     # Configuré dans conffiles → jamais écrasé par opkg upgrade
/etc/sysupgrade.conf.d/     # Sauvegardé lors d'un sysupgrade OpenWrt
```

### Cache LuCI

Après une mise à jour des fichiers LuCI, invalider le cache :
```bash
rm -f /tmp/luci-indexcache* /tmp/luci-modulecache*
```

## Contribuer

1. Cloner le repo
2. Créer une branche : `git checkout -b feature/ma-feature`
3. Toujours vérifier : `cargo check && cargo test`
4. Incrémenter la version dans `Cargo.toml` et `buildipk.sh`
5. Tester avec `bash buildipk.sh` avant de soumettre une PR
