"""OCPI rehearsals for a roaming partnership, with either side played here.

`emobtest ocpi cpo` plays a CPO against emob: it serves its own versions and
credentials so emob can reach back, registers with emob's Token A, reads emob's
tokens, asks a real-time authorisation, and reports a session. In pytest it
also authorises a card at one of its points and pushes the charge's CDR with
a meter's signed values and the reference emob gave it.

`emobtest ocpi emsp` plays an eMSP against a CPO — a partner's platform, or
emob's own CPO side: it registers with the CPO's Token A, reads and judges its
locations and tariffs, offers its own cards (list and real-time authorisation),
takes the sessions, CDRs, location and tariff pushes while it waits, can start
a charge by command, and unregisters. With `--probe` it only reads the
versions and modules. Every step that fails names the OCPI clause it broke.
Either side speaks the newest of 2.3.0 and 2.2.1 the other offers, or the one
`version` names.

    from emobtest.ocpi import Cpo, Emsp
    with Cpo(party="NL*TNM") as cpo:
        report = cpo.rehearse("http://127.0.0.1:9583/ocpi/versions", token_a)
        assert report.passed, report
    with Emsp(cards={"04A1B2": True, "04FFEE": False}) as emsp:
        report = emsp.rehearse("https://ocpi.partner.example/versions", token_a, wait=600)

Only the standard library: a partner runs this without building anything.
"""

from __future__ import annotations

import base64
import json
import re
import secrets
import threading
import time
import urllib.error
import urllib.request
from dataclasses import dataclass, field
from datetime import UTC, datetime, timedelta
from decimal import Decimal
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

SPOKEN = ("2.3.0", "2.2.1")


def _speaking(version: str | None) -> tuple[str, ...]:
    """The versions a platform speaks: `version` alone, or every one."""
    if version is None:
        return SPOKEN
    if version not in SPOKEN:
        raise ValueError(f"emobtest speaks OCPI {' and '.join(SPOKEN)}, not {version}")
    return (version,)


def _now() -> str:
    return datetime.now(UTC).strftime("%Y-%m-%dT%H:%M:%SZ")


def _header(token: str) -> str:
    return "Token " + base64.b64encode(token.encode()).decode()


def _encode(body: object) -> bytes:
    """JSON in which a `Decimal` is the number it is, never a float's."""

    def exact(value: object) -> str:
        if isinstance(value, Decimal):
            return "\x00" + format(value, "f")
        raise TypeError(f"{type(value).__name__} is not JSON")

    text = json.dumps(body, default=exact)
    return re.sub(r'"\\u0000(-?[0-9.]+)"', r"\1", text).encode()


def call(method: str, url: str, token: str, body: object | None = None) -> tuple[int, dict]:
    """One OCPI request: the HTTP status and the decoded envelope."""
    data = None if body is None else _encode(body)
    request = urllib.request.Request(url, data=data, method=method)
    request.add_header("Authorization", _header(token))
    request.add_header("X-Request-ID", secrets.token_hex(8))
    request.add_header("X-Correlation-ID", secrets.token_hex(8))
    if data is not None:
        request.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=10) as response:
            return response.status, json.loads(response.read() or b"{}")
    except urllib.error.HTTPError as error:
        with error:
            try:
                return error.code, json.loads(error.read() or b"{}")
            except ValueError:
                return error.code, {}


@dataclass
class Report:
    """What a rehearsal found: one line per step, failures first."""

    steps: list[tuple[str, bool, str]] = field(default_factory=list)

    def check(self, step: str, ok: bool, detail: str = "") -> bool:
        self.steps.append((step, ok, detail))
        return ok

    @property
    def passed(self) -> bool:
        return all(ok for _, ok, _ in self.steps)

    def __str__(self) -> str:
        return "\n".join(
            f"{'✓' if ok else '✗'} {step}{' — ' + d if d else ''}" for step, ok, d in self.steps
        )


def _answer(
    handler: BaseHTTPRequestHandler,
    data: object,
    status: int = 200,
    code: int = 1000,
    message: str | None = None,
    headers: dict[str, str] | None = None,
) -> None:
    envelope: dict = {"data": data, "status_code": code, "timestamp": _now()}
    if message:
        envelope["status_message"] = message
    body = json.dumps(envelope).encode()
    handler.send_response(status)
    handler.send_header("Content-Type", "application/json")
    handler.send_header("Content-Length", str(len(body)))
    for name, value in (headers or {}).items():
        handler.send_header(name, value)
    handler.end_headers()
    handler.wfile.write(body)


def _token_of(handler: BaseHTTPRequestHandler) -> str | None:
    header = handler.headers.get("Authorization", "")
    if not header.startswith("Token "):
        return None
    raw = header[len("Token ") :]
    try:
        return base64.b64decode(raw, validate=True).decode()
    except ValueError:
        return raw


def _endpoints(details: dict) -> dict[tuple[str, str], str]:
    return {
        (e.get("identifier"), e.get("role")): e.get("url")
        for e in (details.get("data") or {}).get("endpoints", [])
    }


def _choose(speaks: tuple[str, ...], offered: list[dict]) -> dict | None:
    """The newest version of `speaks` that is on offer."""
    return next((v for ours in speaks for v in offered if v.get("version") == ours), None)


class Cpo:
    """A CPO's OCPI platform on loopback: versions, details and credentials,
    enough for emob to reach back during a registration."""

    def __init__(
        self,
        party: str = "NL*TNM",
        name: str = "emobtest CPO",
        version: str | None = None,
    ) -> None:
        self.speaks = _speaking(version)
        self.country, self.party_id = party.split("*")
        self.name = name
        self.token_b = secrets.token_urlsafe(24)
        self.token_c: str | None = None
        self.version = self.speaks[0]
        self.endpoints: dict[tuple[str, str], str] = {}
        self.cdrs: list[dict] = []
        self._server = ThreadingHTTPServer(("127.0.0.1", 0), self._handler())
        self.base = f"http://127.0.0.1:{self._server.server_address[1]}/ocpi"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> Cpo:
        self._thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self._server.shutdown()
        self._server.server_close()

    @property
    def versions_url(self) -> str:
        return f"{self.base}/versions"

    def credentials(self) -> dict:
        return {
            "token": self.token_b,
            "url": self.versions_url,
            "roles": [
                {
                    "role": "CPO",
                    "country_code": self.country,
                    "party_id": self.party_id,
                    "business_details": {"name": self.name},
                }
            ],
        }

    def _handler(self) -> type[BaseHTTPRequestHandler]:
        cpo = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_: object) -> None:
                pass

            def _send(self, data: object) -> None:
                _answer(self, data)

            def do_GET(self) -> None:
                version = cpo.version
                if self.path.endswith("/versions"):
                    self._send([{"version": version, "url": f"{cpo.base}/{version}"}])
                elif self.path.endswith(f"/{version}"):
                    self._send(
                        {
                            "version": version,
                            "endpoints": [
                                {
                                    "identifier": "credentials",
                                    "role": "RECEIVER",
                                    "url": f"{cpo.base}/{version}/credentials",
                                },
                                {
                                    "identifier": "tokens",
                                    "role": "RECEIVER",
                                    "url": f"{cpo.base}/{version}/tokens",
                                },
                            ],
                        }
                    )
                elif self.path.endswith("/credentials"):
                    self._send(cpo.credentials())
                else:
                    self.send_error(404)

        return Handler

    def rehearse(
        self,
        versions: str,
        token_a: str,
        *,
        allowed: str | None = None,
        blocked: str | None = None,
    ) -> Report:
        """Register with emob, read its tokens, authorise, report a session."""
        report = Report()
        status, answer = call("GET", versions, token_a)
        offered = answer.get("data") or []
        chosen = _choose(self.speaks, offered)
        if chosen is not None:
            self.version = chosen["version"]
        if not report.check(
            "versions (§ credentials: GET versions with Token A)",
            status == 200 and chosen is not None,
            f"HTTP {status}, offers {[v.get('version') for v in offered]}",
        ):
            return report
        status, details = call("GET", chosen["url"], token_a)
        endpoints = {
            (e["identifier"], e["role"]): e["url"]
            for e in (details.get("data") or {}).get("endpoints", [])
        }
        self.endpoints = endpoints
        has_credentials = ("credentials", "SENDER") in endpoints or (
            "credentials",
            "RECEIVER",
        ) in endpoints
        if not report.check(
            "version details (§ version details: credentials, tokens SENDER, sessions RECEIVER)",
            status == 200 and has_credentials,
            f"{sorted(endpoints)}",
        ):
            return report
        credentials = endpoints.get(("credentials", "SENDER")) or endpoints.get(
            ("credentials", "RECEIVER")
        )
        status, theirs = call("POST", credentials, token_a, self.credentials())
        token_c = (theirs.get("data") or {}).get("token")
        if not report.check(
            "registration (§ credentials: POST with Token B returns Token C)",
            status in (200, 201) and bool(token_c),
            f"HTTP {status} {theirs.get('status_message', '')}".strip(),
        ):
            return report
        self.token_c = token_c
        tokens = endpoints.get(("tokens", "SENDER"))
        if report.check("tokens module offered (§ mod_tokens: eMSP SENDER)", bool(tokens)):
            status, page = call("GET", f"{tokens}?limit=10", token_c)
            listed = page.get("data") or []
            report.check(
                "token list (§ mod_tokens: GET with Token C, paged)",
                status == 200 and isinstance(listed, list),
                f"HTTP {status}, {len(listed)} token(s)",
            )
            for uid, want in ((allowed, "ALLOWED"), (blocked, "BLOCKED")):
                if uid is None:
                    continue
                status, info = call("POST", f"{tokens}/{uid}/authorize", token_c, {})
                got = (info.get("data") or {}).get("allowed")
                report.check(
                    f"real-time authorisation of {uid} is {want} (§ mod_tokens: POST authorize)",
                    status == 200 and got == want,
                    f"HTTP {status}, {got}",
                )
        sessions = endpoints.get(("sessions", "RECEIVER"))
        if report.check("sessions module offered (§ mod_sessions: eMSP RECEIVER)", bool(sessions)):
            session_id = "EMOBTEST-" + secrets.token_hex(4).upper()
            target = f"{sessions}/{self.country}/{self.party_id}/{session_id}"
            body = {
                "country_code": self.country,
                "party_id": self.party_id,
                "id": session_id,
                "start_date_time": _now(),
                "kwh": 0,
                "cdr_token": {
                    "country_code": self.country,
                    "party_id": self.party_id,
                    "uid": allowed or "EMOBTEST0000",
                    "type": "RFID",
                    "contract_id": "EMOBTEST",
                },
                "auth_method": "WHITELIST",
                "location_id": "EMOBTEST-LOC",
                "evse_uid": "EMOBTEST-EVSE",
                "connector_id": "1",
                "currency": "EUR",
                "status": "ACTIVE",
                "last_updated": _now(),
            }
            status, answer = call("PUT", target, token_c, body)
            report.check(
                "session reported (§ mod_sessions: PUT)",
                status in (200, 201),
                f"HTTP {status} {answer.get('status_message', '')}".strip(),
            )
            status, answer = call("PATCH", target, token_c, {"kwh": 7.5, "last_updated": _now()})
            report.check(
                "session updated (§ mod_sessions: PATCH)",
                status == 200,
                f"HTTP {status} {answer.get('status_message', '')}".strip(),
            )
        return report

    def _registered(self, module: str, role: str) -> str:
        url = self.endpoints.get((module, role))
        if not (self.token_c and url):
            raise RuntimeError(f"not registered with a {module} {role}: rehearse first")
        return url

    def authorize(self, uid: str, *, location: str, evse_uid: str) -> dict:
        """Ask in real time whether card `uid` may charge at this CPO's EVSE
        `evse_uid` (§ mod_tokens: POST authorize with LocationReferences);
        the AuthorizationInfo, whose `token` and `authorization_reference` the
        charge's CDR carries."""
        tokens = self._registered("tokens", "SENDER")
        where = {"location_id": location, "evse_uids": [evse_uid]}
        status, answer = call("POST", f"{tokens}/{uid}/authorize", self.token_c, where)
        if status != 200 or not answer.get("data"):
            raise RuntimeError(f"authorize: HTTP {status} {answer.get('status_message', '')}")
        return answer["data"]

    def push_cdr(
        self,
        authorized: dict,
        location: dict,
        records: list[str],
        *,
        start: datetime,
        minutes: int,
        kwh: Decimal,
        gross: Decimal,
        vat: Decimal = Decimal("19"),
    ) -> tuple[int, dict]:
        """Push the CDR of a charge `authorize` allowed (§ mod_cdrs: POST to
        the Receiver): `location` is the OCPI CdrLocation, `records` the
        meter's signed OCMF records, `gross` what this CPO charges, VAT
        included. It echoes the token and `authorization_reference`. The HTTP
        status and the envelope; the CDR is kept in `cdrs`."""
        url = self._registered("cdrs", "RECEIVER")
        stamp = "%Y-%m-%dT%H:%M:%SZ"
        start = start.astimezone(UTC)
        net = (gross / (1 + vat / 100)).quantize(Decimal("0.01"))
        price = {
            "before_taxes": net,
            "taxes": [{"name": "VAT", "percentage": vat, "amount": gross - net}],
        }
        if self.version == "2.2.1":
            price = {"excl_vat": net, "incl_vat": gross}
        token = authorized["token"]
        last = len(records) - 1
        cdr = {
            "country_code": self.country,
            "party_id": self.party_id,
            "id": "EMOBTEST-" + secrets.token_hex(4).upper(),
            "start_date_time": start.strftime(stamp),
            "end_date_time": (start + timedelta(minutes=minutes)).strftime(stamp),
            "cdr_token": {k: token[k] for k in ("country_code", "party_id", "uid", "type")}
            | {"contract_id": token["contract_id"]},
            "auth_method": "AUTH_REQUEST",
            "authorization_reference": authorized.get("authorization_reference"),
            "cdr_location": location,
            "currency": "EUR",
            "charging_periods": [
                {
                    "start_date_time": start.strftime(stamp),
                    "dimensions": [{"type": "ENERGY", "volume": kwh}],
                }
            ],
            "signed_data": {
                "encoding_method": "OCMF",
                "signed_values": [
                    {
                        "nature": "Start" if i == 0 else "End" if i == last else "Intermediate",
                        "plain_data": record,
                        "signed_data": record,
                    }
                    for i, record in enumerate(records)
                ],
            },
            "total_cost": price,
            "total_energy": kwh,
            "total_energy_cost": price,
            "total_time": (Decimal(minutes) / 60).quantize(Decimal("0.000001")),
            "last_updated": _now(),
        }
        self.cdrs.append(cdr)
        return call("POST", url, self.token_c, cdr)


class Emsp:
    """An eMSP's OCPI platform: versions, credentials, its own cards (Tokens
    sender) and a Sessions and CDRs receiver, for a partner CPO to register
    with and push to — emob itself not running.

    `cards` maps a card UID to whether it may charge; a UID in `refuses` is a
    valid card answered `NOT_ALLOWED` in real time. A partner reaches this
    platform at `public_url` when it is not on this machine: bind `listen` to
    an interface it can reach and put TLS in front, as OCPI requires.
    """

    def __init__(
        self,
        party: str = "DE*EMT",
        name: str = "emobtest eMSP",
        cards: dict[str, bool] | None = None,
        listen: tuple[str, int] = ("127.0.0.1", 0),
        public_url: str | None = None,
        whitelist: str = "ALLOWED",
        version: str | None = None,
    ) -> None:
        self.speaks = _speaking(version)
        self.country, self.party_id = party.split("*")
        self.name = name
        self.cards = dict(cards or {"EMOBTEST0001": True, "EMOBTEST0002": False})
        self.whitelist = whitelist
        self.refuses: set[str] = set()
        self.authorised: list[str] = []
        self.locations: dict[str, dict] = {}
        self.statuses: list[dict] = []
        self.tariffs: dict[str, dict] = {}
        self.results: dict[str, dict] = {}
        self.credentials_url: str | None = None
        self.token_b = secrets.token_urlsafe(24)
        self.token_c: str | None = None
        self.version = self.speaks[0]
        self.sessions: dict[str, dict] = {}
        self.cdrs: list[dict] = []
        self.refused: list[str] = []
        self._server = ThreadingHTTPServer(listen, self._handler())
        port = self._server.server_address[1]
        self.base = (public_url or f"http://{listen[0]}:{port}").rstrip("/") + "/ocpi"
        self._thread = threading.Thread(target=self._server.serve_forever, daemon=True)

    def __enter__(self) -> Emsp:
        self._thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self._server.shutdown()
        self._server.server_close()

    @property
    def versions_url(self) -> str:
        return f"{self.base}/versions"

    def credentials(self) -> dict:
        return {
            "token": self.token_b,
            "url": self.versions_url,
            "roles": [
                {
                    "role": "EMSP",
                    "country_code": self.country,
                    "party_id": self.party_id,
                    "business_details": {"name": self.name},
                }
            ],
        }

    def token(self, uid: str) -> dict:
        return {
            "country_code": self.country,
            "party_id": self.party_id,
            "uid": uid,
            "type": "RFID",
            "contract_id": f"{self.country}-{self.party_id}-C{uid[-8:]:0>8}",
            "issuer": self.name,
            "valid": self.cards[uid],
            "whitelist": self.whitelist,
            "last_updated": _now(),
        }

    def _handler(self) -> type[BaseHTTPRequestHandler]:
        emsp = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_: object) -> None:
                pass

            def _admitted(self) -> bool:
                if _token_of(self) == emsp.token_b:
                    return True
                emsp.refused.append(f"{self.command} {self.path}: not Token B")
                _answer(self, None, status=401, code=2000, message="unknown token")
                return False

            def _body(self) -> dict:
                length = int(self.headers.get("Content-Length") or 0)
                try:
                    return json.loads(self.rfile.read(length) or b"{}")
                except ValueError:
                    return {}

            def do_GET(self) -> None:
                if not self._admitted():
                    return
                path, version = self.path.split("?")[0], emsp.version
                if path.endswith("/versions"):
                    _answer(self, [{"version": version, "url": f"{emsp.base}/{version}"}])
                elif path.endswith(f"/{version}"):
                    url = f"{emsp.base}/{version}"
                    _answer(
                        self,
                        {
                            "version": version,
                            "endpoints": [
                                {"identifier": i, "role": r, "url": f"{url}/{i}"}
                                for i, r in (
                                    ("credentials", "SENDER"),
                                    ("credentials", "RECEIVER"),
                                    ("tokens", "SENDER"),
                                    ("sessions", "RECEIVER"),
                                    ("cdrs", "RECEIVER"),
                                    ("locations", "RECEIVER"),
                                    ("tariffs", "RECEIVER"),
                                    ("commands", "SENDER"),
                                )
                            ],
                        },
                    )
                elif path.endswith("/credentials"):
                    _answer(self, emsp.credentials())
                elif path.endswith("/tokens"):
                    tokens = [emsp.token(uid) for uid in emsp.cards]
                    _answer(self, tokens, headers={"X-Total-Count": str(len(tokens))})
                elif "/sessions/" in path:
                    session = emsp.sessions.get(path.rsplit("/", 1)[-1])
                    if session is None:
                        _answer(self, None, status=404, code=2003, message="unknown session")
                    else:
                        _answer(self, session)
                else:
                    _answer(self, None, status=404, code=2000, message="no such module")

            def do_POST(self) -> None:
                if not self._admitted():
                    return
                path = self.path.split("?")[0]
                body = self._body()
                if path.endswith("/authorize") and "/tokens/" in path:
                    uid = path.split("/tokens/")[1].split("/")[0]
                    if uid not in emsp.cards:
                        _answer(self, None, code=2004, message="unknown token")
                        return
                    emsp.authorised.append(uid)
                    allowed = "ALLOWED" if emsp.cards[uid] else "BLOCKED"
                    if uid in emsp.refuses:
                        allowed = "NOT_ALLOWED"
                    reference = f"EMOBTEST-{secrets.token_hex(4).upper()}"
                    _answer(
                        self,
                        {
                            "allowed": allowed,
                            "token": emsp.token(uid),
                            "authorization_reference": reference,
                        },
                    )
                elif "/commands/" in path:
                    emsp.results[path.rsplit("/", 1)[-1]] = body
                    _answer(self, None)
                elif path.endswith("/cdrs"):
                    emsp.cdrs.append(body)
                    where = f"{emsp.base}/{emsp.version}/cdrs/{body.get('id', len(emsp.cdrs))}"
                    _answer(self, None, status=201, headers={"Location": where})
                else:
                    _answer(self, None, status=404, code=2000, message="no such module")

            def do_PUT(self) -> None:
                if not self._admitted():
                    return
                body = self._body()
                path = self.path.split("?")[0]
                if "/sessions/" in path:
                    emsp.sessions[path.rsplit("/", 1)[-1]] = body
                    _answer(self, None)
                elif "/locations/" in path:
                    emsp.locations[path.rsplit("/", 1)[-1]] = body
                    _answer(self, None)
                elif "/tariffs/" in path:
                    emsp.tariffs[path.rsplit("/", 1)[-1]] = body
                    _answer(self, None)
                else:
                    _answer(self, None, status=404, code=2000, message="no such module")

            def do_PATCH(self) -> None:
                if not self._admitted():
                    return
                if "/locations/" in self.path:
                    patch = self._body()
                    patch["_path"] = self.path.split("?")[0]
                    emsp.statuses.append(patch)
                    _answer(self, None)
                    return
                session = emsp.sessions.get(self.path.rsplit("/", 1)[-1])
                if "/sessions/" not in self.path or session is None:
                    _answer(self, None, status=404, code=2003, message="PUT the session first")
                    return
                session.update(self._body())
                _answer(self, None)

        return Handler

    def rehearse(
        self,
        versions: str,
        token_a: str,
        *,
        wait: float = 0,
        keep: bool = False,
        start: str | None = None,
    ) -> Report:
        """Register with the partner, read and judge what a CPO offers, start
        a charge at EVSE `start` by command, take what it pushes for `wait`
        seconds, and unregister unless `keep`."""
        report = Report()
        status, answer = call("GET", versions, token_a)
        offered = answer.get("data") or []
        chosen = _choose(self.speaks, offered)
        if not report.check(
            "versions (§ versions: GET with Token A, a version both speak)",
            status == 200 and chosen is not None,
            f"HTTP {status}, offers {[v.get('version') for v in offered]}",
        ):
            return report
        self.version = chosen["version"]
        status, details = call("GET", chosen["url"], token_a)
        endpoints = _endpoints(details)
        credentials = endpoints.get(("credentials", "RECEIVER")) or endpoints.get(
            ("credentials", "SENDER")
        )
        if not report.check(
            "version details (§ version details: a credentials endpoint)",
            status == 200 and bool(credentials),
            f"HTTP {status}, {sorted(endpoints)}",
        ):
            return report
        status, theirs = call("POST", credentials, token_a, self.credentials())
        data = theirs.get("data") or {}
        token_c = data.get("token")
        if not report.check(
            "registration (§ credentials: POST with Token B returns Token C)",
            status in (200, 201) and bool(token_c),
            f"HTTP {status} {theirs.get('status_message', '')}".strip(),
        ):
            return report
        self.token_c = token_c
        self.credentials_url = credentials
        roles = {r.get("role") for r in data.get("roles", [])}
        report.check(
            "the partner registers as a CPO (§ credentials: roles)",
            "CPO" in roles,
            f"roles {sorted(r for r in roles if r)}",
        )
        status, details = call("GET", data.get("url") or versions, token_c)
        report.check(
            "the partner answers Token C (§ credentials: Token C after registration)",
            status == 200,
            f"HTTP {status}",
        )
        read: dict[str, list] = {}
        for module, why in (
            ("tariffs", "what this eMSP's drivers pay"),
            ("locations", "where they charge"),
        ):
            url = endpoints.get((module, "SENDER"))
            if report.check(f"{module} SENDER offered: {why}", bool(url)):
                status, page = call("GET", f"{url}?limit=100", token_c)
                listed = page.get("data")
                read[module] = listed if isinstance(listed, list) else []
                report.check(
                    f"{module} list (§ mod_{module}: GET with Token C, paged)",
                    status == 200 and isinstance(listed, list),
                    f"HTTP {status}, {len(listed or [])} item(s)",
                )
        _judge_tariffs(report, read.get("tariffs", []))
        _judge_locations(report, read.get("locations", []), read.get("tariffs"))
        receiver = endpoints.get(("tokens", "RECEIVER"))
        offered = "tokens RECEIVER offered: this eMSP's cards at its stations"
        if report.check(offered, bool(receiver)):
            for uid in self.cards:
                where = f"{receiver}/{self.country}/{self.party_id}/{uid}"
                status, answer = call("PUT", where, token_c, self.token(uid))
                report.check(
                    f"card …{uid[-4:]} is taken (§ mod_tokens: PUT to the Receiver)",
                    status in (200, 201) and answer.get("status_code") == 1000,
                    f"HTTP {status} {answer.get('status_message', '')}".strip(),
                )
        report.check(
            "commands RECEIVER offered: remote start and stop",
            ("commands", "RECEIVER") in endpoints,
        )
        if start:
            self._start(report, endpoints, token_c, read.get("locations", []), start)
        if wait > 0 or start:
            print(
                f"registered; charge with {sorted(self.cards)} — waiting {wait:.0f}s "
                "for sessions and CDRs",
                flush=True,
            )
            time.sleep(wait)
            self._judge_pushes(report)
            if start:
                result = next(iter(self.results.values()), {})
                report.check(
                    "the station's answer arrived (§ mod_commands: CommandResult at response_url)",
                    bool(result),
                    f"result {result.get('result', 'none')}",
                )
        if not keep:
            report.check(
                "unregistration (§ credentials: DELETE with Token C)",
                self.leave() == 200,
            )
        return report

    def leave(self) -> int:
        """Unregister (`DELETE credentials` with Token C); the HTTP status."""
        if not (self.credentials_url and self.token_c):
            return 0
        status, _ = call("DELETE", self.credentials_url, self.token_c)
        self.token_c = None
        return status

    def _start(
        self, report: Report, endpoints: dict, token_c: str, locations: list, evse: str
    ) -> None:
        url = endpoints.get(("commands", "RECEIVER"))
        location = next(
            (loc for loc in locations for e in loc.get("evses", []) if e.get("uid") == evse),
            None,
        )
        if not report.check(
            f"EVSE {evse} is in a Location the CPO lists",
            location is not None and bool(url),
            "" if url else "no commands RECEIVER",
        ):
            return
        uid = next((uid for uid, ok in self.cards.items() if ok), None)
        if not report.check("a card that may charge is offered", uid is not None):
            return
        command = {
            "response_url": f"{self.base}/{self.version}/commands/START_SESSION/1",
            "token": self.token(uid),
            "location_id": location["id"],
            "evse_uid": evse,
            "authorization_reference": f"EMOBTEST-START-{secrets.token_hex(3).upper()}",
        }
        status, answer = call("POST", f"{url}/START_SESSION", token_c, command)
        result = (answer.get("data") or {}).get("result")
        report.check(
            "START_SESSION is accepted (§ mod_commands: CommandResponse ACCEPTED)",
            status == 200 and result == "ACCEPTED",
            f"HTTP {status}, {result}",
        )

    def _judge_pushes(self, report: Report) -> None:
        report.check(
            "a session was pushed (§ mod_sessions: PUT)",
            bool(self.sessions),
            f"{len(self.sessions)} session(s)",
        )
        for session_id, session in self.sessions.items():
            token = (session.get("cdr_token") or {}).get("uid")
            report.check(
                f"session {session_id} names one of this eMSP's cards",
                token in self.cards,
                f"cdr_token.uid {token!r}",
            )
        report.check(
            "a CDR was pushed (§ mod_cdrs: POST)", bool(self.cdrs), f"{len(self.cdrs)} CDR(s)"
        )
        for cdr in self.cdrs:
            missing = [
                k
                for k in (
                    "id",
                    "start_date_time",
                    "end_date_time",
                    "cdr_token",
                    "cdr_location",
                    "currency",
                    "total_cost",
                    "total_energy",
                    "charging_periods",
                    "last_updated",
                )
                if k not in cdr
            ]
            signed = "signed_data" in cdr
            report.check(
                f"CDR {cdr.get('id', '?')} carries what billing needs (§ mod_cdrs: CDR object)",
                not missing,
                f"missing {missing}"
                if missing
                else ("signed_data present (Eichrecht)" if signed else "no signed_data"),
            )
        if self.locations or self.statuses or self.tariffs:
            report.check(
                "the CPO keeps this eMSP current (§ mod_locations, § mod_tariffs: PUT, PATCH)",
                True,
                f"{len(self.locations)} location(s), {len(self.statuses)} status update(s), "
                f"{len(self.tariffs)} tariff(s)",
            )
        for patch in self.statuses:
            report.check(
                f"status update {patch['_path']} names a status and when (§ mod_locations: PATCH)",
                patch.get("status") in EVSE_STATUSES and "last_updated" in patch,
                f"status {patch.get('status')!r}",
            )
        if self.refused:
            report.check("every push came with Token B", False, "; ".join(self.refused[:3]))


EVSE_STATUSES = {
    "AVAILABLE",
    "BLOCKED",
    "CHARGING",
    "INOPERATIVE",
    "OUTOFORDER",
    "PLANNED",
    "REMOVED",
    "RESERVED",
    "UNKNOWN",
}


def _judge_tariffs(report: Report, tariffs: list) -> None:
    for tariff in tariffs:
        elements = tariff.get("elements") or []
        components = [c for e in elements for c in e.get("price_components", [])]
        report.check(
            f"tariff {tariff.get('id', '?')} prices something (§ mod_tariffs: Tariff object)",
            bool(tariff.get("currency")) and bool(components),
            f"{tariff.get('currency')}, {len(components)} price component(s)",
        )


def _judge_locations(report: Report, locations: list, tariffs: list | None) -> None:
    """Each Location as a driver's app needs it: an address, coordinates, a
    zone, EVSEs with a status and connectors that name their plug, power and
    a tariff the CPO actually lists."""
    known = None if tariffs is None else {t.get("id") for t in tariffs}
    for location in locations:
        problems: list[str] = []
        for key in ("id", "address", "city", "country", "coordinates", "time_zone"):
            if not location.get(key):
                problems.append(f"no {key}")
        if len(location.get("country") or "") != 3:
            problems.append("country is not ISO 3166-1 alpha-3")
        evses = location.get("evses") or []
        if not evses:
            problems.append("no EVSE")
        for evse in evses:
            if evse.get("status") not in EVSE_STATUSES:
                problems.append(f"EVSE {evse.get('uid')} status {evse.get('status')!r}")
            for connector in evse.get("connectors") or []:
                for key in ("standard", "format", "power_type"):
                    if not connector.get(key):
                        problems.append(f"connector {connector.get('id')} has no {key}")
                if (connector.get("max_voltage") or 0) <= 0 or (
                    connector.get("max_amperage") or 0
                ) <= 0:
                    problems.append(f"connector {connector.get('id')} has no power")
                for tariff in connector.get("tariff_ids") or []:
                    if known is not None and tariff not in known:
                        problems.append(f"tariff {tariff} is not in the tariff list")
        report.check(
            f"location {location.get('id', '?')} is complete (§ mod_locations: Location object)",
            not problems,
            "; ".join(problems[:4]) or f"{len(evses)} EVSE(s)",
        )


def probe_partner(versions: str, token_a: str, version: str | None = None) -> Report:
    """Read a partner's versions and details; register nothing."""
    report = Report()
    status, answer = call("GET", versions, token_a)
    offered = answer.get("data") or []
    if not report.check(
        "versions (§ versions: GET with Token A)",
        status == 200 and bool(offered),
        f"HTTP {status}, offers {[v.get('version') for v in offered]}",
    ):
        return report
    best = _choose(_speaking(version), offered)
    if not report.check(
        "a version both speak",
        best is not None,
        f"offers {[v.get('version') for v in offered]}",
    ):
        return report
    status, details = call("GET", best["url"], token_a)
    endpoints = _endpoints(details)
    report.check("version details (§ version details)", status == 200, f"HTTP {status}")
    for module, role, why in (
        ("credentials", "RECEIVER", "registration"),
        ("locations", "SENDER", "where drivers charge"),
        ("tariffs", "SENDER", "what they pay"),
        ("tokens", "RECEIVER", "emob's cards at its stations"),
        ("sessions", "SENDER", "running sessions"),
        ("cdrs", "SENDER", "the sessions' charge records"),
    ):
        report.check(f"{module} {role}: {why}", (module, role) in endpoints)
    return report
