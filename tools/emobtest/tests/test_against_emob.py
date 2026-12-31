"""emob, driven from outside: stations on every OCPP version charge cars, and
what the platform bills — or refuses to — is what a driver and an auditor
would see.

Against a running estate; `just e2e` starts one and runs this:

    pytest tests/test_against_emob.py --emob-ocpp wss://127.0.0.1:9000/ocpp \\
        --emob-ca ../../target/dev-tls/ca.pem   # with EMOB_OPERATOR_TOKEN set

The example estate's CP-1 is a 1.6 station; a 2.0.1 and a 2.1 station are
onboarded through csmsd's registry, as an operator would. Every station's
meter is emob-sim's `Meter(2026, 1, stream="estate")`, the estate's
registered one.
"""

from __future__ import annotations

import base64
import functools
import hashlib
import json
import os
import re
import subprocess
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from datetime import datetime, timedelta
from decimal import ROUND_HALF_UP, Decimal
from html.parser import HTMLParser
from pathlib import Path

import pytest

import emobtest as et
from emobtest import conformance

CSMSD = os.environ.get("EMOB_CSMSD", "http://127.0.0.1:9001")
TOKEN = os.environ.get("EMOB_OPERATOR_TOKEN")
KNOWN = "04A1B2C3D4E5F6"  # ALLOWED in the example estate
BLOCKED = "04DEADBEEF0001"
OTHER = "04C0FFEE000002"  # a second driver on the same contract
CP1_KEY = "6d6f636b2d73746174696f6e2d736563726574"  # hex of "mock-station-secret"
ESTATE_METER = {"seed": 2026, "stream": "estate", "meter": 1}
# [deployment] in the example estate: records come from its own csmsd.
ESTATE_ORIGIN = os.environ.get("EMOB_ORIGIN", "http://127.0.0.1/tenants/musterstadt/emob")

pytestmark = pytest.mark.skipif(not TOKEN, reason="needs EMOB_OPERATOR_TOKEN for csmsd")


def _api(path: str, body: dict | None = None, *, token: str | None = None) -> dict:
    request = urllib.request.Request(
        CSMSD + path,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"authorization": f"Bearer {token or TOKEN}", "content-type": "application/json"},
    )
    with urllib.request.urlopen(request, timeout=10) as answer:
        return json.load(answer)


def _warnings(daemon: str) -> list[str]:
    """A daemon's distinct warnings and errors, from its log beside the estate."""
    log = Path(os.environ["EMOB_ESTATE"]).with_name(f"{daemon}.log")
    lines = log.read_text().splitlines() if log.exists() else []
    said = (
        " ".join(
            str(v)
            for k, v in json.loads(line).items()
            if k in ("message", "error", "why", "reason")
        )
        for line in lines
        if '"WARN"' in line or '"ERROR"' in line
    )
    return list(dict.fromkeys(said))[:8]


def _roamd(path: str) -> dict:
    roamd = os.environ.get("EMOB_ROAMD", "http://127.0.0.1:9583")
    request = urllib.request.Request(roamd + path, headers={"authorization": f"Bearer {TOKEN}"})
    with urllib.request.urlopen(request, timeout=10) as answer:
        return json.load(answer)


def _decision(identity: str, transaction: str) -> dict:
    deadline = time.monotonic() + 5
    while time.monotonic() < deadline:
        for row in _api(f"/v1/csmsd/stations/{identity}")["recent"]:
            if row["transaction"] == transaction:
                return row
        time.sleep(0.05)
    raise AssertionError(f"{identity} did not record a decision for {transaction}")


@pytest.fixture(scope="module", autouse=True)
def live_estate_selected(request):
    if not request.config.getoption("--emob-ocpp"):
        pytest.skip("no CSMS to drive: pass --emob-ocpp wss://…/ocpp")


@pytest.fixture(scope="module")
def onboarded() -> dict[str, tuple[str, str]]:
    """CP-1, and a 2.0.1 and a 2.1 station registered at CP-1's location."""
    stations = {"1.6": ("CP-1", CP1_KEY)}
    cp1 = _api("/v1/csmsd/stations/CP-1")
    for version in ("2.0.1", "2.1"):
        identity = f"ET-{uuid.uuid4().hex[:6].upper()}"
        answer = _api(
            "/v1/csmsd/stations",
            {
                "identity": identity,
                "ocpp": version,
                "security_profile": 2,
                "evse": f"DE*ABC*E{uuid.uuid4().int % 10**8:08d}",
                "rated_power_kw": "22",
                "tariff": cp1["tariff"],
                "connector": "iec62196_t2",
                "location": cp1["location"],
                "show_price": True,
                "publicly_accessible": True,
                "receipt_display_minutes": 5,
            },
        )
        stations[version] = (identity, answer["password"])
    return stations


@pytest.fixture(params=["1.6", "2.0.1", "2.1"])
def cp(request, station, onboarded):
    identity, password = onboarded[request.param]
    return station(identity, password=password, ocpp=request.param, **ESTATE_METER)


def test_published_integration_paths_answer_on_their_reference_services(capsys):
    if not os.getenv("EMOB_TEST_ESTATE") and not all(
        os.getenv(key) for key in ("EMOB_SERVICE_TOKEN", "EMOB_WEBHOOK_SECRET")
    ):
        pytest.skip("set service and webhook credentials to probe the integration ports")
    contract = Path(__file__).resolve().parents[3] / "schemas/openapi.json"
    paths = {
        op["operationId"]: path
        for path, item in json.loads(contract.read_text())["paths"].items()
        for method, op in item.items()
        if method in ("post", "get")
    }
    tariffd = os.environ.get("EMOB_TARIFFD", "http://127.0.0.1:9581")
    reports = [("tariffd", conformance.tariff(tariffd, "ad-hoc"))]
    empd = os.environ.get("EMOB_EMPD", "http://127.0.0.1:9585") + paths["authorizeCharging"]
    reports.append(
        (
            "empd",
            conformance.authorize(
                empd, os.environ["EMOB_SERVICE_TOKEN"], known=KNOWN, blocked=BLOCKED
            ),
        )
    )
    for service, port in (("billd", 9584), ("roamd", 9583)):
        url = os.environ.get(f"EMOB_{service.upper()}", f"http://127.0.0.1:{port}")
        report = conformance.receiver(
            url + paths["receiveChargeDetailRecord"],
            os.environ["EMOB_WEBHOOK_SECRET"],
            origin=ESTATE_ORIGIN,
        )
        reports.append((service, report))
    for owner, report in reports:
        report.assert_passed()
        with capsys.disabled():
            print(f"{owner} | {report.suite} | {len(report.results)} checks passed")


def test_a_session_bills_what_the_meter_signed(cp):
    session = cp.charge(card=KNOWN, car=et.Car.compact(soc=20), minutes=20).assert_accepted()
    session.assert_bills()
    assert _decision(cp.identity, session.transaction)["billed"], (
        "csmsd bills a session its own check would"
    )


def test_reconnected_station_records_a_distinct_transaction(station, onboarded):
    identity, password = onboarded["2.1"]
    first = station(identity, password=password, ocpp="2.1", **ESTATE_METER)
    billed = first.charge(card=KNOWN, minutes=5).assert_accepted()
    first.close()
    second = station(identity, password=password, ocpp="2.1", **ESTATE_METER)
    refused = second.charge(card=KNOWN, minutes=5, fault="tampered").assert_accepted()
    assert billed.transaction != refused.transaction
    previous = _decision(identity, billed.transaction)
    current = _decision(identity, refused.transaction)
    assert (
        previous["position"] != current["position"] and previous["billed"] and not current["billed"]
    )


def test_the_station_page_says_it_is_emobtest(cp):
    reported = _api(f"/v1/csmsd/stations/{cp.identity}")["reported_identity"]
    assert reported["vendor"] == "emobtest" and reported["firmware"] == "emobtest", reported


@pytest.mark.parametrize("fault", ["tampered", "dropped"])
def test_a_session_the_meter_cannot_vouch_for_is_not_billed(cp, fault):
    session = cp.charge(card=KNOWN, minutes=15, fault=fault).assert_accepted()
    with pytest.raises(AssertionError):
        session.assert_bills()
    last = _decision(cp.identity, session.transaction)
    assert not last["billed"], f"a {fault} reading was billed [MessEG §33]"
    receipt = urllib.request.urlopen(CSMSD + last["receipt"], timeout=10).read().decode()
    assert "Nicht abgerechnet" in receipt, "the receipt tells the driver"


def test_a_blocked_card_does_not_charge(cp):
    cp.charge(card=BLOCKED, minutes=5).assert_refused("Blocked")


def _signature(agent: str, path: str, once: str, body: bytes) -> dict[str, str]:
    """An agent's own signature over one call [RFC 9421], by the `openssl` command."""
    digest = f"sha-256=:{base64.b64encode(hashlib.sha256(body).digest()).decode()}:"
    covered = '("@method" "@path" "content-digest" "idempotency-key")'
    params = f'{covered};created={int(time.time())};keyid="{agent}";alg="ed25519"'
    base = (
        f'"@method": POST\n"@path": {path}\n"content-digest": {digest}\n'
        f'"idempotency-key": {once}\n"@signature-params": {params}'
    )
    with tempfile.NamedTemporaryFile() as message:
        message.write(base.encode())
        message.flush()
        key = os.environ["EMOB_AGENT_SUPPORT_KEY"]
        signature = subprocess.check_output(
            ["openssl", "pkeyutl", "-sign", "-rawin", "-inkey", key, "-in", message.name]
        )
    return {
        "content-digest": digest,
        "signature-input": f"sig={params}",
        "signature": f"sig=:{base64.b64encode(signature).decode()}:",
    }


@pytest.mark.skipif(
    not os.environ.get("EMOB_PARTNER_NL_TNM_TOKEN_A"), reason="needs a CPO partner's Token A"
)
def test_an_agent_reaches_a_station_only_through_its_manifest():
    """csmsd's gate: an unsigned call is refused, no manifest grants a start, and an
    agent's token opens nothing else."""

    def ask(path: str, body: dict | None = None, signed: bool = True) -> dict:
        data = json.dumps(body).encode() if body is not None else None
        headers = {
            "authorization": f"Bearer {os.environ['EMOB_AGENT_SUPPORT_TOKEN']}",
            "content-type": "application/json",
            "idempotency-key": uuid.uuid4().hex,
        }
        if data is not None and signed:
            headers |= _signature("support", path, headers["idempotency-key"], data)
        request = urllib.request.Request(CSMSD + path, data=data, headers=headers)
        with urllib.request.urlopen(request, timeout=10) as answer:
            return json.load(answer)

    call = {"case": "E2E-1", "tool": "remote_start", "station": "CP-1", "arguments": {}}
    answer = ask("/v1/csmsd/agent/calls", call, signed=False)
    assert (answer["outcome"], answer["reason"]) == ("refused", "signature_missing")
    answer = ask("/v1/csmsd/agent/calls", call)
    assert (answer["outcome"], answer["reason"]) == ("refused", "not_granted")
    with pytest.raises(urllib.error.HTTPError) as refused:
        ask("/v1/csmsd/stations/CP-1")
    with refused.value:
        assert refused.value.code in (401, 403)


def test_a_cpo_partner_registers_reads_cards_and_reports_a_session():
    from emobtest import ocpi

    roamd = os.environ.get("EMOB_ROAMD", "http://127.0.0.1:9583")
    with ocpi.Cpo(party="NL*TNM") as cpo:
        report = cpo.rehearse(
            f"{roamd}/ocpi/versions",
            os.environ["EMOB_PARTNER_NL_TNM_TOKEN_A"],
            allowed=KNOWN,
            blocked=BLOCKED,
        )
    assert report.passed, report


def _public_station() -> tuple[str, dict]:
    """A public 2.0.1 station at CP-1's site, as csmsd registered it."""
    identity = f"ET-ROAM-{uuid.uuid4().hex[:6].upper()}"
    registered = _api(
        "/v1/csmsd/stations",
        {
            "identity": identity,
            "ocpp": "2.0.1",
            "security_profile": 2,
            "evse": f"DE*ABC*E{uuid.uuid4().int % 10**8:08d}",
            "rated_power_kw": "60",
            "tariff": "ad-hoc",
            "connector": "iec62196_t2_combo",
            "location": _api("/v1/csmsd/stations/CP-1")["location"],
            "publicly_accessible": True,
        },
    )
    return identity, registered


def test_an_emsp_partners_driver_charges_here_and_the_partner_sees_it(station):
    """Spec 051: a partner eMSP registers with emob as its CPO, reads its
    Locations and Tariffs, pushes a card; the card charges at a public
    station; the partner receives the EVSE status, the session and the CDR."""
    from emobtest import ocpi

    roamd = os.environ.get("EMOB_ROAMD", "http://127.0.0.1:9583")
    uid = f"04EE{uuid.uuid4().hex[:10].upper()}"
    identity, registered = _public_station()
    with ocpi.Emsp(party="DE*EMT", cards={uid: True}, whitelist="ALWAYS") as emsp:
        report = emsp.rehearse(
            f"{roamd}/ocpi/versions", os.environ["EMOB_PARTNER_DE_EMT_TOKEN_A"], keep=True
        )
        try:
            assert report.passed, report
            cp = station(identity, password=registered["password"], ocpp="2.0.1", **ESTATE_METER)
            charged = cp.charge(card=uid, minutes=5).assert_accepted()
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                done = [s for s in emsp.sessions.values() if s.get("status") == "COMPLETED"]
                if done and emsp.cdrs:
                    break
                time.sleep(0.2)
            sessions = list(emsp.sessions.values())
            assert sessions, "the partner received its driver's session"
            assert sessions[0]["cdr_token"]["uid"] == uid
            assert sessions[0]["status"] == "COMPLETED", sessions[0]
            if not emsp.cdrs:
                decision = _decision(identity, charged.transaction)
                today = _roamd("/v1/roamd/today")
                published = _roamd("/v1/roamd/published")
                pytest.fail(
                    f"no CDR reached the partner: csmsd {decision} {_warnings('csmsd')}, "
                    f"roamd {today} {published} {_warnings('roamd')}"
                )
            assert emsp.cdrs[0]["cdr_token"]["uid"] == uid, "the CDR names the partner's card"
            assert emsp.cdrs[0].get("signed_data"), "with the meter's signed values"
        finally:
            emsp.leave()


def test_a_card_two_partners_hold_is_the_card_of_the_one_that_allowed(station):
    """Spec 064: two eMSP partners push one uid. A tap asks both, charges for
    the one that answers ALLOWED, and the other receives nothing."""
    from emobtest import ocpi

    roamd = os.environ.get("EMOB_ROAMD", "http://127.0.0.1:9583")
    uid = f"04CC{uuid.uuid4().hex[:10].upper()}"
    identity, registered = _public_station()
    with (
        ocpi.Emsp(party="BE*FLX", cards={uid: True}) as refusing,
        ocpi.Emsp(party="NL*FLX", name="emobtest eMSP two", cards={uid: True}) as allowing,
    ):
        refusing.refuses.add(uid)
        try:
            for emsp, token_a in (
                (refusing, "EMOB_PARTNER_BE_FLX_TOKEN_A"),
                (allowing, "EMOB_PARTNER_NL_FLX_TOKEN_A"),
            ):
                report = emsp.rehearse(f"{roamd}/ocpi/versions", os.environ[token_a], keep=True)
                assert report.passed, report
            cp = station(identity, password=registered["password"], ocpp="2.0.1", **ESTATE_METER)
            charged = cp.charge(card=uid, minutes=5)
            assert charged.accepted, (
                f"the CSMS answered {charged.status}: csmsd {_warnings('csmsd')}, "
                f"roamd {_roamd('/v1/roamd/today')['collisions']} {_warnings('roamd')}, "
                f"asked {refusing.authorised} {allowing.authorised}"
            )
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline and not allowing.cdrs:
                time.sleep(0.2)
            assert uid in refusing.authorised, "the holder that refuses was asked"
            assert uid in allowing.authorised, "the holder that allows was asked"
            assert allowing.cdrs, f"no CDR reached NL*FLX: {_warnings('roamd')}"
            contract = allowing.cdrs[0]["cdr_token"]["contract_id"]
            assert contract == allowing.token(uid)["contract_id"], "the CDR names its card"
            assert not refusing.sessions, "the other holder receives no session"
            assert not refusing.cdrs, "and no CDR"
            shared = [
                row
                for row in _roamd("/v1/roamd/today")["collisions"]["items"]
                if row["last4"] == uid[-4:]
            ]
            assert [row["holders"] for row in shared] == [["BE*FLX", "NL*FLX"]], shared
            assert shared[0]["last"]["outcome"] == "accepted", shared
            assert shared[0]["last"]["party"] == "NL*FLX", shared
        finally:
            refusing.leave()
            allowing.leave()


@pytest.mark.parametrize("cp", ["2.0.1", "2.1"], indirect=True)
def test_a_2x_display_shows_the_receipt_and_the_price(cp):
    """SetDisplayMessage exists on the two 2.x protocols."""
    cp.expect_display("Preisstand")  # the price, once the station has booted
    session = cp.charge(card=KNOWN, minutes=10).assert_accepted()
    assert _decision(cp.identity, session.transaction)["receipt"] in cp.expect_display("Beleg:")


@pytest.mark.parametrize(
    ("tariff", "gross", "wire"),
    [("station-display", "1,19", True), ("ad-hoc", "0,49", False)],
)
def test_a_station_tariff_has_a_separate_receiver_result(station, tariff, gross, wire):
    """SR-209: a display acknowledgement and an unsupported OCPP tariff are separate facts."""
    from datetime import datetime

    site = _api("/v1/csmsd/stations/CP-1")["location"]
    identity = f"ET-TARIFF-{uuid.uuid4().hex[:6].upper()}"
    evse = f"DE*ABC*E{uuid.uuid4().int % 10**8:08d}"
    registered = _api(
        "/v1/csmsd/stations",
        {
            "identity": identity,
            "ocpp": "2.1",
            "security_profile": 2,
            "evse": evse,
            "rated_power_kw": "60",
            "tariff": tariff,
            "connector": "iec62196_t2",
            "location": site,
            "show_price": True,
            "publicly_accessible": True,
        },
    )
    cp = station(identity, password=registered["password"], ocpp="2.1", **ESTATE_METER)
    assert gross in cp.expect_display("Preisstand", within=15)
    deadline = time.monotonic() + 20
    while time.monotonic() < deadline:
        delivery = _api(f"/v1/csmsd/stations/{identity}")["station_tariff"]
        if delivery:
            break
        time.sleep(0.1)
    else:
        pytest.fail("No OCPP 2.1 tariff receipt for this boot")
    if wire:
        assert cp.asked.count("SetDefaultTariff") == 1
        assert delivery["outcome"] == "CALLERROR NotSupported", delivery
    else:
        assert "SetDefaultTariff" not in cp.asked
        assert "eighteen decimals" in delivery["outcome"] and "0.49" in delivery["outcome"]
    assert delivery["retry"] is False
    assert len(bytes.fromhex(delivery["version"])) == 32
    assert datetime.fromisoformat(delivery["at"]) >= datetime.fromisoformat(delivery["boot"])
    assert "physical" not in delivery
    points = _api("/v1/csmsd/public-points", token=os.environ["EMOB_SERVICE_TOKEN"])
    point = next(p for p in points["points"] if p["identity"] == identity)
    assert point["evse"] == evse and point["version"] == delivery["facility_version"]
    assert point["site_version"] >= 1
    assert datetime.fromisoformat(point["status_changed_at"]) >= datetime.fromisoformat(
        point["changed_at"]
    )
    assert not {"password_hash", "reservation", "notes"}.intersection(point)


def test_a_held_point_charges_only_its_card(cp):
    held = _api(
        f"/v1/csmsd/stations/{cp.identity}/reservations",
        {"uid": KNOWN, "minutes": 30, "reason": "emobtest holds it"},
    )
    assert [r.id for r in cp.reservations] == [held["number"]], "the station was told"
    assert cp.reservations[0].card == KNOWN
    assert cp.reservations[0].until > et.utc(), "held into the future"
    cp.charge(card=OTHER, minutes=5).assert_refused("Invalid")
    cp.charge(card=KNOWN, minutes=10).assert_accepted().assert_bills()
    assert _api(f"/v1/csmsd/stations/{cp.identity}")["reservation"] is None, "honoured"


def test_public_provider_price_and_saved_terms(request):
    """SR-200, SR-203, SR-205. Lookup uses public identifiers and no operator credentials."""
    if not request.config.getoption("--emob-ocpp"):
        pytest.skip("no live estate: pass --emob-ocpp wss://…/ocpp")
    point = "/p/DE*ABC*E00001"
    offer = point + "/providers/DE*MSP/standard"
    with urllib.request.urlopen(CSMSD + point, timeout=10) as response:
        assert offer in response.read().decode()
    request = urllib.request.Request(CSMSD + offer, headers={"Accept-Language": "en"})
    with urllib.request.urlopen(request, timeout=10) as response:
        terms = response.read().decode()
        assert response.headers["Cache-Control"] == "no-store"
        assert "E-Roaming" in terms and "6.30 EUR" in terms and "MSP Standard" in terms
        assert KNOWN not in terms and BLOCKED not in terms
        reference = re.search(r'href="(/p/offers/[a-f0-9]{64})"', terms)
        assert reference
    with urllib.request.urlopen(CSMSD + reference.group(1) + "?lang=en", timeout=10) as response:
        assert "Archived terms" in response.read().decode()


class _Page(HTMLParser):
    """The links and forms of a page a daemon renders."""

    def __init__(self, html: str):
        super().__init__()
        self.links: list[str] = []
        self.forms: list[tuple[str, dict[str, str]]] = []
        self.current_form: dict[str, str] | None = None
        self.feed(html)

    def handle_starttag(self, tag, attrs):
        attributes = dict(attrs)
        if tag == "a" and "href" in attributes:
            self.links.append(attributes["href"])
        if tag == "form" and attributes.get("method", "").lower() == "post":
            self.current_form = {}
            self.forms.append((attributes["action"], self.current_form))
        if tag == "input" and attributes.get("type") == "hidden":
            if self.current_form is not None:
                self.current_form[attributes["name"]] = attributes["value"]

    def handle_endtag(self, tag):
        if tag == "form":
            self.current_form = None

    def form(self, path):
        return next(form for form in self.forms if form[0].split("?")[0] == path)


class _Stay(urllib.request.HTTPRedirectHandler):
    """Leaves a redirect to whoever asked."""

    def redirect_request(self, *_):
        return None


@functools.cache
def _signed_in(desk, sub):
    """The desk's cookie for `sub`, signed in at the provider as a browser does it."""
    browser = urllib.request.build_opener(_Stay)

    def follow(url, form=None, cookie=""):
        data = None if form is None else urllib.parse.urlencode(form).encode()
        request = urllib.request.Request(url, data=data, headers={"Cookie": cookie})
        with pytest.raises(urllib.error.HTTPError) as moved:
            browser.open(request, timeout=10)
        with moved.value as answer:
            assert answer.code == 303, f"{url}: {answer.code}"
            held = (answer.headers["Set-Cookie"] or "").split(";")[0]
            return urllib.parse.urljoin(url, answer.headers["Location"]), held

    authorize, binding = follow(desk + "/signin?to=/")
    page, _, asked = authorize.partition("?")
    back, _ = follow(page, {**dict(urllib.parse.parse_qsl(asked)), "sub": sub})
    return follow(back, cookie=binding)[1]


def _claims(token):
    claims = token.split(".")[1]
    return json.loads(base64.urlsafe_b64decode(claims + "=" * (-len(claims) % 4)))


def _actor(token=TOKEN):
    """How a record names the person whose access token `token` is: by a digest."""
    claims = _claims(token)
    digest = hashlib.sha256(f"{claims['iss']}\0{claims['sub']}".encode()).digest()
    return "operator:" + base64.urlsafe_b64encode(digest).decode().rstrip("=")


def _desk(path, body=None, *, token=TOKEN, origin=None, method=None):
    """One call of the desk's own API, as the person whose access token `token` is."""
    desk = os.environ.get("EMOB_DESKD", "http://127.0.0.1:9587")
    headers = {"Cookie": _signed_in(desk, _claims(token)["sub"])}
    if body is not None:
        headers["Origin"] = origin or desk
        headers["Sec-Fetch-Site"] = "same-origin" if headers["Origin"] == desk else "cross-site"
        headers["Content-Type"] = "application/json"
    request = urllib.request.Request(
        desk + "/api" + path,
        headers=headers,
        data=None if body is None else json.dumps(body).encode(),
        method=method,
    )
    with urllib.request.urlopen(request, timeout=10) as reply:
        answer = reply.read()
        assert len(answer) < 150_000
        assert "no-store" in reply.headers["Cache-Control"]
        return json.loads(answer) if answer else None


def _refused(status, call):
    """`call` is refused with `status`."""
    with pytest.raises(urllib.error.HTTPError) as error:
        call()
    with error.value as reply:
        assert reply.code == status


def test_follow_a_refused_session_from_the_operator_desk(station, onboarded):
    """around-a-session/SR-030, around-a-session/SR-031, around-a-session/SR-032."""
    desk = os.environ.get("EMOB_DESKD", "http://127.0.0.1:9587")
    identity, password = onboarded["2.1"]
    cp = station(identity, password=password, ocpp="2.1", **ESTATE_METER)
    session = cp.charge(card=KNOWN, minutes=15, fault="tampered").assert_accepted()
    last = _decision(identity, session.transaction)
    assert not last["billed"]

    today = _desk("/today")
    assert today["csmsd"]["state"] == "up"
    refused = next(
        item
        for item in today["csmsd"]["view"]["refused"]["items"]
        if item["position"] == last["position"]
    )
    assert refused["identity"] == identity and refused["transaction"] == last["transaction"]
    path = f"/sessions/{last['position']}"
    evidence = _desk(path)
    assert not evidence["billed"] and evidence["why"]["headline"]
    assert evidence["identity"] == identity and KNOWN not in json.dumps(evidence)
    assert _desk(f"/stations/{identity}")["station"]["identity"] == identity
    assert evidence["receipt"] == CSMSD + last["receipt"]
    with urllib.request.urlopen(evidence["receipt"], timeout=10) as receipt:
        assert "Nicht abgerechnet" in receipt.read().decode()
    card = _open_card(evidence["card_reference"])
    assert not card["blocked"] and KNOWN not in json.dumps(card)
    assert re.fullmatch(r"EM-[A-F0-9]{12}", card["visual"])
    for kind, value in (("visual", "MOB-1001"), ("emaid", "DE-MSP-C00000001-W")):
        found = json.dumps(_desk("/lookup", {"kind": kind, "value": value}))
        assert card["visual"] in found and value not in found and KNOWN not in found
    hits = _desk("/lookup", {"kind": "transaction", "value": last["transaction"]})
    assert last["position"] in [hit["position"] for hit in hits["items"]]
    _refused(401, lambda: urllib.request.urlopen(desk + "/api" + path, timeout=10))
    # Somebody without a session gets the app, which holds nothing and leads to the sign-in.
    with urllib.request.urlopen(desk + path, timeout=10) as page:
        assert last["transaction"] not in page.read().decode()


def _open_card(reference, *, token=TOKEN):
    found = _desk("/lookup", {"kind": "reference", "value": reference}, token=token)
    assert found["found"] == "card"
    return found["card"]


def _find_card(printed, *, token=TOKEN):
    found = _desk("/lookup", {"kind": "visual", "value": printed}, token=token)
    card = found["card"] if found["found"] == "card" else found["items"][0]
    return _open_card(card["reference"], token=token)


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "private", reason="private estate only")
def test_named_card_actions_change_online_charging(station):
    """Block one card and recover another. Leave both decisions for the real restart test."""
    cp = station("CP-1", password=CP1_KEY, ocpp="1.6", **ESTATE_METER)
    reader = os.environ["EMOB_READER_TOKEN"]
    for printed, uid, blocking, reason in (
        ("MOB-1001", KNOWN, True, "lost"),
        ("MOB-1003", BLOCKED, False, "recovered"),
    ):
        card = _find_card(printed, token=reader)
        assert card["blocked"] is not blocking
        proposal = {"reference": card["reference"], "blocked": blocking, "reason": reason}
        _refused(403, lambda proposal=proposal: _desk("/cards/preview", proposal, token=reader))
        _refused(
            403,
            lambda proposal=proposal: _desk(
                "/cards/preview", proposal, origin="https://other.example"
            ),
        )
        review = _desk("/cards/preview", proposal)
        assert review["offline_cache"] == "unchanged"
        assert uid not in json.dumps(review) and TOKEN not in json.dumps(review)
        # Review alone has no charging effect.
        attempt = cp.charge(card=uid, minutes=5)
        if blocking:
            attempt.assert_accepted()
        else:
            attempt.assert_refused("Blocked")
        change = _desk(
            "/cards/confirm", {"operation": review["operation"], "reference": card["reference"]}
        )
        assert change["blocked"] is blocking and change["actor"] == _actor()
        attempt = cp.charge(card=uid, minutes=5)
        if blocking:
            attempt.assert_refused("Blocked")
        else:
            attempt.assert_accepted()


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "replayed", reason="after private provider restart"
)
def test_named_card_actions_survive_provider_restart(station):
    """heute-acts/SR-033. Query the restored owner and charge on its replayed standing."""
    cp = station("CP-1", password=CP1_KEY, ocpp="1.6", **ESTATE_METER)
    for printed, uid, blocked in (("MOB-1001", KNOWN, True), ("MOB-1003", BLOCKED, False)):
        card = _find_card(printed, token=os.environ["EMOB_READER_TOKEN"])
        assert card["blocked"] is blocked and card["history"][0]["actor"] == _actor()
        assert uid not in json.dumps(card)
        attempt = cp.charge(card=uid, minutes=5)
        if blocked:
            attempt.assert_refused("Blocked")
        else:
            attempt.assert_accepted()


def _intake(point, stock, account):
    """An enrolment of `stock` at `point`, under the plan the provider offers there."""
    offer = next(offer for offer in _desk("/contracts")["offers"] if offer["point"] == point)
    return {"account": account, "point": point, "plan": offer["plan"], "stock": stock}


STOCK_CODE = "STOCK-1004"
STOCK_UID = "04AB0000000004"


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "private", reason="private estate only")
def test_enrol_a_stocked_card_at_its_agreed_point(station, onboarded):
    """native-driver-enrolment/SR-303 and native-driver-enrolment/SR-306."""
    intake = _intake("DE*ABC*E00001", STOCK_CODE, "PAYER-FLEET")
    for token, origin in (
        (os.environ["EMOB_READER_TOKEN"], None),
        (TOKEN, "https://other.example"),
    ):
        _refused(
            403,
            lambda token=token, origin=origin: _desk(
                "/contracts/preview", intake, token=token, origin=origin
            ),
        )
    review = _desk("/contracts/preview", intake)
    assert review["offer"]["point"] == "DE*ABC*E00001"
    for secret in (STOCK_UID, STOCK_CODE, TOKEN):
        assert secret not in json.dumps(review)
    cp = station("CP-1", password=CP1_KEY, ocpp="1.6", **ESTATE_METER)
    cp.charge(card=STOCK_UID, minutes=5).assert_refused("Invalid")
    operation = review["operation"]
    assert re.fullmatch(r"[0-9a-f]{64}", operation)
    receipt = _desk("/contracts/confirm", {"operation": operation})
    assert receipt["reference"] == operation and receipt["actor"] == _actor()
    assert STOCK_UID not in json.dumps(receipt) and STOCK_CODE not in json.dumps(receipt)
    assert _desk("/contracts/confirm", {"operation": operation}) == receipt
    usage_start = datetime.fromisoformat(os.environ["EMOB_TEST_USAGE_START"])
    billed = cp.charge(card=STOCK_UID, minutes=5, started_at=usage_start).assert_accepted()
    assert _decision("CP-1", billed.transaction)["billed"]
    # A second driver shares the payer, but has a separate card and agreement.
    second_intake = {**intake, "stock": "STOCK-1005"}
    operation_two = _desk("/contracts/preview", second_intake)["operation"]
    receipt_two = _desk("/contracts/confirm", {"operation": operation_two})
    assert operation_two != operation and receipt_two["account"] == "PAYER-FLEET"
    second = cp.charge(
        card="04AB0000000005", minutes=10, started_at=usage_start + timedelta(hours=1)
    ).assert_accepted()
    refused = cp.charge(
        card="04AB0000000005",
        minutes=5,
        fault="tampered",
        started_at=usage_start + timedelta(hours=2),
    ).assert_accepted()
    assert not _decision("CP-1", refused.transaction)["billed"]
    retail = {
        "period": usage_start.strftime("%Y-%m"),
        "agreements": [operation, operation_two],
        "session_kwh": [str(billed.kwh), str(second.kwh)],
    }
    private = _desk(
        "/contracts/preview", {**intake, "account": "PAYER-PRIVATE", "stock": "STOCK-PRIVATE"}
    )["operation"]
    assert _desk("/contracts/confirm", {"operation": private})["account"] == "PAYER-PRIVATE"
    retail["private_agreement"] = private
    Path(os.environ["EMOB_TEST_INVOICE"]).write_text(json.dumps(retail))
    identity, password = onboarded["2.1"]
    other = station(identity, password=password, ocpp="2.1", **ESTATE_METER)
    other.charge(card=STOCK_UID, minutes=5).assert_refused("Invalid")
    Path(os.environ["EMOB_TEST_AGREEMENT"]).write_text(operation)


# A partner CPO's point in the private estate (run_estate.py), its meter one the estate's
# [[meter_keys]] lists, and the charge its CDR reports.
PARTNER_POINT = "DE*PRT*E00001"
PARTNER_LOCATION = {
    "id": "PRT-1",
    "address": "Ring 2",
    "city": "München",
    "postal_code": "80331",
    "country": "DEU",
    "coordinates": {"latitude": "48.137", "longitude": "11.575"},
    "evse_uid": "PRT-EVSE-1",
    "evse_id": PARTNER_POINT,
    "connector_id": "1",
    "connector_standard": "IEC_62196_T2",
    "connector_format": "SOCKET",
    "connector_power_type": "AC_3_PHASE",
}
PARTNER_METER = {"seed": 2026, "index": 2, "stream": "partner"}
# The partner's 0.357 per kWh, the plan's 0.119 on top.
ROAMED_KWH = Decimal("10")
PARTNER_GROSS = Decimal("3.57")
ROAMED_GROSS = Decimal("4.76")


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "private", reason="private estate only")
def test_a_partner_cpo_pushes_the_signed_record_of_a_drivers_charge():
    """043-roaming-retail-close/SR-030: a driver enrolled at a partner's point
    charges there; the partner authorises the card, gets the agreement's
    reference, and pushes its CDR with the meter's signed values."""
    from emobtest import ocpi

    review = _desk("/contracts/preview", _intake(PARTNER_POINT, "STOCK-ROAM", "PAYER-ROAM"))
    agreement = review["operation"]
    assert _desk("/contracts/confirm", {"operation": agreement})["reference"] == agreement

    roamd = os.environ.get("EMOB_ROAMD", "http://127.0.0.1:9583")
    started = datetime.fromisoformat(os.environ["EMOB_TEST_USAGE_START"]) + timedelta(hours=5)
    records = et.Meter(**PARTNER_METER).charge(ROAMED_KWH, start=started, minutes=30)
    with ocpi.Cpo(party="DE*PRT", name="emobtest partner CPO") as cpo:
        report = cpo.rehearse(f"{roamd}/ocpi/versions", os.environ["EMOB_PARTNER_DE_PRT_TOKEN_A"])
        assert report.passed, report
        info = cpo.authorize("04AB0000000008", location="PRT-1", evse_uid="PRT-EVSE-1")
        assert info["allowed"] == "ALLOWED", info
        assert re.fullmatch(r"A[0-9a-f]{35}", info["authorization_reference"]), info
        status, answer = cpo.push_cdr(
            info,
            PARTNER_LOCATION,
            records,
            start=started,
            minutes=30,
            kwh=ROAMED_KWH,
            gross=PARTNER_GROSS,
        )
        assert status in (200, 201) and answer.get("status_code") == 1000, (
            f"HTTP {status} {answer} {_warnings('roamd')}"
        )
        # A retry of the same document is a duplicate, never a second charge.
        cdrs = cpo.endpoints[("cdrs", "RECEIVER")]
        status, answer = ocpi.call("POST", cdrs, cpo.token_c, cpo.cdrs[-1])
        assert status in (200, 201) and answer.get("status_code") == 1000, answer
    Path(os.environ["EMOB_TEST_ROAMED"]).write_text(
        json.dumps({"period": started.strftime("%Y-%m"), "agreement": agreement})
    )


def _set_point_offer(published):
    form = _desk("/stations/CP-1/form")
    form.update(
        publicly_accessible=published,
        show_price=False,
        fully_renewable=False,
        reason="Publish the local offer" if published else "End the local offer",
    )
    _desk("/stations/CP-1", form, method="PUT")


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "replayed", reason="after private provider restart"
)
def test_native_agreement_survives_restart_and_offer_withdrawal(station):
    """native-driver-enrolment/SR-304. Reopen the same agreement after real replay."""
    operation = Path(os.environ["EMOB_TEST_AGREEMENT"]).read_text()
    reader = os.environ["EMOB_READER_TOKEN"]
    receipt = _desk("/contracts/lookup", {"agreement": operation}, token=reader)
    assert _desk("/contracts/confirm", {"operation": operation}) == receipt
    assert receipt["reference"] == operation and receipt["account"] == "PAYER-FLEET"
    cp = station("CP-1", password=CP1_KEY, ocpp="1.6", **ESTATE_METER)
    usage_start = datetime.fromisoformat(os.environ["EMOB_TEST_USAGE_START"])
    charged = cp.charge(
        card=STOCK_UID, minutes=5, started_at=usage_start + timedelta(hours=3)
    ).assert_accepted()
    retail_path = Path(os.environ["EMOB_TEST_INVOICE"])
    retail = json.loads(retail_path.read_text())
    retail["session_kwh"].append(str(charged.kwh))
    retail_path.write_text(json.dumps(retail))
    # Withdraw publication from the live registry, then present the same physical card again.
    _set_point_offer(False)
    cp.charge(card=STOCK_UID, minutes=5).assert_refused("Invalid")
    cp.charge(card=OTHER, minutes=5).assert_accepted()
    with pytest.raises(urllib.error.HTTPError) as refused:
        _api(
            "/v1/csmsd/stations/CP-1/reservations",
            {"uid": STOCK_UID, "minutes": 5, "reason": "Check withdrawn terms"},
        )
    with refused.value as reply:
        assert reply.code == 422
    assert not cp.reservations

    assert _desk("/contracts/lookup", {"agreement": operation}, token=reader) == receipt


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "closed", reason="after billing cutoff")
def test_close_the_fleet_billing_month():
    """driver-monthly-invoice/SR-305. Check reader, writer and payer boundaries."""
    path = Path(os.environ["EMOB_TEST_INVOICE"])
    expected = json.loads(path.read_text())
    reader = os.environ["EMOB_READER_TOKEN"]
    _refused(
        401,
        lambda: urllib.request.urlopen(os.environ["EMOB_DESKD"] + "/api/accounts", timeout=5),
    )
    accounts = {account["id"] for account in _desk("/accounts")["accounts"]}
    assert accounts == {"PAYER-FLEET", "PAYER-PRIVATE", "PAYER-ROAM"}
    asked = {"account": "PAYER-FLEET", "period": expected["period"]}
    deadline = time.monotonic() + 15
    while True:
        preview = _desk("/months/review", asked, token=reader)
        kinds = [line["kind"] for line in preview["lines"]]
        if kinds.count("session") == len(expected["session_kwh"]):
            break
        if time.monotonic() >= deadline:
            raise AssertionError("The billing owner did not include all verified fleet charges")
        time.sleep(0.15)
    assert kinds.count("monthly") == 2 and preview["state"] == "ready"
    assert {line["agreement"] for line in preview["lines"]} == set(expected["agreements"])
    finance = os.environ["EMOB_CASE_FINANCE_TOKEN"]
    form = {**asked, "review": _desk("/months/review", asked, token=finance)["review"]}
    for credential, origin in ((reader, None), (TOKEN, "https://other.example")):
        _refused(
            403,
            lambda credential=credential, origin=origin: _desk(
                "/months/close", form, token=credential, origin=origin
            ),
        )
    closed = _desk("/months/close", form, token=finance)
    assert closed["state"] == "closed" and closed["currency"] == "EUR"
    payable, net, tax = (Decimal(closed[name]) for name in ("payable", "net", "tax"))
    cents = Decimal("0.01")
    total = sum(
        (Decimal(kwh) * Decimal("0.60") + Decimal("0.30")).quantize(cents, rounding=ROUND_HALF_UP)
        for kwh in expected["session_kwh"]
    ) + 2 * Decimal("5.95")
    assert payable == total
    assert tax == (net * Decimal("0.19")).quantize(cents, rounding=ROUND_HALF_UP)
    assert "PAYER-PRIVATE" not in json.dumps(closed)
    assert _desk("/months/close", form, token=finance) == closed
    expected.update(close=form, payable=str(payable))
    path.write_text(json.dumps(expected))


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "closed", reason="after billing cutoff")
def test_close_the_month_with_the_roamed_line():
    """043-roaming-retail-close SC-001–SC-003: the month bills the partner
    charge at the driver's offer, keeps the partner's claim beside it for
    finance, and hands the payer's account system the driver's price alone
    (test_handover.py reads what arrived)."""
    roamed = json.loads(Path(os.environ["EMOB_TEST_ROAMED"]).read_text())
    reader = os.environ["EMOB_READER_TOKEN"]
    asked = {"account": "PAYER-ROAM", "period": roamed["period"]}
    deadline = time.monotonic() + 15
    while not (preview := _desk("/months/review", asked, token=reader))["lines"]:
        if time.monotonic() >= deadline:
            raise AssertionError(f"no roamed line: {preview}")
        time.sleep(0.15)
    (line,) = preview["lines"]
    assert line["kind"] == "session" and Decimal(line["gross"]) == ROAMED_GROSS
    assert line["cpo"] == "DE*PRT" and Decimal(line["cpo_gross"]) == PARTNER_GROSS, (
        "the partner's claim, beside it"
    )
    assert line["agreement"] == roamed["agreement"]
    finance = os.environ["EMOB_CASE_FINANCE_TOKEN"]
    form = {**asked, "review": _desk("/months/review", asked, token=finance)["review"]}
    closed = _desk("/months/close", form, token=finance)
    assert closed["state"] == "closed"
    assert _desk("/months/close", form, token=finance) == closed, "a repeat close is the same"
    assert Decimal(closed["payable"]) == ROAMED_GROSS, "10 kWh × (0.357 + 0.119), to the cent"


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "reopened", reason="after billing restart"
)
def test_reopen_the_closed_fleet_month():
    """The closed month survives a fresh billing owner. A repeated close closes nothing again."""
    state = json.loads(Path(os.environ["EMOB_TEST_INVOICE"]).read_text())
    asked = {"account": "PAYER-FLEET", "period": state["period"]}
    month = _desk("/months/lookup", asked, token=os.environ["EMOB_FINANCE_TOKEN"])
    assert month["state"] == "closed" and month["payable"] == state["payable"]
    finance = os.environ["EMOB_CASE_FINANCE_TOKEN"]
    assert _desk("/months/close", state["close"], token=finance) == month
    asked["account"] = "PAYER-PRIVATE"
    private = _desk("/months/review", asked, token=finance)
    (fee,) = private["lines"]
    assert fee["kind"] == "monthly" and fee["agreement"] == state["private_agreement"]
    closed = _desk("/months/close", {**asked, "review": private["review"]}, token=finance)
    assert Decimal(closed["payable"]) == Decimal("5.95")


def _provider_decision(uid):
    request = urllib.request.Request(
        os.environ["EMOB_EMPD"] + "/v1/authorize",
        data=json.dumps({"uid": uid, "evse": "DE*ABC*E00001"}).encode(),
        headers={
            "Authorization": "Bearer " + os.environ["EMOB_SERVICE_TOKEN"],
            "Content-Type": "application/json",
        },
    )
    with urllib.request.urlopen(request, timeout=5) as response:
        return json.load(response)


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "lifecycle", reason="after month close")
def test_replace_and_end_one_fleet_agreement():
    """driver-monthly-invoice/SR-306. Retain the sale and payer while retiring each credential."""
    path = Path(os.environ["EMOB_TEST_INVOICE"])
    invoice = json.loads(path.read_text())
    agreement = invoice["agreements"][0]
    original = _provider_decision(STOCK_UID)
    assert original["status"] == "Accepted"
    for change in ("replace", "end"):
        asked = {"agreement": agreement, "action": change}
        if change == "replace":
            asked["stock"] = "STOCK-1006"
        _refused(
            403,
            lambda asked=asked: _desk(
                "/contracts/change/preview", asked, token=os.environ["EMOB_READER_TOKEN"]
            ),
        )
        review = _desk("/contracts/change/preview", asked)
        assert review["account"] == "PAYER-FLEET" and "04AB0000000006" not in json.dumps(review)
        reviewed = {"agreement": agreement, "operation": review["operation"]}
        done = _desk("/contracts/change/confirm", reviewed)
        assert done == _desk("/contracts/change/confirm", reviewed)
        assert _provider_decision(STOCK_UID)["status"] != "Accepted"
        new = _provider_decision("04AB0000000006")
        if change == "replace":
            assert new["status"] == "Accepted"
            assert new["retail"] == original["retail"]
            assert new["token"]["contract_id"] == original["token"]["contract_id"]
        else:
            assert new["status"] != "Accepted"
        receipt = _desk("/contracts/lookup", {"agreement": agreement})
        assert receipt["account"] == "PAYER-FLEET" and receipt["reference"] == agreement
        assert receipt["change"]["action"] == change
    assert _provider_decision("04AB0000000005")["status"] == "Accepted"


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "retired", reason="after provider replay")
def test_retired_fleet_credentials_stay_retired():
    assert _provider_decision(STOCK_UID)["status"] != "Accepted"
    assert _provider_decision("04AB0000000006")["status"] != "Accepted"
    assert _provider_decision("04AB0000000005")["status"] == "Accepted"
    state = json.loads(Path(os.environ["EMOB_TEST_INVOICE"]).read_text())
    month = _desk(
        "/months/lookup",
        {"account": "PAYER-FLEET", "period": state["period"]},
        token=os.environ["EMOB_FINANCE_TOKEN"],
    )
    assert month["payable"] == state["payable"], "the closed month stands"
