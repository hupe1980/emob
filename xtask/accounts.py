"""Hand the demo's closed months to konto and compare konto's bills with emob, to the cent.

`just accounts` runs it once konto is up (deploy/konto/). It starts `cargo xtask demo`
with konto as its account system, lets a clerk of konto review and confirm each
account's bill on konto's test clock, and holds the documents billd sent to the
umbrella's contracts. Development only: the tokens and keys are in konto.env.
"""

import argparse
import base64
import datetime
import hashlib
import hmac
import json
import os
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CLERK = "dev-konto-clerk-0123456789"
PRODUCER = "dev-konto-producer-0123456789"
SIGNING = "whsec_ZGV2LWVtb2ItaGFuZG92ZXItc2VjcmV0LTAxMjM0NTY3ODk="
ACCOUNTS = ("PAYER-PRIVATE", "PAYER-FLEET")
# The demo plays a morning and closes two months.
PATIENCE = 300
FORWARDED = ("Authorization", "Content-Type", "Idempotency-Key")


def signature(key, identity, timestamp, body):
    signed = f"{identity}.{timestamp}.".encode() + body
    secret = base64.b64decode(key.removeprefix("whsec_"))
    return "v1," + base64.b64encode(hmac.new(secret, signed, hashlib.sha256).digest()).decode()


class Relay(BaseHTTPRequestHandler):
    """billd's requests, kept and passed to konto unchanged.

    The demo's clock is simulated and konto judges a signature on real time, so
    a batch's signature is checked here and made again at the real instant.
    """

    konto = ""
    sent = []

    def log_message(self, *_):
        pass

    def pass_on(self):
        body = self.rfile.read(int(self.headers.get("Content-Length") or 0))
        headers = {name: self.headers[name] for name in FORWARDED if self.headers[name]}
        identity = self.headers["webhook-id"]
        if identity:
            stamp = self.headers["webhook-timestamp"]
            made = signature(SIGNING, identity, stamp, body)
            if not hmac.compare_digest(made, self.headers["webhook-signature"] or ""):
                self.send_error(401, "billd's signature does not verify")
                return
            now = str(int(time.time()))
            headers.update(
                {
                    "webhook-id": identity,
                    "webhook-timestamp": now,
                    "webhook-signature": signature(SIGNING, identity, now, body),
                }
            )
        request = urllib.request.Request(
            self.konto + self.path, data=body or None, headers=headers, method=self.command
        )
        try:
            answer = urllib.request.urlopen(request, timeout=30)
        except urllib.error.HTTPError as refusal:
            answer = refusal
        with answer:
            content = answer.read()
            self.sent.append((self.command, self.path, body, answer.status, content))
            self.send_response(answer.status)
            for name in ("Content-Type", "Retry-After"):
                if answer.headers[name]:
                    self.send_header(name, answer.headers[name])
            self.send_header("Content-Length", str(len(content)))
            self.end_headers()
            self.wfile.write(content)

    do_GET = do_POST = pass_on


def call(url, token, method="GET", body=None, refusal_code=None):
    """The answer; None when the service refuses with `refusal_code`."""
    request = urllib.request.Request(
        url,
        method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {token}", "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            return json.loads(response.read() or b"null")
    except urllib.error.HTTPError as error:
        refusal = error.read().decode()
        if refusal_code and refusal_code in refusal:
            return None
        sys.exit(f"✗ {method} {url}: {error.code} {refusal[:400]}")
    except urllib.error.URLError as error:
        sys.exit(f"✗ {url}: {error.reason} (is konto up? just accounts starts it)")


def next_month(day):
    return (day + datetime.timedelta(days=32)).replace(day=1)


def links(path, demo):
    """What the demo wrote once its months were closed."""
    deadline = time.monotonic() + PATIENCE
    while not path.exists() or "fleet_period=" not in path.read_text():
        if demo.poll() is not None:
            sys.exit(f"✗ the demo ended early ({demo.returncode})")
        if time.monotonic() > deadline:
            sys.exit(f"✗ the demo closed no month within {PATIENCE} s")
        time.sleep(0.5)
    return dict(line.split("=", 1) for line in path.read_text().splitlines())


def accepted(billd, token):
    """billd's handovers once konto took every one; a refusal ends the run with its reason."""
    deadline = time.monotonic() + 120
    while True:
        items = call(f"{billd}/v1/billd/handovers", token)["items"]
        for item in items:
            if item["state"] == "refused":
                sys.exit(f"✗ konto refused {item['reference']}: {item['reason']}")
        months = [item for item in items if item["kind"] == "month"]
        if len(months) >= len(ACCOUNTS) and all(item["state"] == "accepted" for item in items):
            return items
        if time.monotonic() > deadline:
            waiting = [f"{i['reference']} {i['state']} {i.get('reason')}" for i in items]
            sys.exit(f"✗ not at konto after 120 s: {waiting}")
        time.sleep(1)


def bill(konto, account, period, issued):
    """konto's reviewed and confirmed bill of `account` for the month `period`."""
    start = datetime.date.fromisoformat(period + "-01")
    ask = {
        "series": f"R-{issued.year}",
        "period": {"start": start.isoformat(), "end": next_month(start).isoformat()},
        "charges_end": next_month(start).isoformat(),
        "issue_date": issued.isoformat(),
        "due_date": (issued + datetime.timedelta(days=14)).isoformat(),
    }
    base = f"{konto}/v1/accounts/{account}/bills"
    review = call(f"{base}/review", CLERK, "POST", ask)
    call(f"{base}/confirm", CLERK, "POST", {**ask, **{k: review[k] for k in ("number", "review")}})
    return review["number"], Decimal(review["bill"]["computed"]["gross_total"])


def against_the_contracts(umbrella, scratch):
    """The umbrella's own check on a holder, a section and a line as billd sent them."""
    holder = next(body for _, path, body, *_ in Relay.sent if path.endswith("/holder"))
    events = [
        e for _, path, body, *_ in Relay.sent if path == "/v1/events" for e in json.loads(body)
    ]
    captured = {"account-holder@1": json.loads(holder)}
    for profile, urn in (
        ("bill-section@1", "bill-section:1"),
        ("rated-charge@1", "rated-charge:1"),
    ):
        captured[profile] = next(e["data"] for e in events if e["dataschema"].endswith(urn))
    if not (umbrella / "contracts/check.py").exists() or not shutil.which("uv"):
        print(f"⚠ contracts not checked: needs uv and {umbrella}/contracts/check.py")
        return
    for profile, document in captured.items():
        file = scratch / (profile.split("@")[0] + ".json")
        file.write_text(json.dumps(document))
        done = subprocess.run(
            ["uv", "run", "contracts/check.py", profile, str(file)],
            cwd=umbrella,
            capture_output=True,
            text=True,
        )
        if done.returncode != 0:
            sys.exit(f"✗ {profile}: {done.stdout}{done.stderr}")
    print(f"📜 a holder, a section and a line pass {umbrella.name}'s contracts/check.py")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--konto", default=f"http://127.0.0.1:{os.environ.get('EMOB_KONTO_PORT', '9592')}"
    )
    parser.add_argument("--listen", default="127.0.0.1:9591", help="where billd reaches the relay")
    parser.add_argument("--umbrella", type=Path, default=ROOT.parent / "open-utility-stack")
    options = parser.parse_args()

    # The demo starts now and closes its months on the first of the next one.
    closed = next_month(datetime.datetime.now(datetime.UTC).date())
    issued = closed + datetime.timedelta(days=1)
    call(f"{options.konto}/api/v1/dev/clock", CLERK, "PUT", {"now": f"{issued}T06:00:00Z"})

    host, port = options.listen.rsplit(":", 1)
    Relay.konto = options.konto
    relay = ThreadingHTTPServer((host, int(port)), Relay)
    threading.Thread(target=relay.serve_forever, daemon=True).start()

    with tempfile.TemporaryDirectory() as scratch:
        scratch = Path(scratch)
        demo = subprocess.Popen(
            [ROOT / "target/debug/xtask", "demo", "--speed", "max"]
            + ["--account-system", options.listen, "--links", str(scratch / "links")],
            cwd=ROOT,
            env={
                **os.environ,
                "EMOB_KONTO_SIGNING_SECRET": SIGNING,
                "EMOB_KONTO_PRODUCER_TOKEN": PRODUCER,
            },
            stdout=subprocess.DEVNULL,
        )
        try:
            found = links(scratch / "links", demo)
            billd, token = found["billd"], found["token"]
            accepted(billd, token)
            periods = dict(zip(ACCOUNTS, (found["retail_period"], found["fleet_period"]), strict=True))
            for account, period in periods.items():
                month = {"account": account, "period": period}
                payable = Decimal(
                    call(f"{billd}/v1/billd/retail/lookup", token, "POST", month)["payable"]
                )
                number, gross = bill(options.konto, account, period, issued)
                if gross != payable:
                    sys.exit(f"✗ {account} {period}: konto bills {gross}, emob closed {payable}")
                print(
                    f"🧾 {account} {period}: konto's {number} is emob's {payable} EUR, to the cent"
                )
            against_the_contracts(options.umbrella, scratch)
        finally:
            demo.send_signal(signal.SIGINT)
            demo.wait(timeout=30)


if __name__ == "__main__":
    main()
