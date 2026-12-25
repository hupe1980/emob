"""Closed months on their way to the account system, as it and finance see them."""

import json
import os
import time
import urllib.request
from decimal import Decimal
from pathlib import Path

import pytest

from test_against_emob import PARTNER_GROSS, ROAMED_GROSS, _desk, _refused

READ_ONLY = ("EMOB_DESK_READ_TOKEN", "EMOB_OPERATOR_TOKEN", "EMOB_PRIVACY_TOKEN")


def _get(url, credential):
    request = urllib.request.Request(
        url, headers={"Authorization": "Bearer " + os.environ[credential]}
    )
    with urllib.request.urlopen(request, timeout=10) as answer:
        return json.load(answer)


def taken(account):
    """What `cargo xtask account-system` took for `account`, in the order it came."""
    everything = _get(os.environ["EMOB_ACCOUNT_SYSTEM"] + "/taken", "EMOB_KONTO_PRODUCER_TOKEN")
    return [entry for entry in everything if entry["account"] == account]


def arrived(account, kind, count=1, within=30):
    """The account's entries once `count` of `kind` are among them."""
    deadline = time.monotonic() + within
    while True:
        entries = taken(account)
        if sum(entry["kind"] == kind for entry in entries) >= count:
            return entries
        assert time.monotonic() < deadline, f"{account}: {count} {kind} did not arrive: {entries}"
        time.sleep(0.2)


def handovers(account, credential="EMOB_FINANCE_TOKEN"):
    """billd's handovers of `account`, oldest first, without the instant they last changed."""
    listed = _get(os.environ["EMOB_BILLD"] + "/v1/billd/handovers", credential)
    assert listed["next"] is None, "the test estate's handovers fit one page"
    own = [item for item in listed["items"] if item["account"] == account]
    return [{key: value for key, value in item.items() if key != "at"} for item in reversed(own)]


def payable(month):
    """What a month comes to."""
    assert month["currency"] == "EUR"
    return Decimal(month["payable"])


def charged(entries):
    return sum(Decimal(entry["amount"]) for entry in entries if entry["kind"] == "charge")


def state():
    return json.loads(Path(os.environ["EMOB_TEST_INVOICE"]).read_text())


def record():
    return Path(os.environ["EMOB_TEST_INVOICE"]).with_suffix(".handovers")


def forbidden(call):
    _refused(403, call)


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "closed", reason="after month close")
def test_closed_months_reach_the_account_system():
    """SR-424, SR-428, SR-431: holder first, sections before charges, the payable to the cent."""
    month = state()
    fleet = arrived("PAYER-FLEET", "charge", len(month["session_kwh"]) + 2)
    kinds = [entry["kind"] for entry in fleet]
    assert kinds[0] == "holder", "nothing is taken for an account before its holder"
    assert kinds.index("section") < kinds.index("charge")
    assert kinds.count("section") == 2, "one section per agreement"
    assert charged(fleet) == Decimal(month["payable"])
    assert len({entry["reference"] for entry in fleet}) == len(fleet)
    roamed = arrived("PAYER-ROAM", "charge")
    assert charged(roamed) == ROAMED_GROSS
    assert str(PARTNER_GROSS) not in json.dumps(roamed), "the partner's claim stays with finance"

    listed = handovers("PAYER-FLEET")
    assert [(item["kind"], item["state"]) for item in listed] == [
        ("holder", "accepted"),
        ("month", "accepted"),
    ]
    assert listed[1]["period"] == month["period"] and listed[1]["settled"] == "0.00"
    for credential in READ_ONLY:
        forbidden(lambda credential=credential: handovers("PAYER-FLEET", credential))
        forbidden(lambda credential=credential: _desk("/handovers", token=os.environ[credential]))
    shown = _desk("/handovers", token=os.environ["EMOB_FINANCE_TOKEN"])["items"]
    row = next(row for row in shown if row["reference"] == listed[1]["reference"])
    assert row["state"] == "accepted"
    record().write_text(json.dumps({"month": listed[1]["reference"]}))


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "credit", reason="accepted handovers")
def test_only_a_refused_handover_is_sent_again():
    """SR-431: a reader of finance sends nothing again; an accepted handover is not resent."""
    resend = {"reference": json.loads(record().read_text())["month"]}
    finance, writer = (
        os.environ[name] for name in ("EMOB_FINANCE_TOKEN", "EMOB_CASE_FINANCE_TOKEN")
    )
    forbidden(lambda: _desk("/handovers/resend", resend, token=finance))
    _refused(409, lambda: _desk("/handovers/resend", resend, token=writer))
    before = handovers("PAYER-FLEET")
    assert all(item["state"] == "accepted" for item in before)
    record().write_text(json.dumps({**resend, "private": handovers("PAYER-PRIVATE")}))


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "credit-restored", reason="billing replayed"
)
def test_handovers_survive_replay():
    """A fresh billing owner knows what the account system accepted and sends none of it twice."""
    saved = json.loads(record().read_text())
    assert handovers("PAYER-PRIVATE") == saved["private"]
    fleet = handovers("PAYER-FLEET")
    assert [item["kind"] for item in fleet] == ["holder", "month", "credit"]
    assert all(item["state"] == "accepted" for item in fleet)
    entries = taken("PAYER-FLEET")
    assert len({entry["reference"] for entry in entries}) == len(entries)
