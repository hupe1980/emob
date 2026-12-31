"""Bind the release's declared interfaces to the operations its probes exercise."""

import json
import sys
import tomllib
from pathlib import Path

# A change to either side requires a matching change to the black-box suite.
OPERATIONS = {
    ("post", "/v1/authorize"): ("authorizeCharging", "authorize"),
    ("post", "/v1/deliveries"): ("receiveChargeDetailRecord", "receiver"),
    ("post", "/v1/subscriber-events/recover"): ("recoverSubscriberEvent", "recover"),
    ("get", "/v1/driver-tariffs/{id}"): ("currentDriverTariff", "tariff"),
    ("get", "/v1/driver-tariffs/{id}/{version}"): ("versionedDriverTariff", "tariff"),
}
# The agents' gate: no role contract probes it; its tools carry their level.
AGENT_GATE = "/v1/csmsd/agent/calls"
AGENT_TOOLS = {"reset", "unlock_connector", "trigger_message"}
# A site's energy management sets its feed-back plan: no role contract probes it.
SITE_PLAN = "/v1/csmsd/feed-back-plans/{site}"
PROBED_SERVICES = {
    "authorize": {"empd"},
    "receiver": {"billd", "roamd"},
    "recover": {"csmsd", "billd"},
    "tariff": {"tariffd"},
    "mcp": {"emob"},
}
SCHEMA_BASE = "https://hupe1980.github.io/emob/schemas/"
ERASURE = "urn:open-utility-stack:erasure:1"
ORDER = "urn:open-utility-stack:order:1"
PRODUCT_LIFECYCLE = "urn:open-utility-stack:product-lifecycle:1"
RATED_CHARGE = "urn:open-utility-stack:rated-charge:1"
BILL_SECTION = "urn:open-utility-stack:bill-section:1"
# Webhook name: (operationId, event type, dataschema, published schema files).
WEBHOOKS = {
    "chargeDetailRecordIssued": (
        "deliverChargeDetailRecord",
        "de.emob.cdr.issued",
        SCHEMA_BASE + "events/v1/de.emob.cdr.issued.json",
    ),
    "invoiceIssued": (
        "deliverInvoice",
        "de.emob.invoice.issued",
        SCHEMA_BASE + "events/v1/de.emob.invoice.issued.json",
    ),
    "customerErased": ("deliverCustomerErased", "de.emob.customer.erased", ERASURE),
    "erasureAnswered": (
        "deliverErasureAnswer",
        "de.emob.erasure.answered",
        ERASURE + ":confirmation",
    ),
    "orderChanged": ("deliverOrderChanged", "de.emob.order.changed", ORDER),
    "agreementChanged": (
        "deliverAgreementChanged",
        "de.emob.agreement.changed",
        PRODUCT_LIFECYCLE,
    ),
    "cardChanged": (
        "deliverCardChanged",
        "de.emob.card.changed",
        SCHEMA_BASE + "events/v1/de.emob.card.changed.json",
    ),
    "sessionChanged": (
        "deliverSessionChanged",
        "de.emob.session.changed",
        SCHEMA_BASE + "events/v1/de.emob.session.changed.json",
    ),
    "sessionRefused": (
        "deliverSessionRefused",
        "de.emob.session.refused",
        SCHEMA_BASE + "events/v1/de.emob.session.refused.json",
    ),
    "pointChanged": (
        "deliverPointChanged",
        "de.emob.point.changed",
        SCHEMA_BASE + "events/v1/de.emob.point.changed.json",
    ),
    "chargeDetailRecordReceived": (
        "deliverChargeDetailRecordReceived",
        "de.emob.cdr.received",
        SCHEMA_BASE + "events/v1/de.emob.cdr.received.json",
    ),
}
ENVELOPE = "schemas/events/v1/envelope.json"
CONTRACTS = {
    ERASURE: "schemas/contracts/erasure@1.schema.json",
    ORDER: "schemas/contracts/order@1.schema.json",
    PRODUCT_LIFECYCLE: "schemas/contracts/product-lifecycle@1.schema.json",
    RATED_CHARGE: "schemas/contracts/rated-charge@1.schema.json",
    BILL_SECTION: "schemas/contracts/bill-section@1.schema.json",
}
METHODS = {"get", "put", "post", "delete", "options", "head", "patch", "trace"}
EVENT_MEDIA = "application/cloudevents+json"


def expect(label, actual, expected):
    if actual != expected:
        raise ValueError(f"{label}: expected {expected}, found {actual}")


def component(document, kind, value):
    if "$ref" not in value:
        return value
    prefix = f"#/components/{kind}/"
    reference = value["$ref"]
    if not reference.startswith(prefix):
        raise ValueError(f"unrecognized {kind} reference {reference}")
    return document["components"][kind][reference.removeprefix(prefix)]


def request_schema(document, operation):
    body = component(document, "requestBodies", operation["requestBody"])
    return body["content"][EVENT_MEDIA]["schema"]["$ref"]


def operation_keys(items):
    return {
        (method, name)
        for name, item in items.items()
        for method in METHODS.intersection(item)
    }


def check():
    manifest = tomllib.loads(Path("platform.toml").read_text())
    contracts = manifest["contracts"]
    openapi = Path(contracts["openapi"])
    document = json.loads(openapi.read_text())
    paths = document["paths"]
    hooks = document["webhooks"]

    own = {path.stem: path for path in Path("schemas/events/v1").glob("de.emob.*.json")}
    expect(
        "published event types",
        set(own),
        {
            kind
            for _, kind, schema in WEBHOOKS.values()
            if schema.startswith(SCHEMA_BASE)
        },
    )
    published = [Path(ENVELOPE), *own.values(), *map(Path, CONTRACTS.values())]
    for path in published:
        schema = json.loads(path.read_text())
        if path.parts[1] == "events":
            expect(str(path), schema["$id"], SCHEMA_BASE + "/".join(path.parts[1:]))
    expect(
        "manifest event schemas",
        set(contracts["event_schemas"]),
        {str(p) for p in published},
    )
    for kind, path in own.items():
        expect(
            f"{path} title",
            json.loads(path.read_text())["title"],
            f"{kind} data, v1",
        )

    roles = {role for _, role in OPERATIONS.values()}
    expect(
        "reference service probes",
        {role: set(owners) for role, owners in manifest["ports"].items()},
        PROBED_SERVICES,
    )
    gate = paths.pop(AGENT_GATE)["post"]
    expect(
        "agent gate x-mcp",
        {(tool["tool"], tool["level"]) for tool in gate["x-mcp"]},
        {(tool, "act") for tool in AGENT_TOOLS},
    )
    expect(
        "agent gate tools",
        set(gate["requestBody"]["content"]["application/json"]["schema"]["properties"]["tool"]["enum"]),
        AGENT_TOOLS,
    )
    plan = paths.pop(SITE_PLAN)
    expect(
        "feed-back plan security",
        [plan[method]["security"] for method in ("get", "put")],
        [[{"siteBearer": []}]] * 2,
    )
    expect("release probe paths", set(paths), {path for _, path in OPERATIONS})
    expect("release probe operations", operation_keys(paths), set(OPERATIONS))
    for (method, route), (operation_id, role) in OPERATIONS.items():
        item = paths[route]
        expect(route, item[method]["operationId"], operation_id)
        owners = {server["x-emob-service"] for server in item["servers"]}
        expect(f"owners of {route}", owners, PROBED_SERVICES[role])
        if role in ("authorize", "tariff"):
            response = component(
                document, "responses", item[method]["responses"]["200"]
            )
            reference = response["content"]["application/json"]["schema"]["$ref"]
            schema = (
                "openapi/authorize-answer.json"
                if role == "authorize"
                else "driver-tariff.v1.json"
            )
            expect(f"schema of {route}", reference, schema)

    expect("webhook names", set(hooks), set(WEBHOOKS))
    expect(
        "webhook probes", operation_keys(hooks), {("post", name) for name in WEBHOOKS}
    )
    events = {}
    for name, (operation_id, kind, dataschema) in WEBHOOKS.items():
        operation = hooks[name]["post"]
        expect(name, operation["operationId"], operation_id)
        reference = request_schema(document, operation)
        expect(name, reference, f"#/components/schemas/{name}")
        envelope, fields = document["components"]["schemas"][name]["allOf"]
        expect(f"{name} envelope", envelope["$ref"], "events/v1/envelope.json")
        props = fields["properties"]
        expect(f"{name} type", props["type"]["const"], kind)
        expect(f"{name} dataschema", props["dataschema"]["const"], dataschema)
        if dataschema.startswith(SCHEMA_BASE):
            data = openapi.parent / props["data"]["$ref"]
            expect(f"{name} data", data, own[kind])
        events[kind] = reference

    receive = paths["/v1/deliveries"]["post"]
    expect(
        "CDR receiver schema",
        request_schema(document, receive),
        events["de.emob.cdr.issued"],
    )
    recover = paths["/v1/subscriber-events/recover"]["post"]["responses"]["200"]
    choices = recover["content"][EVENT_MEDIA]["schema"]["oneOf"]
    expect(
        "recovery response schemas",
        {choice["$ref"] for choice in choices},
        {events["de.emob.cdr.issued"], events["de.emob.invoice.issued"]},
    )
    expect("release target", manifest["interface"], "L4")
    expect("MCP command", contracts["mcp"], ["emob", "mcp"])
    expect("release recipe", contracts["conformance"], "just interfaces")
    expect("image definition", contracts["images"], "deploy/docker-bake.hcl")
    if not Path(contracts["images"]).is_file():
        raise ValueError(f"missing image definition {contracts['images']}")
    print(
        f"{len(OPERATIONS)} HTTP operations across {len(roles)} roles, {len(WEBHOOKS)} webhooks, MCP; target L4"
    )


if __name__ == "__main__":
    try:
        check()
    except (OSError, ValueError, KeyError, TypeError) as error:
        sys.exit(f"interface contract check failed: {error}")
