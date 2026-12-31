+++
title = "The operator desk: daily tasks of a CPO"
weight = 3
description = "Step by step in emob's operator desk: refused sessions, stations, lost cards, driver contracts, month close, invoice cancellation, THG quota and erasure."

[extra]
nav = "Operator desk"
+++

The desk (`deskd`) is the page your staff work in. It opens on **Today** (*Heute*): what needs a person now, in order, and the charging success rate above it. It is in German and English, for keyboard and phone, and shows each person only what their role allows.

<figure class="shot">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/heute-dark.webp"><img src="../../img/heute-light.webp" width="1280" height="800" alt="Heute, the first page of the operator desk: the charging success rate, a refused session with its paragraph, and an invoice awaiting acceptance"></picture>
<figcaption>The first page in <code>just demo</code>, in German.</figcaption>
</figure>

| Role | May |
|---|---|
| read | see stations, sessions, contracts and closed months |
| write | change stations, cards and contracts, close months, pause agents |
| finance | see partner invoices and handovers, credit lines; with write, cancel an invoice |
| privacy | erase a customer's portal access |

Your identity provider assigns the [roles](@/docs/sign-in.md#how-do-staff-sign-in). Every action that changes something is reviewed first, then confirmed, and recorded with the person's name. `Ctrl`/`⌘ K` opens commands and search, `?` the shortcuts.

## Stations

### Add a station

1. **Stations → Add a station**: identity, OCPP version, security profile, EVSE ID, power, tariff and address.
2. Print the **installer sheet**: the address, the identity and the password. The password is shown only once.
3. The station can connect at once; nothing is restarted.

Its page shows the state, the firmware, what its meter signs about itself, its certificate, notes and the last sessions. **Manage** mints a new password or retires it. Retiring refuses the next connection and keeps the history.

<figure class="shot">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/station-dark.webp"><img src="../../img/station-light.webp" width="1280" height="800" loading="lazy" alt="A station's page: online state, charging success, reboots and the asset card with EVSE, power, OCPP version and firmware"></picture>
</figure>

### Find out why stations are silent

**Today** lists silent stations and counts them per mobile network. When all of them are on one network, call the carrier before you send anyone.

### Hold a point for one card

On the station's page choose **Hold for a card**, the card's UID and 5 minutes to a day. Nobody else can charge there until the card starts, you cancel, or the time is up.

## Sessions and cards

### Investigate a refused session

1. In **Today**, open the transaction. The page shows what the station sent, what is missing, the billing decision and the law behind it.
2. Open the driver's receipt or the card from there.
3. If someone calls, open **Search** and enter the session number, the printed card number or the eMAID. In the demo, try `MOB-1001`.

<figure class="shot">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/session-evidence-dark.webp"><img src="../../img/session-evidence-light.webp" width="1280" height="800" loading="lazy" alt="A refused session: its station, the signature finding and the timeline of messages"></picture>
</figure>

### Block a lost card

1. Open the card, select **Reported lost**, then **Review** and **Confirm the block**.
2. The provider declines it from the next online authorisation. A running charge continues, and a station without a connection may still accept its cached decision.
3. When the card is found, select **Card recovered** and confirm.

If a confirmation times out, look at the card's history before you repeat it.

<figure class="shot">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/card-review-dark.webp"><img src="../../img/card-review-light.webp" width="1280" height="800" loading="lazy" alt="Reviewing a block: the card, the reason and the effect before the operator confirms"></picture>
</figure>

## Customers

### Enrol a driver

1. **Driver contracts**: choose the billing account, the plan and point, and the stock number of an unissued card (`STOCK-1004` in the example). Stock is listed in `[[card_stock]]`; protect that file, it holds card UIDs.
2. **Review the agreement**: provider, prices, monthly fee and validity.
3. **Create the agreement** issues the card. Keep the agreement reference; it reopens the terms, replaces the card or ends the agreement.

An order from a sales platform waits under **Orders waiting for a card**; **Enrol card** carries it through the same steps.

<figure class="shot">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/enrolment-review-dark.webp"><img src="../../img/enrolment-review-light.webp" width="1280" height="800" loading="lazy" alt="Reviewing a driver contract: charging point, gross prices and the provider's terms"></picture>
</figure>

### Invite a customer to the portal

**Portal access → Invite to the portal** gives a code for an agreement or a billing account. It is shown once and valid for 14 days. The customer signs in to the portal and redeems it.

### Review a withdrawal

1. **Driver contracts → Handle a withdrawal**: enter the agreement reference and record when and how the declaration arrived.
2. Review the terms and decide: ask for evidence, approve or decline. Approving blocks the card at the next online authorisation. Approve and decline are final.
3. If money is to be returned, credit the agreement's lines in the closed month. The account system pays out.

### Erase customer portal access

1. **Customer erasure** (privacy role): enter the customer ID the portal shows the customer, or open a request another platform sent. Requests show the days left (Art. 12(3) GDPR).
2. Review what goes and what stays. Invoices and charge records are kept for tax `[UStG §14b(1)]`.
3. **Permanently erase the portal access** deletes the grants, the open invitations and the key they were sealed under. This cannot be undone.

Erase the login at your identity provider and the bills in the account system there. An active card still charges: end the agreement as well if that is wanted.

<figure class="shot">
<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/erasure-review-dark.webp"><img src="../../img/erasure-review-light.webp" width="1280" height="800" loading="lazy" alt="Reviewing an erasure: the grants to delete and the invoice and contract records that stay"></picture>
</figure>

## Billing

### Close a driver or fleet billing month

1. **Month close**: choose the account and a finished month, then **Review the charges**. Every session is priced at its agreement. Lines that cannot be billed hold the month and say why.
2. **Close the month**. The lines go to the [account system](@/docs/settlement.md#the-handover-to-the-account-system), which issues the bill and collects it.
3. If a record arrives later, close the month again; the account system gets a new revision.

**Handovers** shows what the account system took. A refused handover waits until finance selects **Send again**.

<picture><source media="(prefers-color-scheme: dark)" srcset="../../img/handovers-dark.webp"><img src="../../img/handovers-light.webp" width="1280" height="800" loading="lazy" alt="Handovers to the account system: account holders and closed months with their state and last answer"></picture>

### Credit one billed line

In a closed month choose **Credit a line**, enter the gross amount and the reason, review and confirm. It takes write and finance. No credit takes a line below zero.

### Cancel and reissue a partner invoice

An issued invoice is never changed. It is cancelled in full, and a new one is issued where money is still owed.

1. **Today** lists **Invoices to correct**, some prepared by an [agent](@/docs/agents.md). Open one, or any invoice under **Partner invoices**, and give a reason. The partner reads it, so name no driver.
2. The preview shows the cancellation, the new invoice, the difference and every changed session.
3. **Cancel and reissue** issues exactly what you saw. If something changed since, nothing is issued and you preview again.

**Issue no new invoice** ends the matter: those sessions are not billed again.

### File the THG quota

The [GHG quota](@/docs/compliance.md#thg-quote-the-greenhouse-gas-quota) page collects a year per charge point, makes the file for the Umweltbundesamt and records the day it was sent.

## Grid

**Grid control** shows each § 14a site: the limit, why it holds, what each point may draw and whether the station confirmed. **Download the evidence** saves a period of up to a year as CSV. See [§ 14a](@/docs/smart-charging.md).

### Plan when cars feed energy back

1. Open **Feeding back** and choose the site. The table says what each car can do and why it is not feeding back now.
2. **Make a plan**: windows with a power per car, and the lowest state of charge. The driver's departure and a § 14a limit come first.

### Net a month under MiSpeL

1. **Today** names a closed month that waits. Open it and upload the grid operator's quarter hours as CSV.
2. Check the figures and **Settle the month**. If it cannot be settled, the page says why and what to do.
3. **Download the file for the grid operator**.

See [Bidirectional charging](@/docs/bidirectional.md) for the conditions and the file's format.

## Publish a month's success rate

**Charging success** shows one month: billed sessions out of all recorded ones, the causes, and the weakest points. An attempt that never reached emob is not in it. A writer can publish a closed month at `<receipts public_url>/reliability`, as a page and as JSON. Only the total is public, and groups of fewer than five sessions are withheld. A published month does not change.

**Related:** [Agents](@/docs/agents.md) · [Sign-in and roles](@/docs/sign-in.md) · [Settlement](@/docs/settlement.md) · [Run the estate](@/docs/run-the-estate.md)
