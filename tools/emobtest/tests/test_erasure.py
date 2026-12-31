"""A pre-erasure provider and billing backup restored against current key custody."""

import json
import os
from pathlib import Path

import pytest

from test_against_emob import _actor, _desk, _provider_decision, _refused
from test_customer_portal import Customer, customer_id, state
from test_handover import handovers, payable, taken

ROOT = "/customer-erasure"
SUBJECT = {"subject": customer_id("mika")}
ACCOUNT = "PAYER-PRIVATE"


def privacy(path, fields=None):
    return _desk(ROOT + path, fields, token=os.environ["EMOB_PRIVACY_TOKEN"])


def record():
    return Path(os.environ["EMOB_TEST_INVOICE"]).with_suffix(".privacy")


def month(period):
    """The closed month as finance opens it."""
    return _desk(
        "/months/lookup",
        {"account": ACCOUNT, "period": period},
        token=os.environ["EMOB_FINANCE_TOKEN"],
    )


def retained(saved):
    """The books keep what was closed and handed over; another driver keeps charging."""
    assert str(payable(month(saved["period"]))) == saved["payable"]
    assert handovers(ACCOUNT) == saved["handovers"]
    assert taken(ACCOUNT) == saved["taken"], "an erasure in emob sends the account system nothing"
    assert _provider_decision("04AB0000000005")["status"] == "Accepted"
    assert state()["agreements"][1] in Customer("driver-two").login()


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "erasure-cut", reason="before customer erasure"
)
def test_capture_an_active_grant_and_a_closed_month():
    mika = Customer("mika")
    assert state()["private_agreement"] in mika.login()
    period = state()["period"]
    saved = {
        "period": period,
        "payable": str(payable(month(period))),
        "handovers": handovers(ACCOUNT),
        "taken": taken(ACCOUNT),
    }
    assert saved["handovers"] and all(item["state"] == "accepted" for item in saved["handovers"])
    retained(saved)
    record().write_text(json.dumps(saved))


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "erasure", reason="privacy case")
def test_review_erase_and_reopen_the_durable_receipt():
    """customer-erasure-on-restore/SR-371, SR-373 and SR-374."""
    mika = Customer("mika")
    assert state()["private_agreement"] in mika.login()
    saved = json.loads(record().read_text())
    assert "items" in privacy("")
    status = privacy("/status", SUBJECT)
    assert status["state"] == "active" and (status["accounts"], status["agreements"]) == (1, 1)
    preview = privacy("/review", SUBJECT)
    assert preview["state"] == "ready"
    operation = {**SUBJECT, "operation": preview["operation"]}
    assert state()["private_agreement"] in mika.read()
    for token in ("EMOB_OPERATOR_TOKEN", "EMOB_FINANCE_TOKEN", "EMOB_READER_TOKEN"):
        _refused(403, lambda token=token: _desk(ROOT + "/review", SUBJECT, token=os.environ[token]))
    _refused(
        403,
        lambda: _desk(
            ROOT + "/confirm",
            operation,
            token=os.environ["EMOB_PRIVACY_TOKEN"],
            origin="https://other.example",
        ),
    )
    receipt = privacy("/confirm", operation)
    assert receipt == privacy("/confirm", operation)
    assert receipt["state"] == "erased"
    assert receipt["actor"] == _actor(os.environ["EMOB_PRIVACY_TOKEN"])
    assert state()["private_agreement"] not in json.dumps(receipt)
    assert state()["private_agreement"] not in mika.read()
    nothing_linked()
    saved.update(operation=operation, receipt=receipt)
    retained(saved)
    record().write_text(json.dumps(saved))


def nothing_linked():
    """The erased person still signs in at the provider, and the portal shows them nothing."""
    page = Customer("mika").login()
    assert "No agreement is linked to your sign-in yet." in page
    assert state()["private_agreement"] not in page


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "erasure-restored",
    reason="pre-erasure operational owners replayed",
)
def test_an_old_operational_cut_cannot_reinstate_erased_links():
    """customer-erasure-on-restore/SR-372, SR-373, SR-374 and SR-375."""
    saved = json.loads(record().read_text())
    current = privacy("/status", SUBJECT)
    assert current == saved["receipt"] and current == privacy("/confirm", saved["operation"])
    nothing_linked()
    retained(saved)
