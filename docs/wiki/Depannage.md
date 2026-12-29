# Troubleshooting

## The service does not start

### Quick diagnosis

```bash
# 1. Check that the binary exists
ls -la /opt/bin/tydombridge

# 2. Test directly (shows logs in the terminal)
/opt/bin/tydombridge

# 3. Check status via procd
/etc/init.d/tydombridge status

# 4. View system logs
logread | grep tydom | tail -30
```

### "not found" although the file exists

**Cause**: binary compiled for glibc (`ld-linux-aarch64.so.1`) while OpenWrt uses musl (`ld-musl-aarch64.so.1`).

**Solution**: install the `aarch64-unknown-linux-musl` version (v1.0.7+). The static musl binary works on every OpenWrt version.

```bash
# Check binary type
file /opt/bin/tydombridge
# → ELF ... statically linked  ← correct (static musl)
# → ELF ... interpreter /lib/ld-linux-aarch64.so.1  ← wrong (glibc)
```

### Crash loop (restart loop)

```bash
logread | grep -i procd | grep tydom
# → "crash loop N crashes" → the binary crashes at startup
```

**Possible causes**:
1. Missing or invalid configuration (empty Tydom MAC) → check the Tydom tab in LuCI
2. Port already in use → `netstat -tlnp | grep 370`
3. glibc binary on musl → see section above

With v1.0.7, the service starts even without configuration (it logs a warning and waits).

---

## HomeKit — no device detected

### Check that the bridge is advertised via mDNS

```bash
# On a Mac/Linux on the same network
dns-sd -B _hap._tcp local
# or
avahi-browse -t _hap._tcp
```

If the bridge does not appear:
1. Check that the service is running: `logread | grep mDNS`
2. Check the OpenWrt firewall (see below)
3. Check that the router does not block mDNS multicast (UDP port 5353)

### OpenWrt firewall — QR code does not work / bridge not discovered

By default on OpenWrt 24, HAP ports (3702, 3703...) may be blocked for incoming connections from the LAN to the router INPUT.

**Solution — open HAP ports in the firewall**:

```bash
# Method 1: accept all connections from the LAN to the router (INPUT)
# (already the default on OpenWrt if the lan zone has target ACCEPT)

# Method 2: specific rule if needed
uci add firewall rule
uci set firewall.@rule[-1].name='Allow-HomeKit-HAP'
uci set firewall.@rule[-1].target='ACCEPT'
uci set firewall.@rule[-1].src='lan'
uci set firewall.@rule[-1].dest_port='3702 3703 3704 3705'
uci set firewall.@rule[-1].proto='tcp'
uci commit firewall && service firewall restart
```

**Check active iptables rules**:
```bash
iptables -L INPUT -n -v | grep -E "3702|3703|ACCEPT"
```

**Check that mDNS multicast passes**:
```bash
# mDNS traffic uses 224.0.0.251:5353 UDP
tcpdump -i br-lan host 224.0.0.251 and port 5353
# → Should show packets when starting a HomeKit discovery
```

### QR code scanned but "accessory not found"

1. Is the service started? `logread | grep "HAP server listening"`
2. Is the port reachable? `telnet 192.168.1.X 3702` (must connect)
3. Is the bridge already paired? → delete `/etc/tydombridge/bridge_0.json` and restart

---

## Admin panel unreachable (port 8080)

The OpenWrt firewall blocks access from the LAN to router port 8080 by default.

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

## LuCI — TydomBridge page empty or missing

```bash
# Invalidate LuCI cache
rm -f /tmp/luci-indexcache* /tmp/luci-modulecache*

# Check that files are in place
ls /usr/share/luci/menu.d/luci-app-tydombridge.json
ls /www/luci-static/resources/view/tydombridge/tydombridge.js
```

If files are missing, reinstall the IPK.

---

## Tydom connection fails

```bash
logread | grep tydom | grep -i "connect\|error\|fail" | tail -20
```

**Common causes**:

| Symptom | Cause | Solution |
|----------|-------|---------|
| `TCP connect refused` | Wrong local IP or box off | Check IP in LuCI → Tydom |
| `TLS handshake failed` | Expired certificate or box too old | Switch to Cloud mode |
| `401 Unauthorized` | Wrong password | Check Tydom password |
| `MAC must be 12 characters` | Wrong MAC | Check (12 chars, no separators) |

---

## Useful commands

```bash
# Real-time logs
logread -f | grep -i tydom

# Restart the service
/etc/init.d/tydombridge restart

# Show complete UCI configuration
uci show tydombridge

# Check listening ports
netstat -tlnp | grep -E "3702|3703|8080"

# Check binary
file /opt/bin/tydombridge
/opt/bin/tydombridge --version 2>/dev/null || echo "no --version option"
```
