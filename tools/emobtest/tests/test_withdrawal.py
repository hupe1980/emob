"""A standalone agreement from the driver's tap through withdrawal and its credits."""

import json
import os
import time
import urllib.request
from datetime import UTC, datetime
from decimal import Decimal
from pathlib import Path

import pytest

from test_against_emob import (
    CP1_KEY,
    ESTATE_METER,
    _decision,
    _desk,
    _Page,
    _provider_decision,
    _refused,
    _set_point_offer,
)
from test_customer_portal import Customer, state
from test_handover import arrived, charged, forbidden, payable, taken

CASE = "/contracts/withdrawal"
ACCOUNT = "PAYER-PRIVATE"
PRIVATE_CARD = "04AB0000000007"
DECLARATION = "POSTROOM-036-431"
DOSSIER = "FILE-036-721"


def receipt_file():
    return Path(os.environ["EMOB_TEST_INVOICE"]).with_suffix(".withdrawal")


def case(action, *, token=None, **data):
    """One step of the withdrawal case."""
    return _desk(f"{CASE}/{action}", data, token=token or os.environ["EMOB_OPERATOR_TOKEN"])


def corrections(period_lines):
    """What the account system took against `period_lines`, by the line corrected."""
    return {
        entry["corrects"]: Decimal(entry["amount"])
        for entry in taken(ACCOUNT)
        if entry["kind"] == "correction" and entry["corrects"] in period_lines
    }


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "withdrawal", reason="private issued agreement"
)
def test_a_driver_withdraws_and_finance_credits_each_reviewed_line(station):
    """contract-withdrawal-review/SR-361 to SR-365; SR-425: each credit corrects its line."""
    agreement = state()["private_agreement"]
    finance_writer = os.environ["EMOB_CASE_FINANCE_TOKEN"]
    moment = datetime.fromisoformat(os.environ["EMOB_TEST_WITHDRAWAL_USE"])
    _set_point_offer(True)
    cp = station("CP-1", password=CP1_KEY, ocpp="1.6", **ESTATE_METER)
    run = cp.charge(card=PRIVATE_CARD, minutes=5, started_at=moment).assert_accepted()
    assert _decision("CP-1", run.transaction)["billed"]
    period = {"account": ACCOUNT, "period": moment.strftime("%Y-%m")}
    deadline = time.monotonic() + 15
    while True:
        preview = _desk("/months/review", period, token=finance_writer)
        if any(line["kind"] == "session" for line in preview["lines"]):
            break
        assert time.monotonic() < deadline, "The charged session did not reach the month"
        time.sleep(0.1)
    earlier = {entry["reference"] for entry in taken(ACCOUNT)}
    closed = _desk("/months/close", {**period, "review": preview["review"]}, token=finance_writer)
    due = payable(closed)
    assert closed["state"] == "closed" and due > Decimal("5.95")
    handed = [e for e in arrived(ACCOUNT, "charge", 3) if e["reference"] not in earlier]
    assert charged(handed) == due
    lines = {entry["reference"] for entry in handed if entry["kind"] == "charge"}

    assert case("lookup", agreement=agreement)["case"] is None
    filing = {
        "agreement": agreement,
        "request_ref": DECLARATION,
        "received_at": moment.astimezone(UTC).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "channel": "email",
    }
    filed = case("intake", **filing)
    assert filed["request_ref"] == DECLARATION and case("intake", **filing) == filed
    _refused(
        403,
        lambda: case("lookup", agreement=agreement, token=os.environ["EMOB_DESK_READ_TOKEN"]),
    )
    proposal = {
        "agreement": agreement,
        "outcome": "hold",
        "billing": "review_required",
        "evidence_ref": DOSSIER,
    }
    held = case("review", **proposal)
    held = case("confirm", agreement=agreement, operation=held["operation"])
    assert held["stage"] == "held" and held["decision"]["evidence_ref"] == DOSSIER
    assert _provider_decision(PRIVATE_CARD)["status"] == "Accepted"
    mika = Customer("mika")
    assert "Under review" in mika.login()
    assert DOSSIER not in mika.read() and DECLARATION not in mika.read()
    assert "Withdrawal" not in Customer("driver-two").login()
    review = case("review", **{**proposal, "outcome": "approve"})
    assert review["blocks_online"]
    approval = {"agreement": agreement, "operation": review["operation"]}
    _refused(403, lambda: _desk(CASE + "/confirm", approval, origin="https://other.example"))
    decided = case("confirm", **approval)
    assert decided["stage"] == "approved" and decided == case("confirm", **approval)
    assert _provider_decision(PRIVATE_CARD)["status"] != "Accepted"
    cp.charge(card=PRIVATE_CARD, minutes=5).assert_refused("Blocked")
    assert _provider_decision("04AB0000000005")["status"] == "Accepted"
    customer_page = mika.read()
    assert "Approved" in customer_page
    receipt = next(href for href in _Page(customer_page).links if "/r/" in href)
    with urllib.request.urlopen(receipt, timeout=5) as reply:
        assert reply.status == 200

    asked = {**period, "agreement": agreement}
    # Whoever handles the withdrawal sees its lines; the whole month is finance's.
    forbidden(lambda: _desk("/credits/lines", period))
    shown = _desk("/credits/lines", asked, token=finance_writer)
    assert _desk("/credits/lines", asked) == shown
    commits = []
    for line in shown["lines"]:
        credit = {**asked, "line": line["line"], "amount": line["left"]}
        credit_review = _desk("/credits/review", credit, token=finance_writer)
        commit = {**credit, "review": credit_review["review"]}
        forbidden(lambda commit=commit: _desk("/credits/confirm", commit))
        posted = _desk("/credits/confirm", commit, token=finance_writer)
        assert _desk("/credits/confirm", commit, token=finance_writer) == posted
        commits.append(commit)
    assert {commit["line"] for commit in commits} == lines, "one reviewed credit per line"
    arrived(ACCOUNT, "correction", len(lines))
    credited = corrections(lines)
    assert set(credited) == lines and sum(credited.values()) == -due, "the month nets to zero"
    receipt_file().write_text(
        json.dumps(
            {
                "approval": approval,
                "commits": commits,
                "lines": sorted(lines),
                "credited": {line: str(amount) for line, amount in credited.items()},
            }
        )
    )


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "withdrawal-restored", reason="withdrawal owners replayed"
)
def test_decision_and_credits_stand_after_replay():
    saved = json.loads(receipt_file().read_text())
    assert case("confirm", **saved["approval"])["decision"]["evidence_ref"] == DOSSIER
    assert _provider_decision(PRIVATE_CARD)["status"] != "Accepted"
    assert _provider_decision("04AB0000000005")["status"] == "Accepted"
    for commit in saved["commits"]:
        _desk("/credits/confirm", commit, token=os.environ["EMOB_CASE_FINANCE_TOKEN"])
    credited = corrections(set(saved["lines"]))
    assert {line: str(amount) for line, amount in credited.items()} == saved["credited"]
    assert "Approved" in Customer("mika").login()
