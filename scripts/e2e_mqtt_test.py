#!/usr/bin/env python3
"""
TydomBridge E2E MQTT Test
Connects to MQTT broker and listens to all topics in real-time.
Usage: python3 scripts/e2e_mqtt_test.py [--host HOST] [--port PORT] [--duration SECS]
"""

import paho.mqtt.client as mqtt
import json
import time
import sys
import argparse
from datetime import datetime

DEFAULT_HOST = "192.168.1.X"
DEFAULT_PORT = 1883
DEFAULT_USER = "MQTT"
DEFAULT_PASS = "***REDACTED***"

RED = "\033[91m"
GREEN = "\033[92m"
YELLOW = "\033[93m"
BLUE = "\033[94m"
CYAN = "\033[96m"
MAGENTA = "\033[95m"
RESET = "\033[0m"
BOLD = "\033[1m"

stats = {"total": 0, "discovery": 0, "state": 0, "health": 0, "command": 0, "other": 0}
devices_seen = set()

def categorize(topic):
    if topic.startswith("homeassistant/") and topic.endswith("/config"):
        return "discovery", CYAN
    if topic.endswith("/status") or topic.endswith("/health"):
        return "health", GREEN
    if any(topic.endswith(s) for s in ["/set_positionCmd", "/set_position", "/set_levelCmd", "/set_level", "/set_alarm_state"]):
        return "command", MAGENTA
    if any(s in topic for s in ["/current_position", "/current_level", "/current_tilt", "/state", "/alarmState", "/alarmMode", "/attributes"]):
        return "state", YELLOW
    return "other", BLUE

def on_connect(client, userdata, flags, rc):
    if rc == 0:
        print(f"{GREEN}{BOLD}✓ Connected to MQTT broker{RESET}")
        client.subscribe("#")
        print(f"{CYAN}Subscribed to all topics (#){RESET}\n")
    else:
        print(f"{RED}Connection failed: rc={rc}{RESET}")

def on_message(client, userdata, msg):
    topic = msg.topic
    payload_raw = msg.payload.decode("utf-8", errors="replace")
    ts = datetime.now().strftime("%H:%M:%S.%f")[:12]
    cat, color = categorize(topic)
    stats["total"] += 1
    stats[cat] = stats.get(cat, 0) + 1
    parts = topic.split("/")
    if len(parts) >= 3:
        devices_seen.add(parts[2])
    try:
        obj = json.loads(payload_raw)
        payload_str = json.dumps(obj, ensure_ascii=False)
        if len(payload_str) > 150:
            payload_str = payload_str[:147] + "..."
    except Exception:
        payload_str = payload_raw[:150]
    print(f"{color}[{ts}] [{cat:10s}] {topic}{RESET}")
    print(f"         → {payload_str}")

def on_disconnect(client, userdata, rc):
    print(f"\n{YELLOW}Disconnected (rc={rc}){RESET}")

def print_stats():
    print(f"\n{BOLD}--- Statistics ---{RESET}")
    print(f"Total messages : {stats['total']}")
    print(f"  Discovery    : {stats['discovery']}")
    print(f"  State        : {stats['state']}")
    print(f"  Health       : {stats['health']}")
    print(f"  Commands     : {stats['command']}")
    print(f"  Other        : {stats['other']}")
    print(f"Devices seen   : {len(devices_seen)}")
    if devices_seen:
        print(f"  IDs          : {', '.join(sorted(devices_seen))}")

def main():
    parser = argparse.ArgumentParser(description="TydomBridge E2E MQTT Test")
    parser.add_argument("--host", default=DEFAULT_HOST)
    parser.add_argument("--port", type=int, default=DEFAULT_PORT)
    parser.add_argument("--user", default=DEFAULT_USER)
    parser.add_argument("--password", default=DEFAULT_PASS)
    parser.add_argument("--duration", type=int, default=60, help="Listen duration in seconds (0=infinite)")
    args = parser.parse_args()

    print(f"{BOLD}TydomBridge E2E MQTT Test{RESET}")
    print(f"Broker: {args.host}:{args.port} (user={args.user})")
    print(f"Duration: {'infinite' if args.duration == 0 else f'{args.duration}s'}\n")

    client = mqtt.Client(client_id="tydombridge-e2e-test")
    client.username_pw_set(args.user, args.password)
    client.on_connect = on_connect
    client.on_message = on_message
    client.on_disconnect = on_disconnect

    try:
        client.connect(args.host, args.port, keepalive=60)
        client.loop_start()
        if args.duration == 0:
            print("Infinite listen — Ctrl+C to stop\n")
            while True:
                time.sleep(1)
        else:
            time.sleep(args.duration)
    except KeyboardInterrupt:
        pass
    except Exception as e:
        print(f"{RED}Error: {e}{RESET}")
    finally:
        client.loop_stop()
        client.disconnect()
        print_stats()

if __name__ == "__main__":
    main()
