"""Run the external client against a private instance of the example estate."""

from __future__ import annotations

import json
import os
import re
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from contextlib import ExitStack
from datetime import UTC, datetime, timedelta
from pathlib import Path

from emobtest import Inbox, recover_event

ROOT = Path(__file__).resolve().parents[2]
PORTS = {
    "csmsd": 9001,
    "agentd": 9580,
    "tariffd": 9581,
    "poid": 9582,
    "roamd": 9583,
    "billd": 9584,
    "empd": 9585,
    "sited": 9586,
    "deskd": 9587,
    "portald": 9589,
    "account_system": 9591,
    "idp": 9592,
    "ocpp": 9000,
}
# Not daemons of the estate: csmsd's OCPP listener, the account system's receiver
# and the identity provider the customers sign in at.
BESIDE = ("ocpp", "account_system", "idp")


# Each daemon's operations listener, reserved beside its public one: the
# default (public port plus 100) is refused past 65435.
OPS: dict[str, str] = {}


def ops(host: str) -> str:
    """The operations listener of the daemon serving `host`."""
    return OPS[host]


def start(name, work, env, business_time=None):
    binary = ROOT / "target/debug"
    command = [binary / name]
    if business_time is not None:
        command = [binary / "examples/retail_fixture_clock", name, business_time.isoformat()]
    with (work / f"{name}.log").open("a") as output:
        return subprocess.Popen(command, env=env, stdout=output, stderr=output)


def stop(child):
    try:
        child.wait(timeout=5)
    except subprocess.TimeoutExpired:
        child.kill()
        child.wait()


def _log_tail(work, name, lines=30):
    log = work / f"{name}.log"
    if not log.exists():
        return ""
    return f"\n--- {name}.log ---\n" + "\n".join(log.read_text().splitlines()[-lines:])


def _probe(host):
    """What the readiness probe answers: the status and body, or why not."""
    url = f"http://{ops(host)}/readyz"
    try:
        with urllib.request.urlopen(url, timeout=1) as response:
            return f"{url} {response.status}"
    except urllib.error.HTTPError as error:
        with error:
            return f"{url} {error.code} {error.read().decode(errors='replace')[:200]}"
    except OSError as error:
        return f"{url} {error}"


def wait_ready(children, hosts, work):
    """Every daemon answers /readyz, or the error carries the log of the one
    that did not: the work directory is gone once this raises."""
    pending = set(children)
    deadline = time.monotonic() + 40
    while pending:
        for name, child in children.items():
            if child.poll() is not None:
                raise RuntimeError(
                    f"{name} exited during startup ({child.returncode})" + _log_tail(work, name)
                )
            if name not in pending:
                continue
            try:
                with urllib.request.urlopen(f"http://{ops(hosts[name])}/readyz", timeout=1):
                    pending.remove(name)
            except (OSError, urllib.error.URLError):
                pass
        if pending and time.monotonic() >= deadline:
            raise RuntimeError(
                f"Timed out waiting for {', '.join(sorted(pending))}"
                + "".join(
                    f"\n{name}: {_probe(hosts[name])}" + _log_tail(work, name)
                    for name in sorted(pending)
                )
            )
        if pending:
            time.sleep(0.1)


def run() -> int:
    with tempfile.TemporaryDirectory() as scratch, ExitStack() as sockets:
        work = Path(scratch)
        journals = work / "journals"
        journals.mkdir()
        hosts = {}
        reserved = {}
        for name in PORTS:
            sock = sockets.enter_context(socket.socket())
            sock.bind(("127.0.0.1", 0))
            hosts[name] = f"127.0.0.1:{sock.getsockname()[1]}"
            reserved[name] = sock
            if name not in BESIDE:
                probe = sockets.enter_context(socket.socket())
                probe.bind(("127.0.0.1", 0))
                OPS[hosts[name]] = f"127.0.0.1:{probe.getsockname()[1]}"
                reserved[f"{name}-ops"] = probe

        template = (ROOT / "deploy/estate.example.toml").read_text()
        addresses = {str(port): hosts[name] for name, port in PORTS.items()}
        config = re.sub(r"127\.0\.0\.1:(\d+)", lambda m: addresses[m[1]], template)
        estate = work / "estate.toml"
        # Exercise a nonzero recurring charge without changing the walkthrough's tariff.
        config = config.replace('monthly = "0"', 'monthly = "5.95"')
        config += '\n[[card_stock]]\ncode = "STOCK-PRIVATE"\nuid = "04AB0000000007"\n'
        config += """
[[operators]]
name = "privacy officer"
token_env = "EMOB_PRIVACY_TOKEN"
privacy = true

[[operators]]
name = "finance clerk"
token_env = "EMOB_FINANCE_TOKEN"
finance = true

[[operators]]
name = "case finance reviewer"
token_env = "EMOB_CASE_FINANCE_TOKEN"
finance = true
write = true
"""
        # A CPO partner for `emobtest ocpi cpo`: it may register as NL*TNM.
        config += """
[[partners]]
party = "NL*TNM"
roles = ["cpo"]
token_a_env = "EMOB_PARTNER_NL_TNM_TOKEN_A"
[partners.billing]
name = "TNM Charging B.V."
street = "Kade 1"
post_code = "1011AA"
city = "Amsterdam"
country = "NL"
vat_id = "NL123456789B01"

# A CPO partner whose point emob's drivers charge at under an emob offer (spec 043):
# `ocpi.Cpo` authorises the card there and pushes the CDR, signed by the
# estate's SIM-METER-00002, which the partner's prices pass through.
[[partners]]
party = "DE*PRT"
roles = ["cpo"]
token_a_env = "EMOB_PARTNER_DE_PRT_TOKEN_A"
signed_data = true
[partners.billing]
name = "PRT Laden GmbH"
street = "Ring 2"
post_code = "80331"
city = "München"
country = "DE"
vat_id = "DE222333444"

[[external_points]]
evse = "DE*PRT*E00001"
operator = "DE*PRT"
uid = "PRT-EVSE-1"
tariff = "prt-adhoc"
[external_points.location]
id = "PRT-1"
name = "Partner Hub"
street = "Ring"
house_number = "2"
postal_code = "80331"
city = "München"
country = "DE"
latitude = "48.137"
longitude = "11.575"
time_zone = "Europe/Berlin"

[[tariffs]]
id = "prt-adhoc"
currency = "EUR"
time_zone = "Europe/Berlin"
energy = "0.357"
vat = "19"

# The worked fixture of spec 043: 10 kWh at the partner's 0.357 is its 3.57
# claim; with this plan's 0.119 the driver pays 4.76.
[[public_plans]]
provider = "DE*MSP"
code = "partner"
name = "MSP Partner"
uniform_public_terms = true
points = ["DE*PRT*E00001"]

[[public_plans.schedules]]
version = "v1"
from = "2020-01-01T00:00:00Z"
currency = "EUR"
vat = "19"
energy = "0.119"
session = "0"
roaming = "0"
monthly = "0"

[[retail_accounts]]
id = "PAYER-ROAM"
kind = "private"
name = "Robin Roaming"
street = "Beispielweg 6"
post_code = "10115"
city = "Berlin"
country = "DE"

[[card_stock]]
code = "STOCK-ROAM"
uid = "04AB0000000008"

# An eMSP partner for `emobtest ocpi emsp`: its drivers charge at emob's stations.
[[partners]]
party = "DE*EMT"
token_a_env = "EMOB_PARTNER_DE_EMT_TOKEN_A"
[partners.billing]
name = "EMT Mobility GmbH"
street = "Ringstraße 2"
post_code = "80331"
city = "München"
country = "DE"
vat_id = "DE123456789"

# Two more eMSP partners, which hold one card uid between them (spec 064).
[[partners]]
party = "NL*FLX"
token_a_env = "EMOB_PARTNER_NL_FLX_TOKEN_A"
[partners.billing]
name = "Flex Laden B.V."
street = "Kade 2"
post_code = "1011AA"
city = "Amsterdam"
country = "NL"
vat_id = "NL987654321B01"

[[partners]]
party = "BE*FLX"
token_a_env = "EMOB_PARTNER_BE_FLX_TOKEN_A"
[partners.billing]
name = "Flex Laden BV"
street = "Kaai 3"
post_code = "2000"
city = "Antwerpen"
country = "BE"
vat_id = "BE0123456749"
"""
        # An agent at csmsd's gate, with the example manifest. The key is RFC 8032's
        # first test vector: public, and good for nothing but this run.
        (work / "support.key").write_text(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60"
        )
        shutil.copy(ROOT / "deploy/agents/support.yaml", work / "support.yaml")
        config = config.replace("[csms]\n", '[csms]\nagent_store = "agents.redb"\n', 1)
        config += """
[[agents]]
name = "support"
party = "DE*ABC"
token_env = "EMOB_AGENT_SUPPORT_TOKEN"
key_file = "support.key"
public_key = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
manifest = "support.yaml"
"""
        # The customers sign in at `cargo xtask idp`, the portal's local provider.
        issuer = f"http://{hosts['idp']}"
        config = config.replace('"https://id.example/realms/kunden"', f'"{issuer}"', 1)
        inbox = sockets.enter_context(Inbox())
        cdr_type = "de.emob.cdr.issued"
        subscriber = "recovery-probe"
        config += f'''
[[subscribers]]
name = "{subscriber}"
url = "{inbox.url}"
secret_env = "EMOB_TEST_SUBSCRIBER_SECRET"
types = ["{cdr_type}"]
'''
        estate.write_text(config.replace("../target/dev-tls/", str(ROOT / "target/dev-tls") + "/"))
        env = dict(
            os.environ,
            EMOB_TEST_ISSUER=issuer,
            EMOB_ESTATE=str(estate),
            EMOB_TEST_SUBSCRIBER_SECRET=inbox.secret,
            EMOB_TEST_AGREEMENT=str(work / "agreement-reference"),
            EMOB_TEST_INVOICE=str(work / "retail-result.json"),
            EMOB_TEST_ROAMED=str(work / "roamed.json"),
            EMOB_JOURNAL_DIR=str(journals),
            EMPD_CUSTODY_DIR=str(work / "custody"),
            EMOB_PRIVACY_TOKEN=secrets.token_hex(32),
            EMOB_AGENT_SUPPORT_TOKEN=secrets.token_hex(32),
            SITED_FAILSAFE_KW="11",
            EMOB_CSMSD=f"http://{hosts['csmsd']}",
            EMOB_FINANCE_TOKEN=secrets.token_hex(32),
            EMOB_CASE_FINANCE_TOKEN=secrets.token_hex(32),
            EMOB_ACCOUNT_SYSTEM=f"http://{hosts['account_system']}",
            EMOB_PORTALD=f"http://{hosts['portald']}",
            EMOB_EMPD=f"http://{hosts['empd']}",
            EMOB_BILLD=f"http://{hosts['billd']}",
            EMOB_ROAMD=f"http://{hosts['roamd']}",
            EMOB_PARTNER_NL_TNM_TOKEN_A=secrets.token_urlsafe(24),
            EMOB_PARTNER_DE_EMT_TOKEN_A=secrets.token_urlsafe(24),
            EMOB_PARTNER_NL_FLX_TOKEN_A=secrets.token_urlsafe(24),
            EMOB_PARTNER_BE_FLX_TOKEN_A=secrets.token_urlsafe(24),
            EMOB_PARTNER_DE_PRT_TOKEN_A=secrets.token_urlsafe(24),
            EMOB_TARIFFD=f"http://{hosts['tariffd']}",
            EMOB_DESKD=f"http://{hosts['deskd']}",
            CSMSD_BIND=hosts["ocpp"],
        )
        children: dict[str, subprocess.Popen] = {}
        receiver = None
        provider = None
        month_start = datetime.now(UTC).replace(day=1, hour=0, minute=0, second=0, microsecond=0)
        # Use the previous complete month even when the suite runs across midnight on the first.
        month_start = (month_start - timedelta(days=1)).replace(day=1)
        env["EMOB_TEST_USAGE_START"] = month_start.replace(day=15, hour=10).isoformat()
        enrolled_at = month_start - timedelta(days=10)
        closed_at = (month_start + timedelta(days=32)).replace(day=1) + timedelta(days=1)
        use_at = closed_at.replace(day=15, hour=10)
        case_at = (use_at + timedelta(days=32)).replace(day=2)
        try:
            # The provider dates its tokens from the latest instant an owner is started at:
            # empd checks their expiry on its fixture clock, the portal on the real one.
            reserved["idp"].close()
            provider = subprocess.Popen(
                [
                    ROOT / "target/debug/xtask",
                    "idp",
                    "--listen",
                    hosts["idp"],
                    "--clock",
                    case_at.isoformat(),
                ],
                env=env,
                stdout=subprocess.PIPE,
                text=True,
            )
            for line in provider.stdout:
                # Its last line, once it listens.
                if line.startswith("EMOB_PORTAL_CLIENT_SECRET="):
                    env["EMOB_PORTAL_CLIENT_SECRET"] = line.strip().split("=", 1)[1]
                    break
            else:
                raise RuntimeError("cargo xtask idp did not start: build xtask with local-idp")
            # What billd hands its closed months to: `cargo xtask account-system`,
            # which refuses what konto refuses and lists what it took.
            reserved["account_system"].close()
            with (work / "account_system.log").open("a") as output:
                receiver = subprocess.Popen(
                    [
                        ROOT / "target/debug/xtask",
                        "account-system",
                        "--listen",
                        hosts["account_system"],
                    ],
                    env=env,
                    stdout=output,
                    stderr=output,
                )
            for name in PORTS:
                if name in BESIDE:
                    continue
                reserved[name].close()
                reserved[f"{name}-ops"].close()
                if name == "csmsd":
                    reserved["ocpp"].close()
                env[f"{name.upper()}_HTTP_BIND"] = hosts[name]
                env[f"{name.upper()}_OPS_BIND"] = OPS[hosts[name]]
                children[name] = start(name, work, env, enrolled_at if name == "empd" else None)
            wait_ready(children, hosts, work)
            suite = "tests/test_against_emob.py"
            replay = [
                suite + "::test_named_card_actions_survive_provider_restart",
                suite + "::test_native_agreement_survives_restart_and_offer_withdrawal",
            ]

            closing = suite + "::test_close_the_fleet_billing_month"
            roamed = suite + "::test_close_the_month_with_the_roamed_line"
            reopening = suite + "::test_reopen_the_closed_fleet_month"
            handover = "tests/test_handover.py"

            lifecycle = suite + "::test_replace_and_end_one_fleet_agreement"
            retired = suite + "::test_retired_fleet_credentials_stay_retired"

            def restart(name, business_time=None):
                children[name].terminate()
                stop(children[name])
                children[name] = start(name, work, env, business_time)
                wait_ready({name: children[name]}, hosts, work)

            def run_tests(phase, *targets):
                return subprocess.call(
                    [
                        sys.executable,
                        "-m",
                        "pytest",
                        "-q",
                        *targets,
                        "--emob-ocpp",
                        f"wss://{hosts['ocpp']}/ocpp",
                        "--emob-ca",
                        str(ROOT / "target/dev-tls/ca.pem"),
                    ],
                    cwd=ROOT / "tools/emobtest",
                    env={**env, "EMOB_TEST_ESTATE": phase},
                )

            only = os.environ.get("EMOB_E2E_ONLY")
            if only:
                # One test against the whole estate, for iterating on it:
                # `EMOB_E2E_ONLY=emsp_partner just e2e` (a pytest -k expression).
                return run_tests("private", suite, "-k", only)
            status = run_tests(
                "private",
                suite,
                *(
                    f"--deselect={test}"
                    for test in [*replay, closing, roamed, reopening, lifecycle, retired]
                ),
            )
            if status == 0:
                # The external inbox accepted the push from a real OCPP settlement.
                # Hold recovery to precisely those bytes on both sides of a cold start.
                original = inbox.expect(cdr_type, within=15)

                def verify_recovery():
                    recovered = recover_event(
                        env["EMOB_CSMSD"], subscriber, cdr_type, original.id, secret=inbox.secret
                    )
                    if recovered != original.raw:
                        raise RuntimeError(
                            "Recovered CDR differs from the signed original delivery"
                        )

                verify_recovery()
                restart("csmsd")
                verify_recovery()
                print(
                    "CDR recovery matched the signed subscriber delivery before and after restart."
                )
                restart("empd")
                status = run_tests("replayed", *replay)
            if status == 0:
                restart("billd", closed_at)
                status = run_tests(
                    "closed",
                    closing,
                    roamed,
                    handover + "::test_closed_months_reach_the_account_system",
                )
            if status == 0:
                restart("billd", closed_at)
                status = run_tests("reopened", reopening)
            if status == 0:
                # End the first fleet agreement on a month boundary. The other
                # agreement then has a complete next month for the offset exercise.
                restart("empd", closed_at.replace(day=1))
                status = run_tests("lifecycle", lifecycle)
            if status == 0:
                restart("empd", closed_at)
                status = run_tests("retired", retired)
            portal = "tests/test_customer_portal.py"
            if status == 0:
                status = run_tests("portal", portal + "::test_customer_access_and_revocation")
            if status == 0:
                children["billd"].terminate()
                stop(children["billd"])
                status = run_tests("offline", portal + "::test_unavailable_billing")
            if status == 0:
                restart("billd", closed_at)
                children["empd"].terminate()
                stop(children["empd"])
                status = run_tests("authority-offline", portal + "::test_unavailable_authority")
            if status == 0:
                restart("empd", closed_at)
                status = run_tests("restored", portal + "::test_grants_after_replay")
            adjustment = "tests/test_line_credit.py"
            if status == 0:
                status = run_tests(
                    "credit",
                    handover + "::test_only_a_refused_handover_is_sent_again",
                    adjustment + "::test_review_one_fleet_line_and_hand_over_its_credit",
                )
            if status == 0:
                restart("billd", closed_at)
                status = run_tests(
                    "credit-restored",
                    adjustment + "::test_line_credit_receipt_survives_replay",
                    handover + "::test_handovers_survive_replay",
                )
            withdrawal = "tests/test_withdrawal.py"
            if status == 0:
                env["EMOB_TEST_WITHDRAWAL_USE"] = use_at.isoformat()
                restart("empd", case_at)
                restart("billd", case_at)
                status = run_tests(
                    "withdrawal",
                    withdrawal + "::test_a_driver_withdraws_and_finance_credits_each_reviewed_line",
                )
            if status == 0:
                restart("empd", case_at)
                restart("billd", case_at)
                status = run_tests(
                    "withdrawal-restored",
                    withdrawal + "::test_decision_and_credits_stand_after_replay",
                )
            erasure = "tests/test_erasure.py"
            if status == 0:
                status = run_tests(
                    "erasure-cut",
                    erasure + "::test_capture_an_active_grant_and_a_closed_month",
                )
            owners = ("empd", "billd")
            backup = work / "before-erasure"
            if status == 0:
                backup.mkdir()
                for name in owners:
                    children[name].terminate()
                    stop(children[name])
                for name in owners:
                    # A journal is a directory: the records, the signed head
                    # and the spool travel together.
                    shutil.copytree(journals / name, backup / name)
                for name in owners:
                    restart(name, case_at)
                status = run_tests(
                    "erasure", erasure + "::test_review_erase_and_reopen_the_durable_receipt"
                )
            if status == 0:
                for name in owners:
                    children[name].terminate()
                    stop(children[name])
                for cut in backup.iterdir():
                    shutil.rmtree(journals / cut.name)
                    shutil.copytree(cut, journals / cut.name)
                # A bound journal and its ordinary service credentials alone must fail cold start.
                absent = work / "missing-custody"
                provider_log = work / "empd.log"
                offset = provider_log.stat().st_size
                probe = start("empd", work, {**env, "EMPD_CUSTODY_DIR": str(absent)}, case_at)
                try:
                    if probe.wait(timeout=8) == 0:
                        raise RuntimeError("Provider accepted a cut without its current custody")
                    with provider_log.open("rb") as log:
                        log.seek(offset)
                        if b"current empd custody directory is missing" not in log.read():
                            raise RuntimeError("Provider failed before checking current custody")
                finally:
                    if probe.poll() is None:
                        probe.terminate()
                        stop(probe)
                for name in owners:
                    restart(name, case_at)
                status = run_tests(
                    "erasure-restored",
                    erasure + "::test_an_old_operational_cut_cannot_reinstate_erased_links",
                )
        finally:
            for child in children.values():
                child.terminate()
            for child in children.values():
                stop(child)
            for beside in (receiver, provider):
                if beside is not None:
                    beside.terminate()
                    stop(beside)
        # Check flushed service logs for private identifiers and credentials used by the clients.
        for name in ("deskd", "empd", "csmsd", "billd", "portald", "account_system"):
            log = (work / f"{name}.log").read_bytes()
            sensitive = [b"MOB-1001", b"MOB-1003", b"04AB0000000004", b"STOCK-1004"]
            sensitive.append(env["EMOB_PORTAL_CLIENT_SECRET"].encode())
            sensitive.append(inbox.secret.encode())
            sensitive.extend(
                env[key].encode()
                for key in (
                    "EMOB_FINANCE_TOKEN",
                    "EMOB_CASE_FINANCE_TOKEN",
                    "EMOB_PRIVACY_TOKEN",
                    "EMOB_KONTO_SIGNING_SECRET",
                    "EMOB_KONTO_PRODUCER_TOKEN",
                )
            )
            sensitive.extend([b"POSTROOM-036-431", b"FILE-036-721"])
            receipt = Path(env["EMOB_TEST_AGREEMENT"])
            session = receipt.with_suffix(".session")
            if session.exists():
                sensitive.append(json.loads(session.read_text())["value"].encode())
            if receipt.exists():
                sensitive.append(receipt.read_bytes())
            if any(label in log for label in sensitive):
                raise RuntimeError(f"{name} wrote a private lookup value to its log")
        return status


if __name__ == "__main__":
    sys.exit(run())
