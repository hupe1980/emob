"""Credit one line of a handed-over fleet month through the real owners."""

import json
import os
from pathlib import Path

import pytest

from test_against_emob import _desk
from test_handover import arrived, forbidden, handovers, state, taken

ACCOUNT = "PAYER-FLEET"
AMOUNT = "0.50"


def desk(path, data=None, **kwargs):
    return _desk("/credits" + path, data, token=os.environ["EMOB_CASE_FINANCE_TOKEN"], **kwargs)


def record():
    return Path(os.environ["EMOB_TEST_INVOICE"]).with_suffix(".line-credit")


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "credit", reason="handed-over month")
def test_review_one_fleet_line_and_hand_over_its_credit():
    """SR-425: a credit is a negative line on the line it corrects, reviewed before it is sent."""
    month = {"account": ACCOUNT, "period": state()["period"]}
    before = taken(ACCOUNT)
    lines = desk("/lines", month)["lines"]
    handed = {entry["reference"] for entry in before if entry["kind"] == "charge"}
    assert {line["line"] for line in lines} == handed, "the desk offers the lines handed over"
    source = lines[0]["line"]
    inputs = {**month, "line": source, "reason": "service_dispute", "amount": AMOUNT}
    for key in ("EMOB_OPERATOR_TOKEN", "EMOB_FINANCE_TOKEN", "EMOB_PRIVACY_TOKEN"):
        forbidden(lambda key=key: _desk("/credits/review", inputs, token=os.environ[key]))
    preview = desk("/review", inputs)
    assert preview["state"] == "ready"
    command = {**inputs, "review": preview["review"]}
    forbidden(lambda: desk("/confirm", command, origin="https://other.example"))
    assert taken(ACCOUNT) == before, "a review sends nothing"
    receipt = desk("/confirm", command)
    assert receipt["state"] == "credited" and desk("/confirm", command) == receipt
    (credit,) = [e for e in arrived(ACCOUNT, "correction") if e["kind"] == "correction"]
    assert (credit["corrects"], credit["amount"]) == (source, "-" + AMOUNT)
    assert credit["reference"] in receipt["credit"]
    listed = handovers(ACCOUNT)[-1]
    assert (listed["kind"], listed["state"]) == ("credit", "accepted")
    assert listed["reference"] == "credit/" + credit["reference"]
    record().write_text(json.dumps({"command": command, "receipt": receipt, "credit": credit}))


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "credit-restored", reason="billing replayed"
)
def test_line_credit_receipt_survives_replay():
    saved = json.loads(record().read_text())
    assert desk("/confirm", saved["command"]) == saved["receipt"]
    assert [e for e in taken(ACCOUNT) if e["kind"] == "correction"] == [saved["credit"]]
