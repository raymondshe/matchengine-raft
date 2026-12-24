"""Enroll distinct takers through the ordinary application before measuring trading throughput."""

from time import sleep, time


def enroll(case, count, label):
    accounts = []
    for i in range(count):
        while True:
            quota = case.f.api("/staff/auth/request-limits", case.admin)
            if not any(
                r["exhausted"]
                for r in quota["items"]
                if r["scope"] in ("signup_source", "email_source")
            ):
                break
            wait = max(0.05, quota["endMs"] / 1000 - time() + 0.05)
            print(
                f"Enrolled {i}/{count} {label} accounts; next registration window in {wait:.1f}s",
                flush=True,
            )
            sleep(wait)
        accounts.append(case.user(label + "-" + str(i)))
    return accounts
