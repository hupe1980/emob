+++
title = "EV charging glossary: CPO, eMSP, OCMF, Eichrecht"
weight = 24
description = "EV charging terms in one or two sentences each: CPO, eMSP, OCPP, OCPI, CDR, OCMF, Eichrecht, AFIR, THG-Quote, § 14a, MiSpeL, Durchleitung and more."

[extra]
nav = "Glossary"
+++

The terms of EV charging in Germany and Europe, each in one or two sentences. Terms from German law keep their German name.

## Market roles

### CPO — charge point operator
Runs charging stations: installs them, connects them to a back office, sets the
ad-hoc price, and is responsible for the meter and its calibration.

### eMSP / EMP — e-mobility service provider
Holds the driver's contract and charging card or app, authorises sessions on
other operators' stations through roaming, and invoices the driver.

### Roaming hub
A platform that connects many CPOs and eMSPs so each does not need a contract
with every other — Hubject (OICP) and GIREVE are the large European ones.

### Durchleitung (Modell 2)
A German model in which the driver's own electricity supplier delivers the
energy at a public charge point and the CPO is paid for the charging service.
It separates the station from the supplier and is settled in quarter hours
through market communication.

### Account system (Nebenbuch)
Issues the customer's bill, takes the payment and keeps the balance, for
charging and everything else the provider sells. emob hands it each
[closed month](@/docs/settlement.md#the-handover-to-the-account-system).

## Protocols and formats

### OCPP — Open Charge Point Protocol
The protocol between a charging station and its back office (the **CSMS**,
charging station management system): boot, authorisation, transactions, meter
values, tariffs, smart-charging profiles. Versions 1.6J, 2.0.1 and 2.1.

### OCPI — Open Charge Point Interface
The roaming protocol between CPOs and eMSPs: locations, tariffs, tokens,
sessions and charge detail records. 2.3.0 is the current version; 2.2.1 is
widely deployed.

### OICP — Open InterCharge Protocol
Hubject's roaming protocol, spoken through its hub over mutual TLS.

### CDR — charge detail record
The record of one finished session — energy, time, location, price and
identifiers — that a CPO and an eMSP settle against.

### OCMF — Open Charge Metering Format
The format in which a calibrated meter **signs** each reading, so anyone with
the meter's public key can check later that the value was not altered.

### eMAID and EVSE ID
The contract identifier of a driver (eMAID, e.g. `DE-ABC-C12345678-X`) and the
identifier of a charging point (EVSE ID, e.g. `DE*ABC*E00001`).

### ISO 15118 and Plug & Charge
The protocol between vehicle and station. Its **Plug & Charge** mode lets the
car authorise itself with a contract certificate, issued under a public key
infrastructure (PKI) such as Hubject's.

### EEBUS
The protocol a German grid operator's control box speaks to reduce a site's
power under § 14a EnWG.

### DATEX II
The European format for traffic data, used for the charging data AFIR requires
operators to publish through the national access point (in Germany: the
Mobilithek).

### EN 16931, XRechnung and ZUGFeRD
EN 16931 is the European standard for electronic invoices, with two syntaxes:
UBL and CII. XRechnung is the German profile of it; ZUGFeRD wraps a CII invoice
inside a PDF.

### SEPA direct debit
Collecting money from a customer's account under a signed mandate. emob names the
mandate on the invoice; the account system debits.

### Stornorechnung
The document that takes an issued invoice back in full. It has its own number and
names the invoice `[UStDV §31(5)]`; a new invoice takes its place.

## Law and regulation

### AFIR
The EU Alternative Fuels Infrastructure Regulation (EU) 2023/1804: ad-hoc
payment, price transparency, card payment, and the data operators must publish `[AFIR Art. 5(1)]` `[AFIR Art. 20(2)]`.

### Eichrecht
German calibration law (MessEG and MessEV). For charging it means a measured
value may only be billed if the customer can check it, long after the session
`[MessEG §33]`.

### PTB-A 50.7 and the transparency file
The PTB's requirements for charging equipment that meters and signs values
`[PTB-A 50.7]`. The **transparency file** carries the signed values and the key,
and the free **S.A.F.E. Transparenzsoftware** verifies it.

### Ladesäulenverordnung (LSV)
The German charging-point ordinance: technical minimums and the duties to notify
the Bundesnetzagentur `[LSV26 §4]`.

### PAngV
The German price indication ordinance: the price per kilowatt-hour must be shown
at the charge point `[PAngV §14(2)]`.

### § 14a EnWG and SteuVE
The German rule that lets a grid operator reduce the power of a controllable
consumer (*steuerbare Verbrauchseinrichtung*, SteuVE) — such as a non-public
wallbox — while guaranteeing it a minimum.

### THG-Quote
The German greenhouse-gas quota: electricity delivered at public charge points
can be credited to fuel suppliers, under conditions set by the 38. BImSchV
`[38k §6(3)]`.

### MiSpeL
The Bundesnetzagentur's ruling for storage and bidirectional charging points
(in effect 21.10.2026): how much of a site's grid draw is relieved of levies
because a store fed it back `[MiSpeL A1 3.2.5]`. See
[Bidirectional charging](@/docs/bidirectional.md).

### Abgrenzungsoption
MiSpeL's measured option (Anlage 1): the fed-back energy is told apart from the
drawn per calendar month on quarter-hour meter values, under a Formelsatz — A2
with a meter behind the points, or A11 with the grid meter alone.

### Pauschaloption
MiSpeL's flat option (Anlage 2). It applies only after a state-aid approval by
the European Commission, so emob does not offer it `[MiSpeL Tenor 9]`.

### Rumpfmonat
A part month: when an installation is first assigned mid-month, the rest of
that month takes the calendar month's place `[MiSpeL A1 11]`.

### NIS2 and the Cyber Resilience Act
NIS2 sets cybersecurity duties for undertakings in the energy sector, including
charge point operators `[NIS2 Art. 21(2)]`. The Cyber Resilience Act sets duties
for software and devices placed on the EU market, including vulnerability
reporting `[CRA Art. 14]`.

## emob's own terms

### Estate (`estate.toml`)
The one file every emob service reads: stations, meter keys, tariffs, partners,
staff and addresses. It holds no secret; a field ending in `_env` names the
variable that does. [Run the estate](@/docs/run-the-estate.md)

### Journal
A service's memory: signed facts in order, from which it rebuilds its state at
every start. [Architecture](@/docs/architecture.md#the-journal)

### Signed head and witness
The signed end of a journal, and a second party that remembers it. Together they
show when a journal was cut or replaced. [The witness](@/docs/operate.md#the-witness)

### Actor
Who caused a fact: a station, a partner, an operator, an agent, a service or the
timer. [Who did it](@/docs/operate.md#who-did-it)

### Data key and crypto-erasure
The key that encrypts what a service writes. Destroying a customer's key makes
that customer's data unreadable for good.

### Subscriber
A system that receives emob's CloudEvents.
[Subscribe](@/docs/interfaces.md#subscribe-to-events)

### Handover
One closed month, credit, bill recipient or partner invoice on its way to the
account system: waiting, accepted or refused.

### Security profile
How a station proves who it is: password, password over TLS, or a client
certificate. [Security profiles](@/docs/ocpp.md#security-profiles)

### Heute
"Today": the desk's first page, with what needs a person now.

### Ladeerfolg — charging success rate
Settled records divided by attempted sessions, per calendar day. It counts
sessions, not stations that answer. An attempt that never reached emob is not in
it. [Publish it](@/docs/desk.md#publish-a-month-s-success-rate)

### Ladebeleg — the driver receipt
The page of a session with its verdict, energy, price, meter key and an
in-browser check. [The receipt](@/docs/eichrecht.md#the-driver-receipt)

### Transparenzdatei — transparency file
The XML file with a session's signed values and the meter's key, for the S.A.F.E.
Transparenzsoftware or `emob verify`.

### Preisstand
Four characters that name a tariff version, on the price page, the display and
the receipt. [Tariffs](@/docs/pricing.md#set-a-price)

**Related:** [Getting started](@/docs/getting-started.md) · [Eichrecht](@/docs/eichrecht.md) · [Compliance](@/docs/compliance.md)
