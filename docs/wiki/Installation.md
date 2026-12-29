# Installation

## Prerequisites

| Item | Required |
|---------|---------|
| Router | **aarch64_cortex-a53** architecture (compatible OpenWrt router) |
| OpenWrt | **23.05+** or **24.10+** (modern LuCI JS) |
| RAM | ≥ 256 MB recommended |
| Flash | ~8 MB free for the binary |
| Tydom box | Delta Dore Tydom 1.0 or 2.0 (local or cloud connection) |

> **Architecture note**: the binary is compiled for musl libc (static). It will not run on other architectures without recompilation.

## Download the IPK

From the [GitHub Releases](../../releases/) or by building from source (see [Development](Developpement.md)).

The file is named: `tydombridge_X.Y.Z_aarch64_cortex-a53.ipk`

## Install via LuCI

1. **System → Software → Upload Package**
2. Select the `.ipk` file
3. Click **Upload & Install**

The LuCI interface appears automatically under **Services → TydomBridge** after installation.

## Install from the command line

```bash
# From your PC (adapt the router IP)
scp tydombridge_1.0.7_aarch64_cortex-a53.ipk root@<router-address>:/tmp/

# On the router
opkg install /tmp/tydombridge_1.0.7_aarch64_cortex-a53.ipk
```

If an older version is already installed:
```bash
opkg remove tydombridge
opkg install /tmp/tydombridge_1.0.7_aarch64_cortex-a53.ipk
```

## What the IPK installs

| Path | Description |
|--------|-------------|
| `/opt/bin/tydombridge` | Main binary (static musl, ~7 MB) |
| `/etc/init.d/tydombridge` | procd script (automatic start) |
| `/etc/config/tydombridge` | UCI configuration (never overwritten by an update) |
| `/usr/share/luci/menu.d/luci-app-tydombridge.json` | LuCI menu |
| `/usr/share/rpcd/acl.d/luci-app-tydombridge.json` | LuCI permissions (UCI read/write) |
| `/www/luci-static/resources/view/tydombridge/tydombridge.js` | LuCI interface |
| `/etc/sysupgrade.conf.d/tydombridge` | Automatic backup during firmware updates |

## First start

After installation, the service starts automatically. Go to **Services → TydomBridge** in LuCI, then:

1. **Tydom** tab: enter the MAC and password
2. **HomeKit** tab: check the bridges (2 by default)
3. Click **Save & Apply**
4. **Status** tab: check that the Tydom connection is established

## Open the firewall port (admin panel)

The administration panel on port 8080 is blocked by default by the OpenWrt firewall. To access it from the LAN:

```bash
uci add firewall rule
uci set firewall.@rule[-1].name='Allow-TydomBridge-Admin'
uci set firewall.@rule[-1].target='ACCEPT'
uci set firewall.@rule[-1].src='lan'
uci set firewall.@rule[-1].dest_port='8080'
uci set firewall.@rule[-1].proto='tcp'
uci commit firewall && service firewall restart
```

Or via **Network → Firewall → Traffic Rules** in LuCI.

## Persistence during firmware updates (sysupgrade)

The following data is automatically backed up during an OpenWrt sysupgrade:
- `/etc/config/tydombridge` — UCI configuration (Tydom credentials, bridges, alarm, MQTT)
- `/etc/tydombridge/` — HomeKit pairing data (do not delete, otherwise re-pairing is required)

## Uninstall

```bash
opkg remove tydombridge
# Remove the config if desired (careful: loses HomeKit pairing)
rm -rf /etc/tydombridge /etc/config/tydombridge
```
