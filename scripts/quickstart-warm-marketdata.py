#!/usr/bin/env python3
"""Open a short WebSocket subscription so the market-data service asks the
engine for a depth snapshot.

The terminal does this when a user opens a book, but the quickstart waits for
the options-ledger discovery status before it prints the URLs. This helper uses
only the Python standard library and exits after a couple of seconds; a failure
is non-fatal because the terminal will subscribe later.
"""

import base64
import json
import os
import socket
import sys
import time
from urllib.parse import urlparse


def subscribe(url: str, topics: list[str], seconds: float = 3.0) -> None:
    parsed = urlparse(url)
    if parsed.scheme != "ws":
        raise SystemExit(f"only ws:// is supported, got {url}")
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or 80
    path = parsed.path or "/ws"
    if parsed.query:
        path += "?" + parsed.query

    sock = socket.create_connection((host, port), timeout=5)
    key = base64.b64encode(os.urandom(16)).decode()
    request = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: {host}:{port}\r\n"
        "Upgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        "Sec-WebSocket-Version: 13\r\n"
        "\r\n"
    )
    sock.sendall(request.encode())
    response = b""
    while b"\r\n\r\n" not in response:
        chunk = sock.recv(4096)
        if not chunk:
            raise SystemExit("websocket handshake closed")
        response += chunk
    if b" 101 " not in response.split(b"\r\n", 1)[0]:
        raise SystemExit(f"websocket handshake failed: {response[:120]!r}")

    payload = json.dumps(
        {"method": "SUBSCRIBE", "params": topics, "id": 1},
        separators=(",", ":"),
    ).encode()
    mask = os.urandom(4)
    header = bytes([0x81])
    length = len(payload)
    if length < 126:
        header += bytes([0x80 | length])
    elif length < 65536:
        header += bytes([0x80 | 126]) + length.to_bytes(2, "big")
    else:
        header += bytes([0x80 | 127]) + length.to_bytes(8, "big")
    masked = bytes(byte ^ mask[index % 4] for index, byte in enumerate(payload))
    sock.sendall(header + mask + masked)

    sock.settimeout(0.5)
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            if not sock.recv(4096):
                break
        except (TimeoutError, socket.timeout):
            continue
    sock.close()


if __name__ == "__main__":
    if len(sys.argv) < 3:
        raise SystemExit("usage: quickstart-warm-marketdata.py <ws-url> <topic>...")
    subscribe(sys.argv[1], sys.argv[2:])
