# emob-roam

EV roaming for charge point operators and e-mobility providers: carries CDRs, tariffs and locations onto OCPI 2.3.0 and OICP 2.3 (Hubject), reports what the conversion lost, reads a partner's OCPI CDR, and finds the partner whose card charged.

[![crates.io](https://img.shields.io/crates/v/emob-roam.svg)](https://crates.io/crates/emob-roam) [![docs.rs](https://img.shields.io/docsrs/emob-roam)](https://docs.rs/emob-roam) [![MSRV 1.96](https://img.shields.io/badge/MSRV-1.96-blue)](#) [![License](https://img.shields.io/crates/l/emob-roam.svg)](#license)

```console
cargo add emob-roam
```

## Example

```rust
use emob_cdr::Cdr;
use emob_roam::ocpi::cdr::{Context, to_ocpi};
use emob_roam::{Partner, PartnerRegistry, Reach, RoamError};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let partners = PartnerRegistry::new("DE*CPO".parse()?)
        .with(Partner::hub("DE*HUB".parse()?))
        .with(Partner::emsp("NL*TNM".parse()?).on_signed_data());

    // The issuer of the card decides who gets the record.
    assert!(matches!(partners.reach(&"NL*TNM".parse()?), Some(Reach::Direct(_))));
    assert!(matches!(partners.reach(&"FR*XYZ".parse()?), Some(Reach::Hub { .. })));
    Ok(())
}

/// `context` holds the token, the location, the signed records and the time of writing.
fn send(cdr: &Cdr, partner: &Partner, context: &Context<'_>) -> Result<(), RoamError> {
    let crossing = to_ocpi(cdr, partner, context)?;
    for reason in crossing.reasons() {
        eprintln!("{reason}"); // for example a duration without an exact decimal in hours
    }
    Ok(())
}
```

This crate opens no connection. The daemon [`roamd`](https://github.com/hupe1980/emob/tree/main/services/roamd) is an OCPI node built on it, and converts to a partner's OCPI 2.2.1 or 2.1.1 when it sends.

## The account of a conversion

Every conversion returns a `Crossing`: the document and a note, with a JSON Pointer, for each value it rounded or could not carry. `AbsorbLossy` adds the notes of `ocpi-kit`'s own version conversions.

| Noted | Why |
|---|---|
| a duration | OCPI states hours, and 20 minutes are 0.3333 h; the price came from whole seconds |
| a gap between two periods | an OCPI period has a start and no end `[OCPI 2.3.0 §mod_cdrs_chargingperiod_class]` |
| Plug & Charge or AutoCharge | OCPI has one value for both |
| a tariff's time zone | in OCPI it stands at the location, not at the tariff `[OCPI 2.3.0 §mod_locations_location_object]` |
| the amount, over OICP | an OICP CDR has no price; `to_oicp_product` makes the pricing product the partners agree on |

| Refused (`RoamError`) | Why |
|---|---|
| energy fed back | an OCPI CDR has no direction, so the partner would pay for it as a draw `[OCPI 2.3.0 §mod_cdrs_cdrdimensiontype_enum]` |
| a record without a price | in OCPI a total of 0.00 means free of charge |
| a tariff condition OCPI cannot express | without it the price would apply more widely |
| a text too long for its field | a cut address names another building |
| a contract ID with a wrong check digit | the bill would go to another contract |
| AutoCharge, over OICP | its field asserts an ISO 15118 certificate |

## A partner's record

`preflight` checks the OCPI document as it arrived, then `from_ocpi` converts it. A Credit CDR is refused there: it repeats the energy of a record you already hold. `to_ocpi_credit` writes one, since a sent CDR cannot be changed `[OCPI 2.3.0 §mod_cdrs]`.

Two partners may hold cards with the same UID. Ask each of them; `collision::settle` names the one that allowed the charge, or nobody.

## API at a glance

| Item | Purpose |
|---|---|
| `PartnerRegistry`, `Partner`, `Reach`, `Wire` | partners, their protocol, and routing by the card's issuer |
| `RoamingToken` | the card a CDR names, with its check digit verified |
| `ocpi::cdr`, `ocpi::tariff`, `ocpi::location` | to OCPI 2.3.0 |
| `preflight`, `from_ocpi` | from OCPI 2.3.0 |
| `oicp::cdr::to_oicp`, `oicp::pricing::to_oicp_product` | to OICP 2.3 |
| `Crossing`, `Note`, `AbsorbLossy`, `RoamError` | what a conversion lost, and why it refused |

Locations come from the model of [`emob-poi`](https://crates.io/crates/emob-poi), which also writes the DATEX II feed `[AFIR Art. 20(2)(f)]`. eMIP (GIREVE) is not supported.

No I/O, no clock. The feature `serde` (on by default) adds `Serialize` and `Deserialize` to `Wire` and `Reach`.

Background: [Roaming](https://hupe1980.github.io/emob/docs/roaming/). Part of [emob](https://github.com/hupe1980/emob), an open-source EV charging platform.

## License

MIT OR Apache-2.0
