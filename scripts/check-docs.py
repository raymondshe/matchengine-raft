#!/usr/bin/env python3
"""Fail when documentation drifts from generated code facts.

#21 documentation-synchronization gate:
  * CRD totals/kind counts are derived from `k8s_control_plane/deploy/crds.yaml`
    and must match the English/Chinese READMEs, AGENTS.md and the control-plane
    docs;
  * engine/spot/perp/options wire and snapshot versions are derived from their
    code constants and must match the version badges and API/plan docs;
  * every BFF route declared with an Actix method attribute must appear in
    `docs/API_REFERENCE.md` (a small non-product allowlist is explicit).

This catches the class of drift recorded in TODO #21 without regenerating whole
documents: counts, versions and route tables. Run locally with:

    python3 scripts/check-docs.py
"""

from __future__ import annotations

import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

NUMBER_WORDS = {
    0: "zero",
    1: "one",
    2: "two",
    3: "three",
    4: "four",
    5: "five",
    6: "six",
    7: "seven",
    8: "eight",
    9: "nine",
    10: "ten",
    11: "eleven",
    12: "twelve",
    13: "thirteen",
    14: "fourteen",
    15: "fifteen",
    16: "sixteen",
    17: "seventeen",
    18: "eighteen",
    19: "nineteen",
    20: "twenty",
}

CHINESE_NUMBERS = {
    10: "十",
    11: "十一",
    12: "十二",
    13: "十三",
    14: "十四",
    15: "十五",
    16: "十六",
    17: "十七",
    18: "十八",
    19: "十九",
    20: "二十",
}

# Routes that are infrastructure/UI rather than the browser/partner product API.
ROUTE_ALLOWLIST = {
    "/",
    "/demo",
    "/demo/",
    "/demo/app.css",
    "/demo/app.js",
    "/health",
    "/ready",
    "/ws/{}",
}

failures: list[str] = []


def read(rel: str) -> str:
    return (ROOT / rel).read_text()


def require(text: str, needle: str, where: str) -> None:
    if needle not in text:
        failures.append(f"{where}: missing generated fact `{needle}`")


def number_word(value: int) -> str:
    if value not in NUMBER_WORDS:
        raise SystemExit(f"check-docs: extend NUMBER_WORDS for {value}")
    return NUMBER_WORDS[value]


def chinese_number(value: int) -> str:
    if value not in CHINESE_NUMBERS:
        raise SystemExit(f"check-docs: extend CHINESE_NUMBERS for {value}")
    return CHINESE_NUMBERS[value]


def crd_kinds() -> list[str]:
    text = read("k8s_control_plane/deploy/crds.yaml")
    docs = [doc for doc in text.split("\n---") if "kind: CustomResourceDefinition" in doc]
    kinds: list[str] = []
    for doc in docs:
        names = re.findall(r"^\s*kind:\s+(\w+)\s*$", doc, re.M)
        if len(names) < 2:
            raise SystemExit("check-docs: cannot parse CRD kind")
        kinds.append(names[-1])
    return kinds


def constant(rel: str, pattern: str) -> int:
    match = re.search(pattern, read(rel), re.M)
    if not match:
        raise SystemExit(f"check-docs: cannot find {pattern} in {rel}")
    return int(match.group(1))


def check_crds() -> None:
    kinds = crd_kinds()
    total = len(kinds)
    auxiliary = {"MarketDataRegistration"}
    control = total - len(auxiliary)
    desired = control - 1  # LiveContract is the operator-written read model.

    en_total = number_word(total).capitalize()
    en_control = number_word(control)
    en_desired = number_word(desired)
    cn_total = chinese_number(total)
    cn_control = chinese_number(control)
    cn_desired = chinese_number(desired)

    readme = read("README.md")
    require(readme, f"{en_total} `matching.io/v1` CRDs", "README.md")
    require(readme, f"{en_control} control-plane kinds", "README.md")
    require(readme, f"{en_desired} desired-state kinds", "README.md")

    readme_cn = read("README_CN.md")
    require(readme_cn, f"{cn_total}个 `matching.io/v1` CRD", "README_CN.md")
    require(readme_cn, f"{cn_control}个控制平面类型", "README_CN.md")
    require(readme_cn, f"{cn_desired}个期望状态类型", "README_CN.md")

    agents = read("AGENTS.md")
    require(agents, f"{en_control} control-plane CRDs", "AGENTS.md")

    control_plane = read("docs/KUBERNETES_CONTROL_PLANE.md")
    require(control_plane, f"{en_control} control-plane kinds", "docs/KUBERNETES_CONTROL_PLANE.md")
    require(control_plane, f"{en_total.lower()} CRD manifests", "docs/KUBERNETES_CONTROL_PLANE.md")
    for kind in kinds:
        require(control_plane, kind, "docs/KUBERNETES_CONTROL_PLANE.md")

    operator_doc = read("k8s_control_plane/README.md")
    require(operator_doc, f"{en_control} control-plane CRDs", "k8s_control_plane/README.md")

    runbook = read("docs/RUNBOOK.md")
    require(runbook, f"{en_total.lower()} `matching.io` CRDs", "docs/RUNBOOK.md")
    runbook_cn = read("docs/zh-CN/RUNBOOK.md")
    require(runbook_cn, f"{cn_total}个 `matching.io` CRD", "docs/zh-CN/RUNBOOK.md")


def check_versions() -> None:
    engine_wire = constant("match_engine/src/market_data/wire.rs", r"pub const VERSION: u8 = (\d+);")
    engine_snapshot = constant(
        "match_engine/src/store/state_machine.rs",
        r"pub const SNAPSHOT_VERSION: u32 = (\d+);",
    )
    ledger_wire = constant("ledger/src/wire.rs", r"pub const WIRE_VERSION: u8 = (\d+);")
    ledger_snapshot = constant(
        "ledger/src/store/state_machine.rs",
        r"const SNAPSHOT_VERSION: u32 = (\d+);",
    )
    perp_wire = constant("perp_ledger/src/wire.rs", r"pub const WIRE_VERSION: u8 = (\d+);")
    perp_snapshot = constant(
        "perp_ledger/src/store/state_machine.rs",
        r"const SNAPSHOT_VERSION: u32 = (\d+);",
    )
    options_wire = constant("options_ledger/src/wire.rs", r"pub const WIRE_VERSION: u8 = (\d+);")
    options_snapshot = constant(
        "options_ledger/src/store/state_machine.rs",
        r"const SNAPSHOT_VERSION: u32 = (\d+);",
    )
    delivery_wire = constant("delivery_ledger/src/wire.rs", r"pub const WIRE_VERSION: u8 = (\d+);")
    delivery_snapshot = constant(
        "delivery_ledger/src/store/state_machine.rs",
        r"const SNAPSHOT_VERSION: u32 = (\d+);",
    )

    api = read("docs/API.md")
    require(api, f"Snapshot v{engine_snapshot}/wire v{engine_wire}", "docs/API.md")

    plan = read("docs/MARKET_DATA_PLAN.md")
    require(plan, f"wire v{engine_wire} encoder + reference decoder", "docs/MARKET_DATA_PLAN.md")

    ledger_doc = read("ledger/README.md")
    require(ledger_doc, f"wire **v{ledger_wire}**", "ledger/README.md")
    require(ledger_doc, f"snapshot **v{ledger_snapshot}**", "ledger/README.md")

    perp_doc = read("perp_ledger/README.md")
    require(perp_doc, f"Wire schema v{perp_wire} / snapshot v{perp_snapshot}", "perp_ledger/README.md")

    options_doc = read("options_ledger/README.md")
    require(options_doc, f"Wire v{options_wire} / snapshot v{options_snapshot}", "options_ledger/README.md")

    delivery_doc = read("delivery_ledger/README.md")
    require(delivery_doc, f"Wire v{delivery_wire} / snapshot v{delivery_snapshot}", "delivery_ledger/README.md")

    # Paired EN/CN badges are easy to forget when only one release train moves.
    require(readme_badge("README.md", "badge/snapshot"), f"v{engine_snapshot}", "README.md badge")
    require(
        readme_badge("README.md", "badge/marketdata%20wire"),
        f"v{engine_wire}",
        "README.md badge",
    )
    require(
        readme_badge("README.md", "badge/spot%20ledger%20wire"),
        f"v{ledger_wire}",
        "README.md badge",
    )
    require(
        readme_badge("README.md", "badge/perp%20wire%2Fsnapshot"),
        f"v{perp_wire}",
        "README.md badge",
    )
    require(
        readme_badge("README.md", "badge/options%20wire%2Fsnapshot"),
        f"v{options_wire}",
        "README.md badge",
    )
    require(
        readme_badge("README.md", "badge/delivery%20wire%2Fsnapshot"),
        f"v{delivery_wire}",
        "README.md badge",
    )

    require(
        readme_badge("README_CN.md", "badge/%E5%BF%AB%E7%85%A7"),
        f"v{engine_snapshot}",
        "README_CN.md badge",
    )
    require(
        readme_badge("README_CN.md", "badge/%E8%A1%8C%E6%83%85%20wire"),
        f"v{engine_wire}",
        "README_CN.md badge",
    )
    require(
        readme_badge("README_CN.md", "badge/%E7%8E%B0%E8%B4%A7%E8%B4%A6%E6%9C%AC%20wire"),
        f"v{ledger_wire}",
        "README_CN.md badge",
    )
    require(
        readme_badge("README_CN.md", "badge/%E6%B0%B8%E7%BB%AD%20wire%2Fsnapshot"),
        f"v{perp_wire}",
        "README_CN.md badge",
    )
    require(
        readme_badge("README_CN.md", "badge/%E6%9C%9F%E6%9D%83%20wire%2Fsnapshot"),
        f"v{options_wire}",
        "README_CN.md badge",
    )
    require(
        readme_badge("README_CN.md", "badge/%E4%BA%A4%E5%89%B2%20wire%2Fsnapshot"),
        f"v{delivery_wire}",
        "README_CN.md badge",
    )


def readme_badge(rel: str, prefix: str) -> str:
    match = re.search(re.escape(prefix) + r"-v(\d+)-", read(rel))
    return f"v{match.group(1)}" if match else ""


def normalize_path(path: str) -> str:
    return re.sub(r"\{[^}]+\}", "{}", path)


def check_routes() -> None:
    doc = read("docs/API_REFERENCE.md")
    normalized_doc = normalize_path(doc)
    api_section = doc.split("### 5.2", 1)
    if len(api_section) != 2:
        failures.append("docs/API_REFERENCE.md: missing `### 5.2` Binance-compatible section")
        eapi_section = ""
    else:
        eapi_section = api_section[1].split("\n---", 1)[0]

    routes: dict[str, str] = {}
    for path in (ROOT / "order_system" / "src").rglob("*.rs"):
        text = path.read_text()
        for match in re.finditer(r'#\[(?:get|post|put|delete|patch)\("([^"]+)"\)\]', text):
            routes.setdefault(normalize_path(match.group(1)), str(path.relative_to(ROOT)))

    for route, source in sorted(routes.items()):
        if route in ROUTE_ALLOWLIST:
            continue
        if route.startswith("/eapi/v1/"):
            tail = route.removeprefix("/eapi/v1/")
            if not re.search(rf"\b{re.escape(tail)}\b", eapi_section):
                failures.append(f"docs/API_REFERENCE.md: missing `/eapi/v1/{tail}` ({source})")
            continue
        candidates = [route]
        if route.startswith("/demo/api/"):
            tail = route.removeprefix("/demo/api")
            candidates.extend([tail, f"/api/v1{tail}"])
        elif route.startswith("/api/v1/"):
            tail = route.removeprefix("/api/v1")
            candidates.extend([tail, f"/demo/api{tail}"])
        if not any(candidate in normalized_doc for candidate in candidates):
            failures.append(f"docs/API_REFERENCE.md: missing `{route}` ({source})")


def main() -> int:
    check_crds()
    check_versions()
    check_routes()
    if failures:
        for failure in failures:
            print(f"error: {failure}")
        print(f"check-docs: {len(failures)} documentation drift failure(s)")
        return 1
    print("check-docs: documentation matches generated counts, versions and routes")
    return 0


if __name__ == "__main__":
    sys.exit(main())
