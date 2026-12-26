"""Disposable P-256 device used by the release-server integration clients."""

import base64
import hashlib
import json
import re
import subprocess
import uuid
from urllib.error import HTTPError
from urllib.request import Request, urlopen


def digest(data):
    return hashlib.sha256(data).hexdigest()


class SignedClient:
    def __init__(self, fixture):
        self.f = fixture
        self.key = fixture.path / ("disposable-" + uuid.uuid4().hex + ".pem")
        subprocess.run(
            [
                "openssl",
                "ecparam",
                "-genkey",
                "-name",
                "prime256v1",
                "-noout",
                "-out",
                self.key,
            ],
            check=True,
        )
        der = subprocess.check_output(
            ["openssl", "pkey", "-in", self.key, "-pubout", "-outform", "DER"]
        )
        self.public = base64.b64encode(der).decode()

    def headers(
        self, challenge, method, path, body, token="", nonce="", help_access=""
    ):
        auth = "Bearer " + token if token else ""
        message = "\n".join(
            [
                "exchange-device-proof-v1",
                challenge,
                method,
                path,
                digest(auth.encode()),
                digest(nonce.encode()),
                digest(help_access.encode()),
                digest(body),
            ]
        )
        signature = subprocess.check_output(
            ["openssl", "dgst", "-sha256", "-sign", self.key], input=message.encode()
        )
        headers = {
            "X-Device-Public-Key": self.public,
            "X-Device-Signature": base64.b64encode(signature).decode(),
            "X-Device-Challenge": challenge,
            "X-Device-Content-SHA256": digest(body),
            "Content-Type": "application/json",
        }
        if token:
            headers["Authorization"] = auth
        if nonce:
            headers["Idempotency-Key"] = nonce
        if help_access:
            headers["X-Protection-Access"] = help_access
        return headers

    def envelope(self, path, token="", data=None, nonce="", method=None, raw=None):
        method = method or ("GET" if data is None and raw is None else "POST")
        body = (
            raw
            if raw is not None
            else json.dumps(data, separators=(",", ":"), ensure_ascii=False).encode()
            if data is not None
            else b""
        )
        challenge = self.f.api(
            "/auth/device-challenges", data={"publicKey": self.public}
        )["nonces"][0]
        headers = self.headers(challenge, method, path, body, token, nonce)
        if raw is not None:
            headers["Content-Type"] = "application/octet-stream"
        return path, method, headers, body if method != "GET" else None

    def send(self, envelope, want=200, service=None):
        path, method, headers, body = envelope
        req = Request(
            (service or self.f).base + "/api" + path,
            data=body,
            headers=headers,
            method=method,
        )
        try:
            response = urlopen(req, timeout=12)
        except HTTPError as err:
            response = err
        with response:
            status = response.status
            data = json.load(response)
        if want is not None:
            assert status == want, (
                method,
                path,
                status,
                data.get("error") if isinstance(data, dict) else "",
            )
        return (status, data) if want is None else data

    def api(self, path, token="", data=None, nonce="", want=200, **options):
        return self.send(self.envelope(path, token, data, nonce, **options), want)

    def email(self, purpose, credentials):
        reply = self.api("/auth/challenge", data={**credentials, "purpose": purpose})
        letter = (self.f.path / "mailbox" / (reply["challenge"] + ".eml")).read_text()
        return dict(
            challenge=reply["challenge"],
            code=re.search(r"验证码 (\d{8})", letter).group(1),
        )
