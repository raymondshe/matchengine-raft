"""Helpers for ordinary, externally paid C2C orders in disposable ledgers."""

import re
import uuid
import hashlib
import struct
import zlib
from test_c2c_reviews import ReviewHelpers

RAILS = ("bank", "wechat", "alipay")


def order_proof(order):
    def chunk(tag, content):
        return (
            struct.pack(">I", len(content))
            + tag
            + content
            + struct.pack(">I", zlib.crc32(tag + content) & 0xFFFFFFFF)
        )

    pixels = hashlib.shake_256(order.encode()).digest(16 * 12 * 3)
    rows = b"".join(b"\0" + pixels[i : i + 48] for i in range(0, len(pixels), 48))
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", 16, 12, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )


def listing(f, maker, side, stock="50"):
    return f.cmd(
        maker,
        "ad",
        side=side,
        price="7",
        quantity=stock,
        minimum="0.1",
        maximum=stock,
        methods=list(RAILS),
        **({"payAccounts": {r: "isolated-statement-" + r for r in RAILS}} if side == "sell" else {}),
    )["id"]


def open_appeal(case, maker, peer, ad, side, rail="bank", quantity="2"):
    f = case.f
    order = f.cmd(
        peer,
        "p2p_order",
        ad=ad,
        quantity=quantity,
        channel=rail,
        **({"payment": "isolated seller receiving account"} if side == "buy" else {}),
    )["id"]
    f.cmd(
        maker if side == "buy" else peer,
        "p2p_step",
        id=order,
        step="paid",
        payerReference="TEST-" + uuid.uuid4().hex[:12],
    )
    review = f.cmd(
        maker,
        "p2p_step",
        id=order,
        step="dispute",
        issue="release_delay" if side == "buy" else "payment_missing",
        reason="对方未回应，请核验原单托管",
    )["review"]
    photo = ReviewHelpers.upload(case, maker, review, order_proof(order))["id"] if side == "buy" else None
    return order, review, photo


def body_for(f, maker, order, photo):
    offer = f.api("/c2c/orders/" + order + "/fast", maker)["offer"]
    assert offer and offer["terms"]["order"] == order, offer
    return dict(
        kind="c2c_fast_settle",
        id=order,
        terms=offer["terms"],
        confirmed=True,
        **({"evidence": photo, "shareProof": True} if photo else {}),
    )


def authorize(f, maker, body, nonce, device=None):
    r = f.api("/c2c/fast/challenge", maker, body, nonce, device=device)
    letter = (f.path / "mailbox" / (r["challenge"] + ".eml")).read_text()
    assert body["id"] in letter and body["terms"]["quantity"] + " USDT" in letter
    return {"challenge": r["challenge"], "code": re.search(r"验证码 (\d{8})", letter)[1]}


def settle(f, maker, order, photo):
    body = body_for(f, maker, order, photo)
    nonce = uuid.uuid4().hex
    out = f.api("/command", maker, {**body, "verification": authorize(f, maker, body, nonce)}, nonce)
    assert f.api("/command", maker, body, nonce) == out
    return out["fastGuarantee"]
