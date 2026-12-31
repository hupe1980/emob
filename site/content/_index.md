+++
title = "emob"
template = "index.html"
description = "Open-source EV charging software in Rust: a CSMS for OCPP 1.6 to 2.1, OCPI roaming, Eichrecht-verified billing and AFIR rules. Try it in one command."
+++

## From the meter to the bill

A session that was not billed tells the operator and the driver why. A billed one carries its proof.

<div class="shots">
<figure>
<picture><source media="(prefers-color-scheme: dark)" srcset="img/session-evidence-dark.webp"><img src="img/session-evidence-light.webp" width="1280" height="800" loading="lazy" alt="A refused session on the operator desk with its timeline and evidence"></picture>
<figcaption><strong>The session</strong> on the desk, with its evidence. <a href="docs/desk/#investigate-a-refused-session">Investigate a session</a></figcaption>
</figure>
<figure>
<picture><source media="(prefers-color-scheme: dark)" srcset="img/receipt-dark.webp"><img src="img/receipt-light.webp" width="390" height="844" loading="lazy" alt="A driver receipt on a phone: measured, signed, verified, 26.984 kWh, 22 minutes, 13.22 euros, with the price line and the meter key"></picture>
<figcaption><strong>The receipt</strong> on the driver's phone. <a href="docs/eichrecht/#the-driver-receipt">How it is checked</a></figcaption>
</figure>
</div>

Have a signed value at hand? [Verify it in your browser](@/verify.md).
