# Tydom Connection Protocol

This document details the connection and authentication flow for Delta Dore Tydom gateways (Local and Cloud).

## Overview
Connection is a four-phase process performed over a TLS-encrypted TCP stream (port 443).

### 1. HTTP Auth Challenge
The client sends an initial unauthenticated HTTP GET request to obtain a Digest challenge.

**Request:**
```http
GET /mediation/client?mac=[MAC_ADDRESS]&appli=1 HTTP/1.1
Host: [LOCAL_IP_OR_HOST]
User-Agent: DeltaDoreApplication-prod/686 CFNetwork/1404.0.5 Darwin/22.3.0
```

**Response (401 Unauthorized):**
The server returns a `WWW-Authenticate` header containing `realm`, `nonce`, `qop`, and `opaque`.

---

### 2. Digest Auth Calculation (RFC 7616)
The client calculates the Digest response using standard MD5 hashing.

#### Local Realm Quirks
- **Local Connection**: Tydom firmware often requires the realm to be exactly `"Protected Area"` or `"protected area"` (case-variable between versions) for local TCP connections, even if the hub returns something else.
- **Remote Connection**: Typically uses `"ServiceMedia"`.

#### Hashing Components
1.  **HA1**: `md5(username:realm:password)`
    - *Username* is the Hub MAC address (usually lowercase).
    - *Password* is the Tydom password (app password or default).
2.  **HA2**: `md5(GET:/mediation/client?mac=[MAC_ADDRESS]&appli=1)`
3.  **Response**: `md5(HA1:nonce:nc:cnonce:qop:HA2)`
    - `nc`: Nonce counter (e.g., `00000001`).
    - `cnonce`: Client nonce (random 8-char hex).

---

### 3. WebSocket Upgrade
The client initiates a WebSocket handshake including the `Authorization` header and the same `User-Agent`.

**Headers Required:**
```http
GET /mediation/client?mac=[MAC_ADDRESS]&appli=1 HTTP/1.1
Upgrade: websocket
Connection: Upgrade
Sec-WebSocket-Key: [GENERATED_KEY]
Sec-WebSocket-Version: 13
User-Agent: [SAME_AS_PHASE_1]
Authorization: Digest username="...", realm="...", nonce="...", uri="...", response="...", qop=auth, nc=..., cnonce="...", opaque="..."
```

On success, the server returns **101 Switching Protocols**.

---

### 4. HTTP-over-WebSocket Framing
Tydom uses an HTTP-like framing *inside* binary WebSocket messages.

#### Outgoing Messages
Messages are binary frames containing:
`[METHOD] [URL] HTTP/1.1\r\nContent-Type: ...\r\nTransac-Id: [ID]\r\n\r\n[JSON_BODY]`

- **Local**: Standard HTTP string.
- **Remote**: Preceded by a `\x02` byte.

#### Incoming Messages
- **Responses**: Match the `Transac-Id` of the request.
- **Push Notifications**: unsolicited `PUT` requests (e.g., `/devices/data`) sent by the server.

---

### 5. Keep-Alive
The connection requires periodic WebSocket **PING** frames (typically every 30s) to prevent timeout from the interior router or the hub's gateway.

---
> [!IMPORTANT]
> Always match the `User-Agent` between the challenge request and the upgrade request, as some firmware versions validate consistent traffic.
