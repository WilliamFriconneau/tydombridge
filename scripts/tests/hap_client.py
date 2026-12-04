#!/usr/bin/env python3
"""
HAP client test: pair (or reconnect) + list accessories + command volet.

Usage:
  python3 hap_client.py                # pair + list + move Panoramique to 10%
  python3 hap_client.py --reset        # force a fresh pairing (delete saved credentials)
  DEVICE_ID=xx:xx:xx PIN=xxx python3 hap_client.py

Requirements:
  pip3 install aiohomekit zeroconf --break-system-packages

Notes:
  - CRITICAL: register BOTH _hap._tcp.local. and _hap._udp.local. to avoid
    TransportNotSupportedError from aiohomekit
  - aiohomekit bug workaround: pairings[alias] is set but not aliases[alias]
"""
import asyncio
import json
import pathlib
import sys

from zeroconf.asyncio import AsyncServiceBrowser, AsyncZeroconf
from aiohomekit import Controller
from aiohomekit.zeroconf import ZeroconfServiceListener
from aiohomekit.characteristic_cache import CharacteristicCacheFile

# ── Configuration ────────────────────────────────────────────────────────────
import os
DEVICE_IP = "127.0.0.1"
PORT = 3702
PIN = "123-45-678"
DEVICE_ID = os.environ.get("DEVICE_ID", "00:00:00:00:00:01")
ALIAS     = "tydom"
PAIR_DIR  = pathlib.Path("/tmp/hk_test")
PAIR_FILE = PAIR_DIR / "pairing.json"

FORCE_RESET = "--reset" in sys.argv
# ─────────────────────────────────────────────────────────────────────────────


async def run():
    PAIR_DIR.mkdir(parents=True, exist_ok=True)

    if FORCE_RESET and PAIR_FILE.exists():
        print(f"[!] --reset: deleting {PAIR_FILE}")
        PAIR_FILE.unlink()

    zc = AsyncZeroconf()
    controller = Controller(
        async_zeroconf_instance=zc,
        char_cache=CharacteristicCacheFile(PAIR_DIR / "charmap.json"),
    )

    async with zc:
        # CRITICAL: register both _tcp and _udp before entering the controller
        # context manager, otherwise aiohomekit raises TransportNotSupportedError.
        listener = ZeroconfServiceListener()
        browser = AsyncServiceBrowser(
            zc.zeroconf,
            ["_hap._tcp.local.", "_hap._udp.local."],
            listener,
        )

        async with controller:
            # ── Discovery ─────────────────────────────────────────────────────
            discovery = None
            if DEVICE_IP and PORT and DEVICE_ID:
                print(f"[1] Manual discovery: {DEVICE_ID} @ {DEVICE_IP}:{PORT}")
                # We need to create a manual discovery object for aiohomekit
                from aiohomekit.adapter import DiscoveryDescription
                from aiohomekit.model import StatusFlags
                from aiohomekit.model.categories import Categories
                
                desc = DiscoveryDescription(
                    name="Manual Bridge",
                    id=DEVICE_ID.lower(), # aiohomekit uses lowercase internal ID
                    address=DEVICE_IP,
                    port=PORT,
                    status_flags=StatusFlags.UNPAIRED if not PAIR_FILE.exists() else StatusFlags.PAIRED,
                    category=Categories.BRIDGE,
                    config_num=1,
                    setup_hash="", # Not strictly needed for connect
                    model="Manual",
                    feature_flags=0,
                    protocol_version="1.1",
                )
                discovery = controller.add_device(desc)
            else:
                print(f"[1] Searching for {DEVICE_ID} (mDNS, up to 10s)…")
                try:
                    discovery = await controller.async_find(DEVICE_ID, timeout=5.0)
                except Exception as e:
                    print(f"    ERROR: {e}")
                    print("    → Is the bridge running? Is mDNS working?")
                    await browser.async_cancel()
                    return
            
            if discovery:
                print(f"    Target: {discovery.description.name} @ "
                      f"{discovery.description.address}:{discovery.description.port}  "
                      f"sf={discovery.description.status_flags.value}")

            # ── Pair or reconnect ─────────────────────────────────────────────
            pairing = None

            # Try to load existing credentials
            if PAIR_FILE.exists():
                try:
                    saved = json.loads(PAIR_FILE.read_text())
                    if ALIAS in saved and saved[ALIAS]:
                        # controller.load_pairing() properly registers the pairing in the
                        # outer Controller wrapper (sets pairings[device_id] + aliases[alias])
                        loaded = controller.load_pairing(ALIAS, saved[ALIAS])
                        if loaded:
                            pairing = loaded
                            print(f"[2] Reconnecting with saved credentials (device_id={pairing.id})…")
                except Exception as e:
                    print(f"[2] Could not load saved credentials: {e}")
                    pairing = None

            if pairing is None:
                sf = discovery.description.status_flags.value
                if sf == 0:
                    print(f"[2] Bridge is already paired (sf=0).")
                    print("    Run with --reset after resetting the bridge pairing,")
                    print("    or delete /tmp/hk_test/pairing.json and reset via admin UI.")
                    await browser.async_cancel()
                    return

                print(f"[2] Pairing with PIN {PIN}…")
                try:
                    finish = await discovery.async_start_pairing(ALIAS)
                    pairing = await finish(PIN)

                    # Note: in aiohomekit 3.x, finish_pairing stores the pairing in
                    # IpController.pairings (the inner transport), not in the outer
                    # Controller.pairings/aliases. Save pairing_data directly from the
                    # returned IpPairing object, then reload via controller.load_pairing()
                    # to properly register it with the outer Controller wrapper.
                    save_dict = {ALIAS: dict(pairing.pairing_data)}
                    PAIR_FILE.write_text(json.dumps(save_dict, indent=2, default=str))
                    print(f"    Pairing saved to {PAIR_FILE} ({PAIR_FILE.stat().st_size} bytes)")
                except Exception as e:
                    print(f"    PAIRING FAILED: {e}")
                    await browser.async_cancel()
                    return

            # ── GET /accessories ──────────────────────────────────────────────
            print(f"[3] GET /accessories…")
            try:
                accs = await pairing.list_accessories_and_characteristics()
            except Exception as e:
                print(f"    ERROR: {e}")
                await browser.async_cancel()
                return

            if isinstance(accs, dict):
                acc_list = accs.get("accessories", [])
            else:
                acc_list = accs or []

            print(f"    {len(acc_list)} accessory(ies) found")

            # HAP UUIDs for WindowCovering characteristics (short form)
            UUID_CURRENT_POSITION = "0000006F"
            UUID_TARGET_POSITION  = "0000007C"
            UUID_POSITION_STATE   = "00000072"

            # Find Panoramique's Target Position
            # The script targets TARGET_DEVICE by name (exact match, case-insensitive)
            TARGET_DEVICE = "panoramique"
            target_aid = None
            target_iid = None

            for acc in acc_list:
                aid = acc.get("aid")
                # Get the accessory name
                acc_name = f"AID={aid}"
                for svc in acc.get("services", []):
                    for c in svc.get("characteristics", []):
                        if "00000023" in c.get("type", ""):  # Name characteristic
                            acc_name = c.get("value", acc_name)
                for svc in acc.get("services", []):
                    stype = svc.get("type", "?")
                    for char in svc.get("characteristics", []):
                        desc  = char.get("description", "")
                        val   = char.get("value")
                        iid   = char.get("iid")
                        ctype = char.get("type", "?")
                        perms = char.get("perms", [])
                        w     = "[W]" if ("pw" in perms or "wr" in perms) else "   "
                        short = ctype.split("-")[0].lstrip("0") if "-" in ctype else ctype
                        if not desc:
                            desc = short
                        print(f"    AID={aid:2} IID={iid:3} {w} [{stype[:12]:12}] {desc:24} = {val}  ({acc_name})")
                        # Match Target Position UUID on the target device
                        if UUID_TARGET_POSITION in ctype and acc_name.lower() == TARGET_DEVICE:
                            target_aid = aid
                            target_iid = iid
                            print(f"         ↑ Target Position pour '{acc_name}' trouvé!")

            # ── GET current position, move +10%, verify ───────────────────────
            if target_aid is not None:
                # Find CurrentPosition IID for same accessory
                current_pos_iid = None
                for acc in acc_list:
                    if acc.get("aid") != target_aid:
                        continue
                    for svc in acc.get("services", []):
                        for char in svc.get("characteristics", []):
                            if UUID_CURRENT_POSITION in char.get("type", ""):
                                current_pos_iid = char.get("iid")
                                current_before = char.get("value", 0)

                print(f"\n[4] Position actuelle de '{TARGET_DEVICE}' = {current_before}%")
                new_target = min(100, (current_before or 0) + 10)
                print(f"    → Commande : TargetPosition = {new_target}% (+10%)")

                try:
                    res = await pairing.put_characteristics(
                        [(target_aid, target_iid, new_target)]
                    )
                    print(f"    PUT résultat: {res}")
                except Exception as e:
                    print(f"    PUT failed: {e}")
                    await browser.async_cancel()
                    return

                # Wait for the shutter to move and the bridge to update
                wait_time = 20
                print(f"    Attente {wait_time}s que le volet atteigne sa position et envoie un push…")
                for i in range(wait_time):
                    await asyncio.sleep(1)
                    if (wait_time - i) % 5 == 0:
                        print(f"    … {wait_time-i}s restantes")

                # Read back current position
                if current_pos_iid is not None:
                    try:
                        chars = await pairing.get_characteristics([(target_aid, current_pos_iid)])
                        current_after = chars.get((target_aid, current_pos_iid), {}).get("value", "?")
                        print(f"\n[5] Position lue après déplacement (POLL) : {current_after}%")
                        if current_after == new_target:
                            print(f"    ✅ SUCCÈS : position = {new_target}% comme demandé")
                        else:
                            print(f"    ⚠  Position lue ({current_after}%) ≠ cible ({new_target}%) — volet encore en mouvement ?")
                    except Exception as e:
                        print(f"    GET position failed: {e}")
            else:
                print(f"\n[!] Device '{TARGET_DEVICE}' with TargetPosition not found.")

        await browser.async_cancel()


asyncio.run(run())
