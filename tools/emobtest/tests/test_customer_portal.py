"""Customer and staff browsers against the runner's disposable estate."""

import base64
import hashlib
import json
import os
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

import pytest

from test_against_emob import _desk, _Page, _refused

ROOT = os.environ.get("EMOB_PORTALD", "")
ISSUER = os.environ.get("EMOB_TEST_ISSUER", "")
COOKIE = "__Host-emob_customer"
EN = "/customer/?lang=en"
# Bills and the balance are the account system's: the portal links there and copies nothing.
BILLS = f'href="{os.environ.get("EMOB_ACCOUNT_SYSTEM", "")}/"'


def state():
    return json.loads(Path(os.environ["EMOB_TEST_INVOICE"]).read_text())


def customer_id(sub):
    """How the desk names a person: base64url(sha256(issuer, 0x00, sub))."""
    digest = hashlib.sha256(ISSUER.encode() + b"\0" + sub.encode()).digest()
    return base64.urlsafe_b64encode(digest).rstrip(b"=").decode()


class _Stay(urllib.request.HTTPRedirectHandler):
    """A redirect is an answer to read, not to follow."""

    def redirect_request(self, *args, **kwargs):
        return None


class Customer:
    def __init__(self, subject):
        self.browser = urllib.request.build_opener(_Stay)
        self.subject = subject
        self.id = customer_id(subject)
        self.cookie = None

    def _open(self, url, headers, fields, expected):
        data = None if fields is None else urllib.parse.urlencode(fields).encode()
        try:
            response = self.browser.open(
                urllib.request.Request(url, headers=headers, data=data), timeout=6
            )
        except urllib.error.HTTPError as error:
            response = error
        with response:
            assert response.status == expected, f"{url}: {response.status}"
            return response.headers, response.read().decode()

    def read(self, path=EN, fields=None, expected=200, origin=ROOT):
        """One request of the browser; a redirect answers its address."""
        headers = {} if fields is None else {"Origin": origin}
        if self.cookie:
            # `http.cookiejar` returns no `Secure` cookie over plain HTTP; a browser does.
            headers["Cookie"] = f"{COOKIE}={self.cookie}"
        url = path if path.startswith(ROOT) else ROOT + path
        answered, body = self._open(url, headers, fields, expected)
        assert "no-store" in answered["Cache-Control"]
        for cookie in answered.get_all("Set-Cookie") or []:
            value, _, attributes = cookie.removeprefix(COOKIE + "=").partition(";")
            assert cookie.startswith(COOKIE + "=")
            assert all(a in attributes for a in ("Path=/", "Secure", "HttpOnly", "SameSite=Lax"))
            self.cookie = None if "Max-Age=0" in attributes else value
        return answered["Location"] if expected == 303 else body

    def login(self):
        """Sign in at the identity provider: two redirects, and the overview."""
        back = urllib.parse.quote(EN, safe="")
        authorize = self.read(f"/customer/signin?return={back}", expected=303)
        assert authorize.startswith(ISSUER + "/authorize?") and self.cookie
        page, _, query = authorize.partition("?")
        chosen = [*urllib.parse.parse_qsl(query), ("sub", self.subject)]
        approved, _ = self._open(page, {}, chosen, 303)
        binding = self.cookie
        assert self.read(approved["Location"], expected=303) == EN
        assert self.cookie and self.cookie != binding
        page = self.read()
        assert "Sign out" in page and "eyJ" not in page
        return page

    def redeem(self, code):
        """Redeem an invitation code the desk showed."""
        path, form = _Page(self.read()).form("/customer/invitation")
        self.read(path, {**form, "code": code}, expected=303)


def invite(person, kind, reference):
    """The desk invites to an agreement or account; the person redeems the code in the portal."""
    person.redeem(_desk("/customer-access/invite", {"kind": kind, "reference": reference})["code"])


def removal(person, kind, reference):
    """The desk opens the person by customer ID; this removes one grant they hold there."""
    held = _desk("/customer-access/open", {"subject": person.id})
    assert reference in held["accounts" if kind == "account" else "agreements"]
    grant = {"kind": kind, "reference": reference}
    return {"subject": person.id, "revision": held["revision"], **grant}


def revoke(person, kind, reference):
    asked = removal(person, kind, reference)
    left = _desk("/customer-access/revoke", asked)
    assert reference not in left["accounts"] + left["agreements"]
    return asked


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "portal", reason="issued private estate")
def test_customer_access_and_revocation():
    """customer-invoice-access/SR-345. Cross two live owners and the customer browser."""
    invoice = state()
    first, second = invoice["agreements"]
    customers = {
        name: Customer(name) for name in ("mika", "nico", "driver-one", "driver-two", "finance")
    }
    for person in customers.values():
        assert "No agreement is linked to your sign-in yet." in person.login()
    for subject, kind, reference in [
        ("mika", "account", "PAYER-PRIVATE"),
        ("mika", "agreement", invoice["private_agreement"]),
        ("driver-one", "agreement", first),
        ("driver-two", "agreement", second),
        ("finance", "account", "PAYER-FLEET"),
    ]:
        invite(customers[subject], kind, reference)
    pages = {name: person.read() for name, person in customers.items()}
    assert customers["mika"].id in pages["mika"]
    assert invoice["private_agreement"] in pages["mika"]
    for payer in ("mika", "finance"):
        assert BILLS in pages[payer] and "Open customer account" in pages[payer]
    for name, own, other in [("driver-one", first, second), ("driver-two", second, first)]:
        assert own in pages[name] and other not in pages[name] and BILLS not in pages[name]
        receipt = next(href for href in _Page(pages[name]).links if "/r/" in href)
        with urllib.request.urlopen(receipt, timeout=5) as reply:
            assert reply.status == 200
    assert not any(a in pages["finance"] for a in (first, second))
    assert BILLS not in pages["nico"]
    for gone in ("/customer/document", "/customer/balance"):
        customers["finance"]._open(
            ROOT + gone + "?lang=en", {"Origin": ROOT}, {"number": "R-1"}, 404
        )
    # A removal reviewed before the access changed is refused; a repeated one changes nothing.
    reviewed = removal(customers["finance"], "account", "PAYER-FLEET")
    invite(customers["finance"], "agreement", first)
    _refused(409, lambda: _desk("/customer-access/revoke", reviewed))
    revoke(customers["finance"], "agreement", first)
    removed = revoke(customers["finance"], "account", "PAYER-FLEET")
    again = _desk("/customer-access/revoke", removed)
    assert again["accounts"] == [] and again["agreements"] == []
    assert BILLS not in customers["finance"].read()
    assert BILLS in customers["mika"].read()
    who = customers["driver-one"]
    out, fields = _Page(who.read()).form("/customer/logout")
    assert who.read(out, fields, expected=303).startswith(ISSUER + "/logout?")
    assert who.cookie is None and "My overview" not in who.read()
    Path(os.environ["EMOB_TEST_AGREEMENT"]).with_suffix(".session").write_text(
        json.dumps(
            {
                "name": COOKIE,
                "value": customers["mika"].cookie,
                "agreement": invoice["private_agreement"],
            }
        )
    )


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "offline", reason="billing stopped")
def test_unavailable_billing():
    page = Customer("nico").read()
    assert "Sign in" in page
    cookie = json.loads(Path(os.environ["EMOB_TEST_AGREEMENT"]).with_suffix(".session").read_text())
    request = urllib.request.Request(
        ROOT + EN, headers={"Cookie": cookie["name"] + "=" + cookie["value"]}
    )
    with pytest.raises(urllib.error.HTTPError) as unavailable:
        urllib.request.urlopen(request, timeout=8)
    with unavailable.value as response:
        assert response.code == 503
        body = response.read().decode()
        assert "Billing temporarily unavailable" in body and "Charging session" not in body


@pytest.mark.skipif(
    os.environ.get("EMOB_TEST_ESTATE") != "authority-offline", reason="provider stopped"
)
def test_unavailable_authority():
    """customer-invoice-access/SR-345. Cached pages cannot authorize the next request."""
    prior = json.loads(Path(os.environ["EMOB_TEST_AGREEMENT"]).with_suffix(".session").read_text())
    headers = {"Cookie": prior["name"] + "=" + prior["value"], "Origin": ROOT}
    request = urllib.request.Request(ROOT + EN, headers=headers)
    with pytest.raises(urllib.error.HTTPError) as offline:
        urllib.request.urlopen(request, timeout=8)
    with offline.value as response:
        assert response.status == 503 and "no-store" in response.headers["Cache-Control"]
        page = response.read().decode()
        assert "Service temporarily unavailable" in page and prior["agreement"] not in page


@pytest.mark.skipif(os.environ.get("EMOB_TEST_ESTATE") != "restored", reason="owners replayed")
def test_grants_after_replay():
    prior = json.loads(Path(os.environ["EMOB_TEST_AGREEMENT"]).with_suffix(".session").read_text())
    req = urllib.request.Request(
        ROOT + EN, headers={"Cookie": prior["name"] + "=" + prior["value"]}
    )
    # The session is the portal's: an owner's restart does not end it, and the grant is replayed.
    with urllib.request.urlopen(req, timeout=5) as reply:
        assert prior["agreement"] in reply.read().decode()
    assert BILLS not in Customer("finance").login(), "the revoked grant stays revoked"
    page = Customer("mika").login()
    assert prior["agreement"] in page and BILLS in page
