"""Customer-side address-book requests against a disposable test server and local mailbox."""

import re
import uuid

BASE = "/withdrawals/address-book"


def operation():
    return uuid.uuid4().hex


def entry(address, *, network="ERC20", asset="USDT", label="冷钱包", listed=True):
    return dict(
        network=network, asset=asset, address=address, label=label, listed=listed
    )


def settings(revision, enabled, hours=0):
    return dict(action="settings", revision=revision, enabled=enabled, lockHours=hours)


def proof(f, token, terms, nonce, device=None):
    result = f.api(BASE + "/challenge", token, terms, nonce, device=device)
    mail = (f.path / "mailbox" / (result["challenge"] + ".eml")).read_text()
    assert nonce in mail and "提币地址" in mail
    return dict(
        challenge=result["challenge"], code=re.search(r"验证码 (\d{8})", mail)[1]
    )


def change(f, token, terms, nonce=None, device=None):
    n = nonce or operation()
    auth = proof(f, token, terms, n, device)
    r = f.api(BASE + "/confirm", token, dict(terms=terms, **auth), n, device=device)
    assert f.api(BASE + "/receipt", token, terms, n, device=device)["item"] == r
    return r
