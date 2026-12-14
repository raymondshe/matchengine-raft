#!/usr/bin/env python3
"""Small NATS protocol probe for the #8 multi-node NATS drill.

This is deliberately dependency-free: the lab images do not ship the `nats`
CLI, and the drill must run from a workstation with only Python 3, kubectl and
the repository.  It speaks enough of the NATS client protocol for Core
publish/subscribe and the JetStream stream API.

Examples:
    python3 scripts/nats_ha_probe.py --url nats://127.0.0.1:14222 core
    python3 scripts/nats_ha_probe.py --url nats://127.0.0.1:14222 prepare
    python3 scripts/nats_ha_probe.py --url nats://127.0.0.1:14222 verify
    python3 scripts/nats_ha_probe.py --url nats://127.0.0.1:14222 delete
"""

from __future__ import annotations

import argparse
import base64
import json
import socket
import sys
import time
import uuid
from typing import Any


class NatsError(RuntimeError):
    pass


class Nats:
    def __init__(self, url: str, name: str) -> None:
        if not url.startswith("nats://"):
            raise NatsError(f"only nats:// URLs are supported, got {url!r}")
        host_port = url.removeprefix("nats://")
        if ":" in host_port:
            host, port = host_port.rsplit(":", 1)
            port = int(port)
        else:
            host, port = host_port, 4222
        self.socket = socket.create_connection((host, port), timeout=10)
        self.reader = self.socket.makefile("rb")
        info = self.reader.readline()
        if not info.startswith(b"INFO "):
            raise NatsError(f"expected INFO, got {info!r}")
        connect = {
            "verbose": False,
            "pedantic": False,
            "tls_required": False,
            "name": name,
            "lang": "python",
            "version": "0",
            "protocol": 1,
            "headers": True,
            "no_responders": True,
        }
        self.socket.sendall(
            f"CONNECT {json.dumps(connect, separators=(',', ':'))}\r\nPING\r\n".encode()
        )
        while True:
            line = self.reader.readline()
            if line == b"PONG\r\n":
                break
            if line.startswith(b"-ERR"):
                raise NatsError(line.decode(errors="replace").strip())
            if line == b"":
                raise NatsError("server closed during connect")
        self.next_sid = 0
        self.inbox = f"_INBOX.{uuid.uuid4().hex}"

    def close(self) -> None:
        try:
            self.reader.close()
        finally:
            self.socket.close()

    def _send(self, data: bytes) -> None:
        self.socket.sendall(data)

    def subscribe(self, subject: str, sid: int | None = None) -> int:
        if sid is None:
            self.next_sid += 1
            sid = self.next_sid
        self._send(f"SUB {subject} {sid}\r\n".encode())
        return sid

    def publish(self, subject: str, payload: bytes | str, reply: str | None = None) -> None:
        if isinstance(payload, str):
            payload = payload.encode()
        reply_part = f" {reply}" if reply else ""
        self._send(f"PUB {subject}{reply_part} {len(payload)}\r\n".encode())
        self._send(payload + b"\r\n")

    def _read_frame(self) -> tuple[str, int, bytes]:
        while True:
            line = self.reader.readline()
            if line == b"":
                raise NatsError("server closed the connection")
            if line == b"PING\r\n":
                self._send(b"PONG\r\n")
                continue
            if line in (b"PONG\r\n", b"+OK\r\n"):
                continue
            if line.startswith(b"INFO "):
                continue
            if line.startswith(b"-ERR"):
                raise NatsError(line.decode(errors="replace").strip())
            parts = line.rstrip(b"\r\n").split()
            if not parts:
                continue
            if parts[0] == b"MSG":
                subject = parts[1].decode()
                sid = int(parts[2])
                size = int(parts[3])
                payload = self.reader.read(size + 2)[:-2]
                return subject, sid, payload
            if parts[0] == b"HMSG":
                subject = parts[1].decode()
                sid = int(parts[2])
                # HMSG <subject> <sid> [reply] <header-size> <total-size>
                header_size = int(parts[-2])
                total_size = int(parts[-1])
                raw = self.reader.read(total_size + 2)[:-2]
                return subject, sid, raw[header_size:]
            raise NatsError(f"unexpected protocol line {line!r}")

    def request(self, subject: str, body: dict[str, Any], timeout: float = 10.0) -> dict[str, Any]:
        self.next_sid += 1
        sid = self.next_sid
        inbox = f"{self.inbox}.{sid}"
        self.subscribe(inbox, sid)
        self.publish(subject, json.dumps(body, separators=(",", ":")), reply=inbox)
        self.socket.settimeout(timeout)
        while True:
            received, frame_sid, payload = self._read_frame()
            if frame_sid == sid and received == inbox:
                try:
                    return json.loads(payload)
                except json.JSONDecodeError as error:
                    raise NatsError(f"invalid JSON response: {payload!r}") from error


def jetstream_error(response: dict[str, Any], action: str) -> None:
    if "error" in response:
        raise NatsError(f"{action}: {response['error']}")


def delete_stream(client: Nats, stream: str) -> None:
    response = client.request(f"$JS.API.STREAM.DELETE.{stream}", {})
    if "error" in response:
        # 10059 is "stream not found"; a fresh drill is allowed to start clean.
        error = response["error"]
        code = error.get("err_code", error.get("code"))
        if code != 10059:
            jetstream_error(response, f"delete stream {stream}")


def stream_info(client: Nats, stream: str) -> dict[str, Any]:
    response = client.request(f"$JS.API.STREAM.INFO.{stream}", {})
    jetstream_error(response, f"stream info {stream}")
    return response


def get_message(client: Nats, stream: str, sequence: int = 1) -> bytes:
    response = client.request(
        f"$JS.API.STREAM.MSG.GET.{stream}", {"seq": sequence}
    )
    jetstream_error(response, f"get {stream} seq {sequence}")
    message = response.get("message")
    if not message:
        raise NatsError(f"stream {stream} has no message at sequence {sequence}")
    return base64.b64decode(message["data"])


def check_stream_cluster(info: dict[str, Any], expected: int) -> dict[str, Any]:
    config = info.get("config") or {}
    if config.get("num_replicas") != expected:
        raise NatsError(
            f"stream replicas is {config.get('num_replicas')}, expected {expected}"
        )
    cluster = info.get("cluster") or {}
    peers = cluster.get("replicas") or []
    if len(peers) != expected - 1:
        raise NatsError(
            f"stream cluster reports {len(peers) + 1} servers, expected {expected}: {cluster}"
        )
    if not cluster.get("leader"):
        raise NatsError(f"stream has no leader: {cluster}")
    return cluster


def action_core(args: argparse.Namespace) -> dict[str, Any]:
    client = Nats(args.url, "nats-ha-probe-core")
    try:
        subject = f"ha.drill.core.{time.time_ns()}"
        sid = client.subscribe(subject)
        payload = f"core-{time.time_ns()}".encode()
        client.publish(subject, payload)
        client.socket.settimeout(5)
        while True:
            received, frame_sid, data = client._read_frame()
            if frame_sid == sid and received == subject:
                if data != payload:
                    raise NatsError(f"core payload mismatch: {data!r} != {payload!r}")
                return {
                    "action": "core",
                    "subject": subject,
                    "payload": payload.decode(),
                }
    finally:
        client.close()


def action_prepare(args: argparse.Namespace) -> dict[str, Any]:
    client = Nats(args.url, "nats-ha-probe-prepare")
    try:
        delete_stream(client, args.stream)
        response = client.request(
            f"$JS.API.STREAM.CREATE.{args.stream}",
            {
                "name": args.stream,
                "subjects": [args.subject],
                "retention": "limits",
                "max_msgs": 32,
                "storage": "file",
                "num_replicas": args.replicas,
            },
        )
        jetstream_error(response, f"create stream {args.stream}")
        client.publish(args.subject, args.payload)
        # Stream state is applied asynchronously; poll briefly instead of
        # assuming the first INFO reflects the publish.
        deadline = time.monotonic() + 10
        while True:
            info = stream_info(client, args.stream)
            if info.get("state", {}).get("messages", 0) >= 1:
                break
            if time.monotonic() >= deadline:
                raise NatsError("stream did not retain the published message")
            time.sleep(0.1)
        cluster = check_stream_cluster(info, args.replicas)
        return {
            "action": "prepare",
            "stream": args.stream,
            "subject": args.subject,
            "payload": args.payload,
            "stream_leader": cluster.get("leader"),
            "num_replicas": args.replicas,
            "messages": info["state"]["messages"],
        }
    finally:
        client.close()


def action_verify(args: argparse.Namespace) -> dict[str, Any]:
    client = Nats(args.url, "nats-ha-probe-verify")
    try:
        info = stream_info(client, args.stream)
        data = get_message(client, args.stream)
        if data.decode(errors="replace") != args.payload:
            raise NatsError(
                f"retained payload mismatch: {data!r} != {args.payload!r}"
            )
        cluster = check_stream_cluster(info, args.replicas)
        return {
            "action": "verify",
            "stream": args.stream,
            "payload": data.decode(errors="replace"),
            "stream_leader": cluster.get("leader"),
            "num_replicas": args.replicas,
            "messages": info.get("state", {}).get("messages"),
        }
    finally:
        client.close()


def action_delete(args: argparse.Namespace) -> dict[str, Any]:
    client = Nats(args.url, "nats-ha-probe-delete")
    try:
        delete_stream(client, args.stream)
        return {"action": "delete", "stream": args.stream}
    finally:
        client.close()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--url",
        default="nats://127.0.0.1:4222",
        help="NATS server URL (nats://host:port)",
    )
    parser.add_argument("--stream", default="HA_DRILL")
    parser.add_argument("--subject", default="ha.drill")
    parser.add_argument("--payload", default="before-failover")
    parser.add_argument("--replicas", type=int, default=3)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("core", help="Core publish/subscribe round trip")
    sub.add_parser("prepare", help="recreate a replicated stream and retain one message")
    sub.add_parser("verify", help="read the retained message and assert the cluster")
    sub.add_parser("delete", help="delete the drill stream")
    args = parser.parse_args()

    action = {
        "core": action_core,
        "prepare": action_prepare,
        "verify": action_verify,
        "delete": action_delete,
    }[args.action]
    try:
        result = action(args)
    except (NatsError, OSError) as error:
        print(f"nats-ha-probe: {error}", file=sys.stderr)
        return 1
    print(json.dumps(result, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
