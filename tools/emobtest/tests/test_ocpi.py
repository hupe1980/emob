"""`emobtest ocpi emsp` against a partner CPO platform played here: the
handshake, the module reads, the pushes it takes, and the refusals."""

import json
import secrets
import threading
import time
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

import pytest

from emobtest import ocpi


class Partner:
    """A CPO platform as small as OCPI allows: it registers whoever brings
    Token A, reaches back with the Token B it was given, and answers Token C."""

    def __init__(self, locations: list | None = None, tariffs: list | None = None) -> None:
        self.locations = locations or []
        self.tariffs = tariffs or []
        self.commands: list[dict] = []
        self.cards: list[dict] = []
        self.token_a = secrets.token_urlsafe(12)
        self.token_c = secrets.token_urlsafe(12)
        self.theirs: dict = {}
        self.registered = False
        self._server = ThreadingHTTPServer(("127.0.0.1", 0), self._handler())
        self.base = f"http://127.0.0.1:{self._server.server_address[1]}"
        threading.Thread(target=self._server.serve_forever, daemon=True).start()

    def close(self) -> None:
        self._server.shutdown()
        self._server.server_close()

    def _handler(self):
        partner = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def _token(self):
                return ocpi._token_of(self)

            def _ok(self, data, status=200):
                ocpi._answer(self, data, status=status)

            def do_GET(self):
                if self._token() not in (partner.token_a, partner.token_c):
                    return ocpi._answer(self, None, status=401, code=2000)
                path = self.path.split("?")[0]
                if path == "/versions":
                    return self._ok([{"version": "2.3.0", "url": f"{partner.base}/2.3.0"}])
                if path == "/2.3.0":
                    modules = (
                        ("credentials", "RECEIVER"),
                        ("locations", "SENDER"),
                        ("tariffs", "SENDER"),
                        ("tokens", "RECEIVER"),
                        ("commands", "RECEIVER"),
                        ("sessions", "SENDER"),
                        ("cdrs", "SENDER"),
                    )
                    endpoints = [
                        {"identifier": i, "role": r, "url": f"{partner.base}/2.3.0/{i}"}
                        for i, r in modules
                    ]
                    return self._ok({"version": "2.3.0", "endpoints": endpoints})
                if path == "/2.3.0/locations":
                    return self._ok(partner.locations)
                if path == "/2.3.0/tariffs":
                    return self._ok(partner.tariffs)
                ocpi._answer(self, None, status=404, code=2000)

            def do_POST(self):
                length = int(self.headers.get("Content-Length") or 0)
                if self.path.startswith("/2.3.0/commands/") and self._token() == partner.token_c:
                    command = json.loads(self.rfile.read(length))
                    partner.commands.append(command)
                    self._ok({"result": "ACCEPTED", "timeout": 30})
                    result = {"result": "ACCEPTED"}
                    url, token_b = command["response_url"], partner.theirs["token"]
                    threading.Thread(
                        target=ocpi.call, args=("POST", url, token_b, result), daemon=True
                    ).start()
                    return None
                if self._token() != partner.token_a:
                    return ocpi._answer(self, None, status=401, code=2000)
                partner.theirs = json.loads(self.rfile.read(length))
                status, _ = ocpi.call("GET", partner.theirs["url"], partner.theirs["token"])
                if status != 200:
                    return ocpi._answer(self, None, status=400, code=3001)
                partner.registered = True
                role = {"role": "CPO", "country_code": "NL", "party_id": "TNM"}
                self._ok(
                    {"token": partner.token_c, "url": f"{partner.base}/versions", "roles": [role]}
                )

            def do_PUT(self):
                if self._token() != partner.token_c or "/2.3.0/tokens/" not in self.path:
                    return ocpi._answer(self, None, status=401, code=2000)
                length = int(self.headers.get("Content-Length") or 0)
                partner.cards.append(json.loads(self.rfile.read(length)))
                return self._ok(None)

            def do_DELETE(self):
                if self._token() != partner.token_c:
                    return ocpi._answer(self, None, status=401, code=2000)
                partner.registered = False
                self._ok(None)

        return Handler

    def push(self, emsp: ocpi.Emsp, uid: str) -> None:
        """What the partner's stations report once a card charged."""
        while emsp.token_c is None:
            time.sleep(0.02)
        partner_token = self.theirs["token"]  # Token B, which the eMSP handed over
        sessions = f"{emsp.base}/2.3.0/sessions/NL/TNM/S1"
        cdr_token = {"uid": uid, "type": "RFID", "contract_id": "DE-EMT-C1"}
        ocpi.call("PUT", sessions, partner_token, {"id": "S1", "cdr_token": cdr_token, "kwh": 0})
        ocpi.call("PATCH", sessions, partner_token, {"kwh": 12.5})
        cdr = {
            "id": "CDR1",
            "start_date_time": "2026-12-03T10:00:00Z",
            "end_date_time": "2026-12-03T10:40:00Z",
            "cdr_token": cdr_token,
            "cdr_location": {"id": "LOC1"},
            "currency": "EUR",
            "total_cost": {"excl_vat": "6.25"},
            "total_energy": 12.5,
            "charging_periods": [],
            "last_updated": "2026-12-03T10:41:00Z",
        }
        ocpi.call("POST", f"{emsp.base}/2.3.0/cdrs", partner_token, cdr)


def test_an_emsp_registers_takes_the_pushes_and_leaves():
    partner = Partner()
    try:
        with ocpi.Emsp(cards={"04A1B2": True}) as emsp:
            threading.Thread(target=partner.push, args=(emsp, "04A1B2"), daemon=True).start()
            report = emsp.rehearse(f"{partner.base}/versions", partner.token_a, wait=1.0)
        assert report.passed, report
        assert emsp.sessions["S1"]["kwh"] == 12.5
        assert emsp.cdrs[0]["id"] == "CDR1"
        assert not partner.registered, "the rehearsal unregisters unless asked to stay"
        assert [c["uid"] for c in partner.cards] == ["04A1B2"], "its cards were pushed"
    finally:
        partner.close()


def test_a_wrong_token_a_stops_at_the_versions():
    partner = Partner()
    try:
        with ocpi.Emsp() as emsp:
            report = emsp.rehearse(f"{partner.base}/versions", "not-it")
        assert not report.passed
        assert "HTTP 401" in str(report) and len(report.steps) == 1
    finally:
        partner.close()


def test_only_token_b_reaches_the_emsp():
    with ocpi.Emsp(cards={"04A1B2": True, "04FFEE": False}) as emsp:
        status, _ = ocpi.call("GET", f"{emsp.base}/2.3.0/tokens", "guessed")
        assert status == 401
        status, page = ocpi.call("GET", f"{emsp.base}/2.3.0/tokens", emsp.token_b)
        assert status == 200 and [t["valid"] for t in page["data"]] == [True, False]
        _, info = ocpi.call("POST", f"{emsp.base}/2.3.0/tokens/04FFEE/authorize", emsp.token_b, {})
        assert info["data"]["allowed"] == "BLOCKED"
        _, info = ocpi.call("POST", f"{emsp.base}/2.3.0/tokens/0000/authorize", emsp.token_b, {})
        assert info["status_code"] == 2004


def test_the_probe_names_what_the_partner_lacks():
    partner = Partner()
    try:
        report = ocpi.probe_partner(f"{partner.base}/versions", partner.token_a)
        assert report.passed, report
        assert not partner.registered, "a probe registers nothing"
    finally:
        partner.close()


TARIFF = {
    "id": "T1",
    "currency": "EUR",
    "elements": [{"price_components": [{"type": "ENERGY", "price": 0.49, "step_size": 1}]}],
}


def location(id_: str, **overrides) -> dict:
    complete = {
        "id": id_,
        "address": "Hauptstraße 1",
        "city": "Berlin",
        "country": "DEU",
        "coordinates": {"latitude": "52.52", "longitude": "13.40"},
        "time_zone": "Europe/Berlin",
        "evses": [
            {
                "uid": "DE*EMB*E0001",
                "status": "AVAILABLE",
                "connectors": [
                    {
                        "id": "1",
                        "standard": "IEC_62196_T2_COMBO",
                        "format": "CABLE",
                        "power_type": "DC",
                        "max_voltage": 1000,
                        "max_amperage": 150,
                        "tariff_ids": ["T1"],
                    }
                ],
            }
        ],
    }
    return complete | overrides


def test_a_location_is_judged_as_a_drivers_app_needs_it():
    partner = Partner(
        locations=[location("GOOD"), location("BAD", country="DE", coordinates=None)],
        tariffs=[TARIFF],
    )
    try:
        with ocpi.Emsp() as emsp:
            report = emsp.rehearse(f"{partner.base}/versions", partner.token_a)
        text = str(report)
        assert "✓ location GOOD is complete" in text
        assert "✗ location BAD is complete" in text
        assert "no coordinates" in text and "alpha-3" in text
        assert "✓ tariff T1 prices something" in text
    finally:
        partner.close()


def test_a_charge_started_by_command_is_accepted_and_its_result_arrives():
    partner = Partner(locations=[location("GOOD")], tariffs=[TARIFF])
    try:
        with ocpi.Emsp(cards={"04A1B2": True}) as emsp:
            report = emsp.rehearse(
                f"{partner.base}/versions", partner.token_a, wait=0.5, start="DE*EMB*E0001"
            )
        text = str(report)
        assert "✓ START_SESSION is accepted" in text, text
        assert "✓ the station's answer arrived" in text, text
        assert partner.commands[0]["token"]["uid"] == "04A1B2"
        assert partner.commands[0]["location_id"] == "GOOD"
    finally:
        partner.close()


def test_a_cdr_carries_its_amounts_as_the_decimals_they_are():
    body = ocpi._encode({"total_energy": Decimal("10.125"), "taxes": [Decimal("0.62")]})
    assert body == b'{"total_energy": 10.125, "taxes": [0.62]}'


def test_a_cpo_that_has_not_registered_pushes_nothing():
    with ocpi.Cpo(party="DE*PRT") as cpo, pytest.raises(RuntimeError, match="rehearse first"):
        cpo.authorize("04A1B2", location="L1", evse_uid="E1")


def test_a_platform_speaks_only_the_version_it_is_told():
    partner = Partner()
    try:
        with ocpi.Emsp(version="2.2.1") as emsp:
            report = emsp.rehearse(f"{partner.base}/versions", partner.token_a)
        assert not report.passed and "offers ['2.3.0']" in str(report)
        assert not partner.registered
    finally:
        partner.close()
    with pytest.raises(ValueError, match=r"2\.3\.0 and 2\.2\.1, not 2\.0"):
        ocpi.Cpo(version="2.0")
