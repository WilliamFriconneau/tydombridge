# Development

## Architecture

```
src/
├── main.rs              # tokio::main entry point
├── bridge/
│   ├── mod.rs           # Bridge: shared DeviceStore, atomic counters
│   ├── config.rs        # Config: env var reading, validation, MqttConfig
│   └── ...              # Device types, from_tydom() conversion
├── tydom/
│   ├── client.rs        # TydomClient: TLS WebSocket + Digest Auth
│   └── mod.rs           # TydomPoller: 30s polling, DeviceStore update
├── alarm/
│   └── mod.rs           # AlarmWorkarounds: Proxy/Passthrough, auto-ACK
├── homekit/
│   ├── mod.rs           # HomeKitMultiBridge, persistence /etc/tydombridge/
│   ├── server.rs        # HapServer + HapConn (raw TCP, HAP encryption)
│   ├── crypto.rs        # SRP-6a, X25519, Ed25519, ChaCha20-Poly1305
│   ├── tlv.rs           # TLV8: [tag:u8][len:u8][value]
│   ├── mdns.rs          # mDNS advertising _hap._tcp.local.
│   └── accessory.rs     # HapAccessory, bridge_device_to_hap
└── http_server.rs       # Axum: admin panel + /api/* API
```

## Build

### Dependencies

- Rust stable (1.70+)
- `cross`: cross-compilation via Docker/Podman
- Podman or Docker

### Local build (dev, x86_64)

```bash
cargo check          # Quick check (always 0 warnings)
cargo build          # Debug
cargo build --release
cargo test           # ~41 tests
```

### IPK build for OpenWrt (aarch64)

```bash
bash buildipk.sh
# → releases/tydombridge_X.Y.Z_aarch64_cortex-a53.ipk
```

**⚠ Mandatory target**: `aarch64-unknown-linux-musl` (static musl)

**Never use** `aarch64-unknown-linux-gnu` (glibc) → the binary prints "not found" on OpenWrt even when the file exists, because the dynamic linker `/lib/ld-linux-aarch64.so.1` does not exist (OpenWrt uses `/lib/ld-musl-aarch64.so.1`).

Building with musl produces a **fully static** binary (~7 MB) that depends on no shared library except `ca-bundle` for TLS certificate verification.

### Version variables

Keep in sync on every release:
- `Cargo.toml` → `version = "X.Y.Z"`
- `buildipk.sh` → `IPK_VERSION="X.Y.Z"`

Convention: increment the patch (Z) on every work session.

## LuCI — modern architecture (OpenWrt 23+/24)

The LuCI interface uses the modern JS architecture, like `luci-app-mosquitto`:

| File | Role |
|---------|------|
| `usr/share/luci/menu.d/luci-app-tydombridge.json` | Menu entry |
| `usr/share/rpcd/acl.d/luci-app-tydombridge.json` | UCI rights (read/write tydombridge) |
| `www/luci-static/resources/view/tydombridge/tydombridge.js` | Complete view |

**Do not use** the old CBI architecture (controller.lua + model/cbi/) — incompatible with OpenWrt 24.

### JS structure

```javascript
return view.extend({
    load()          // Loads UCI + creates 'config' section if missing
    render()        // form.Map → NamedSection('config') with 5 tabs
    renderBridges() // Custom widget for homekit_bridge sections
    fetchStatus()   // XHR to /api/status and /api/connections
    updateStatus()  // Updates the status DOM
})
```

## HAP (HomeKit Accessory Protocol)

Custom implementation in Rust (no external HAP library).

### Pairing flow (Pair-Setup)

```
Client                    TydomBridge
  │─── POST /pair-setup M1 ───►│  TLV8: state=1, method=0
  │◄─── M2 (salt, B) ──────────│  SRP-6a: generates salt + ephemeral public B
  │─── M3 (A, M1_proof) ──────►│  SRP-6a: verifies M1, computes M2
  │◄─── M4 (M2_proof) ─────────│
  │─── M5 (encrypted LTPK) ───►│  X25519 session key, Ed25519 client LTPK
  │◄─── M6 (encrypted LTPK) ───│  Ed25519 server LTPK
```

### Session encryption (Pair-Verify + data)

- **X25519**: Diffie-Hellman key exchange (`x25519-dalek` with `static_secrets`)
- **HKDF-SHA512**: session key derivation
- **ChaCha20-Poly1305**: encryption of each HAP frame
- Frame format: `[LE u16 length][ChaCha20-Poly1305(plaintext)] + 16 bytes AAD tag`

### SRP-6a (Pair-Setup)

The `srp` crate handles group calculations (G_3072). M1 and M2 are computed manually according to the HAP spec:
```
K  = SHA512(premaster_secret)
M1 = SHA512(H(N)⊕H(g) | H(username) | salt | A | B | K)
M2 = SHA512(A | M1 | K)
```

## OpenWrt specifics

### musl vs glibc

OpenWrt uses **musl libc** (not glibc). Binaries compiled with `aarch64-unknown-linux-gnu` fail silently (the file exists, `ls` shows it, but execution returns "not found" because the glibc dynamic linker is absent).

Solution: always build with `aarch64-unknown-linux-musl`.

### /var is tmpfs

On OpenWrt, `/var` is a symlink to `/tmp` (tmpfs). Do not store persistent data in `/var/lib/`. TydomBridge uses `/etc/tydombridge/` for pairing persistence.

### procd — service manager

```sh
# Watchdog behavior configured in init.d:
procd_set_param respawn 3600 5 0
# threshold=3600s, timeout=5s, retry=0 (infinite)
```

If `retry` is 0, procd restarts the service indefinitely. The service must never `exit()` on a configuration error — only log a warning.

### UCI — configuration

```
/etc/config/tydombridge     # Configured in conffiles → never overwritten by opkg upgrade
/etc/sysupgrade.conf.d/     # Backed up during an OpenWrt sysupgrade
```

### LuCI cache

After updating LuCI files, invalidate the cache:
```bash
rm -f /tmp/luci-indexcache* /tmp/luci-modulecache*
```

## Contributing

1. Clone the repo
2. Create a branch: `git checkout -b feature/my-feature`
3. Always check: `cargo check && cargo test`
4. Increment the version in `Cargo.toml` and `buildipk.sh`
5. Test with `bash buildipk.sh` before submitting a PR
