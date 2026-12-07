#!/usr/bin/env python3
"""Expose a loopback-only host proxy to the OrbStack pods.

QuickQ (and similar macOS proxy clients) bind their HTTP/SOCKS proxy to
127.0.0.1 only. Pods can reach the host through `host.docker.internal`, but not
the host loopback. This tiny TCP relay forwards that address to the proxy:

    python3 scripts/quickq-relay.py 11003 127.0.0.1 10903

Then point `perp-mark --proxy` at `http://host.docker.internal:11003` and allow
egress to `0.250.250.254/32:11003` in the mark NetworkPolicy. The relay handles
HTTP CONNECT transparently; it does not terminate TLS.
"""

import asyncio
import sys

LISTEN_PORT = int(sys.argv[1]) if len(sys.argv) > 1 else 11003
UPSTREAM_HOST = sys.argv[2] if len(sys.argv) > 2 else "127.0.0.1"
UPSTREAM_PORT = int(sys.argv[3]) if len(sys.argv) > 3 else 10903


async def pump(reader, writer):
    try:
        while True:
            data = await reader.read(65536)
            if not data:
                break
            writer.write(data)
            await writer.drain()
    except Exception:
        pass
    finally:
        try:
            writer.close()
        except Exception:
            pass


async def handle(client_reader, client_writer):
    try:
        upstream_reader, upstream_writer = await asyncio.open_connection(
            UPSTREAM_HOST, UPSTREAM_PORT
        )
    except Exception:
        client_writer.close()
        return
    await asyncio.gather(
        pump(client_reader, upstream_writer),
        pump(upstream_reader, client_writer),
    )


async def main():
    server = await asyncio.start_server(handle, "0.0.0.0", LISTEN_PORT)
    async with server:
        await server.serve_forever()


asyncio.run(main())
