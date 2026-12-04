# HAP-python HomeKit Implementation Analysis

Reference: HAP-python (https://github.com/IcemanStack/HAP-python)
Last updated: 2026-02-26

## Key Files Structure

```
pyhap/
├── accessory.py          # Accessory and Bridge classes
├── service.py            # Service implementation
├── characteristic.py     # Characteristic with validation
├── hap_protocol.py       # HAP server protocol, encryption
├── hap_handler.py        # HTTP request handlers, pairing flow
├── hap_server.py         # TCP server
├── tlv.py                # TLV encoding/decoding
├── hsrp.py               # SRP-6a server
├── hap_crypto.py         # ChaCha20-Poly1305 wrapper
├── state.py              # Accessory state, pairing data
└── accessory_driver.py   # Main driver
```

## Pairing Flow (pair-setup)

### M1 → M2: Server Challenge
```python
# Server generates SRP salt and public key B
salt, B = srp_verifier.get_challenge()

# Response TLV:
Sequence-Num: 0x02 (M2)
Salt: <16 bytes>
Public-Key: <B, 384 bytes>
```

### M2 → M3: Client Response
```python
# Client sends:
A = <client public key>
M = <client proof>

# Server verifies:
verifier.set_A(A)
hamk = verifier.verify(M)  # Returns HAMK if valid, None if invalid
```

### M3 → M4: Proof Verification
```python
# If verification failed:
return kTLVError_Unknown (0x01)  # NOT 0x02!

# If successful:
session_key = srp_verifier.get_session_key()
# Derive encryption key with HKDF
enc_key = hap_hkdf(session_key, b"Pair-Setup-Encrypt-Salt", b"Pair-Setup-Encrypt-Info")
# Decrypt client's data, verify Ed25519 signature
# ... continue to M4
```

### TLV Tags
```python
Method (0x00): 0x00 = PairSetup, 0x01 = PairVerify
Identifier (0x01): username / device ID
Salt (0x02): SRP salt
Public Key (0x03): A or B
Proof (0x04): M1 or HAMK
Encrypted Data (0x05): encrypted payload
Sequence Num (0x06): M1-M6
Error Code (0x07): error response
Signature (0x0A): Ed25519 signature
Permissions (0x0B): admin or regular user
```

## mDNS Advertisement

### TXT Record Fields
```python
{
    "pv": "1.1",                           # Protocol version
    "id": "AA:BB:CC:DD:EE:FF",             # MAC address
    "c#": "1",                             # Config version
    "s#": "1",                             # State number
    "ff": "0",                             # Feature flags (0 = no MFi)
    "md": "Device Name",                   # Model name
    "ci": "2",                             # Category (2 = Bridge)
    "sf": "1" if not paired else "0",      # Status flags (1 = discoverable)
    "sh": "base64_setup_hash",             # Setup hash
}
```

### Setup Hash Calculation
```python
# CRITICAL: This is different from our implementation!
def _setup_hash(self):
    # Hash setup_id + mac (not mac without colons!)
    setup_hash_material = self.state.setup_id + self.state.mac
    temp_hash = hashlib.sha512()
    temp_hash.update(setup_hash_material.encode())
    # Take first 4 bytes, base64 encode
    return base64.b64encode(temp_hash.digest()[:4]).decode()
```

### Status Flags (sf)
- `sf = "1"`: Device is **unpaired** and discoverable
- `sf = "0"`: Device is **paired** and not discoverable

This is the OPPOSITE of what might be expected!

## SRP-6a Implementation

### Server Parameters
```python
N = 3072-bit safe prime (G_3072)
g = 5
k = H(N | PAD(g))  # RFC 5054 multiplier
salt = 16 random bytes
```

### Key Formulas
```python
# Multiplier (RFC 5054 compliant)
k = SHA512(N | PAD(g))

# Public key B
B = (k*v + g^b) mod N

# Scrambling parameter u
u = SHA512(PAD(A) | PAD(B))

# Shared secret S
S = (A * v^u)^b mod N

# Session key K
K = SHA512(PAD(S))  # PAD(S) to 384 bytes before hashing!
```

### M1 (Client Proof)
```python
# IMPORTANT: A and B are RAW bytes (unpadded) for M1!
M1 = SHA512(
    H(N) XOR H(g) |
    H("Pair-Setup") |
    salt |
    A |           # RAW client public key (as received)
    B |           # RAW server public key (long_to_bytes, no padding)
    K
)
```

### M2 (Server Proof)
```python
# A is also RAW bytes here
HAMK = SHA512(A | M1 | K)
```

## Session Encryption

### Frame Format
```
[2 bytes length][ChaCha20-Poly1305(plaintext, AAD=length_bytes)][16 byte tag]
```

### Nonce Format
```
Pair-setup: Static label (e.g., b"\0\0\0\0PS-Msg05")
Pair-verify: LE u64 counter, zero-padded to 12 bytes
```

### HKDF Salts and Infos
```python
# Pair-Setup encryption
PAIRING_3_SALT = b"Pair-Setup-Encrypt-Salt"
PAIRING_3_INFO = b"Pair-Setup-Encrypt-Info"

# Pair-Setup accessory signature
PAIRING_5_SALT = b"Pair-Setup-Accessory-Sign-Salt"
PAIRING_5_INFO = b"Pair-Setup-Accessory-Sign-Info"

# Pair-Verify
PAIR_VERIFY_SALT = b"Pair-Verify-Encrypt-Salt"
PAIR_VERIFY_INFO = b"Pair-Verify-Encrypt-Info"

# Session keys
CIPHER_SALT = b"Control-Salt"
OUT_CIPHER_INFO = b"Control-Read-Encryption-Key"   # Accessory → Controller
IN_CIPHER_INFO = b"Control-Write-Encryption-Key"   # Controller → Accessory
```

## Characteristic Notification

### Event Queue
```python
# Events are coalesced within 500ms window
EVENT_COALESCE_TIME_WINDOW = 0.5

# Queue event
self._event_queue[(aid, iid)] = data

# Send events
if not self._event_timer:
    self._event_timer = loop.call_later(EVENT_COALESCE_TIME_WINDOW, self._send_events)
```

### Notification Format
```python
# CONTENT-TYPE: application/hap+json
# BODY: JSON array of characteristic values
[
    {"aid": 1, "iid": 2, "value": 25.5}
]
```

## State Persistence

### Stored Data
```python
{
    "paired_clients": {
        uuid: public_key_bytes,
        ...
    },
    "private_key": ed25519_private_key_bytes,
    "config_version": 1
}
```

### Persistence Triggers
- After successful pairing
- After unpairing
- After config change

## Key Differences from HAP Spec

1. **Error on M3 without M1**: Return `kTLVError_Unknown (0x01)` instead of `0x02`
2. **Session encryption**: Block-based with 2-byte length prefix
3. **Event coalescing**: Groups events within 500ms
4. **Idle timeout**: 90 hours (not specified in HAP spec)
5. **SRP M1 computation**: Uses RAW (unpadded) A and B bytes
6. **Setup hash**: SHA512(setup_id + mac)[:4] base64-encoded
