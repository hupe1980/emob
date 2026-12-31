//! A tariff version takes effect on a schedule, and the three payloads the service hands
//! out read **one decimal**: the tariff's own.

use emob_core::{Currency, PartyId, TimeZone};
use emob_tariff::{
    Dimension, PriceComponent, Tariff, TariffElement, TariffHistory, TariffKind, TaxIncluded,
};
use rust_decimal::Decimal;
use std::str::FromStr;
use tariffd::{PublishError, Tariffd};
use time::macros::datetime;

fn dec(s: &str) -> Decimal {
    Decimal::from_str(s).unwrap()
}

fn party() -> PartyId {
    PartyId::new("DE", "ABC").unwrap()
}

fn at(minutes: i64) -> time::OffsetDateTime {
    datetime!(2026-06-01 00:00 +2) + time::Duration::minutes(minutes)
}

/// The price every audience is owed: 0.49 gross per kWh.
fn version(from: Option<time::OffsetDateTime>, until: Option<time::OffsetDateTime>) -> Tariff {
    Tariff::simple(
        "ad-hoc".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        TimeZone::new("Europe/Berlin").unwrap(),
        vec![PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19"))],
    )
    .valid_between(from, until)
}

/// …and the one that replaces it at 10:00.
fn successor() -> Tariff {
    Tariff::simple(
        "ad-hoc".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        TimeZone::new("Europe/Berlin").unwrap(),
        vec![PriceComponent::new(Dimension::Energy, dec("0.59")).with_vat(dec("19"))],
    )
    .valid_between(Some(at(600)), None)
}

fn service() -> Tariffd {
    let mut tariffd = Tariffd::new();
    tariffd.publish(
        TariffHistory::new(vec![version(None, Some(at(600))), successor()])
            .expect("two versions that partition the timeline"),
    );
    tariffd
}

#[test]
fn one_version_reaches_three_audiences_at_one_decimal() {
    // Every payload is built from the one `Tariff` that rates the CDR.
    let tariffd = service();
    let publication = tariffd
        .prepare(&successor(), &party(), at(540))
        .expect("a lawful tariff crosses to all three");

    // The station's own screen `[AFIR Art. 5(4)]`. OCPP quotes prices excluding
    // tax, so 0.59 gross at 19 % is 0.59 / 1.19.
    let station = publication
        .station
        .energy
        .as_ref()
        .expect("an energy price reaches the point");
    let net = dec(&station.prices[0].price_kwh.to_string());
    assert_eq!(net.round_dp(6), (dec("0.59") / dec("1.19")).round_dp(6));

    // The national access point `[AFIR Art. 20(2)(f)]`, which carries the gross
    // figure and the rate beside it.
    let published = &publication.national_access_point.prices[0];
    assert_eq!(published.value, dec("0.59"));
    assert_eq!(published.tax_rate, Some(dec("19")));
    assert_eq!(published.tax_included, Some(true));

    // …and the roaming partner, which carries the gross price per component.
    let partner = &publication.partner.elements[0].price_components[0];
    assert_eq!(partner.price.get(), dec("0.59"));

    // One decimal, three documents: the station's net grosses back up to the
    // figure the other two publish.
    assert_eq!((net * dec("1.19")).round_dp(2), published.value);
}

#[test]
fn a_version_is_due_before_it_takes_effect() {
    // `[AFIR Art. 5(4)]` requires the price to be known to the driver **before**
    // they initiate a session, so the service looks forward by its lead.
    let tariffd = service();
    let lead = time::Duration::hours(1);
    let due = |minutes| {
        tariffd
            .due(at(minutes), lead)
            .iter()
            .map(|t| t.valid_from)
            .collect::<Vec<_>>()
    };
    assert_eq!(due(480), [None], "two hours out is beyond a one-hour lead");
    assert_eq!(due(570), [None, Some(at(600))]);
    // Once it is over, a version is owed to nobody.
    assert_eq!(due(600), [Some(at(600))]);
}

#[test]
fn a_version_the_stations_cannot_be_given_is_published_to_nobody() {
    // OCPP 2.1's time price is `priceMinute`, and an hourly rate with no exact per-minute
    // spelling has no representation: 2.50 an hour is 0.041666… a minute. Publishing the
    // other two would quote a price the estate's own stations do not charge.
    let unshowable = Tariff::simple(
        "occupancy".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        TimeZone::new("Europe/Berlin").unwrap(),
        vec![
            PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
            PriceComponent::new(Dimension::ParkingTime, dec("2.50")).with_vat(dec("19")),
        ],
    );
    let mut tariffd = Tariffd::new();
    tariffd.publish(TariffHistory::single(unshowable.clone()).unwrap());

    let err = tariffd
        .prepare(&unshowable, &party(), at(0))
        .expect_err("an hourly rate with no exact per-minute spelling has no OCPP form");
    assert!(matches!(err, PublishError::Station(_)), "{err}");
    assert!(
        err.to_string().contains("no audience is"),
        "the refusal has to say it is total: {err}"
    );
}

#[test]
fn the_account_of_what_every_crossing_cost_is_one_document() {
    // Three seams, one report. An operator reading why a station cannot show a
    // tier and why OCPI rounded a bound should be reading one thing, and each
    // note says which audience it is about.
    let tiered = Tariff {
        id: "tiered".parse().unwrap(),
        currency: Currency::EUR,
        kind: TariffKind::AdHoc,
        time_zone: TimeZone::new("Europe/Berlin").unwrap(),
        tax_included: TaxIncluded::Yes,
        elements: (0..12)
            .map(|i| TariffElement {
                components: vec![
                    PriceComponent::new(Dimension::Energy, dec("0.49")).with_vat(dec("19")),
                ],
                restrictions: emob_tariff::Restrictions {
                    min_kwh: Some(Decimal::from(i)),
                    ..emob_tariff::Restrictions::default()
                },
            })
            .collect(),
        min_price: None,
        max_price: None,
        valid_from: None,
        valid_until: None,
        feed_back: None,
    };
    let mut tariffd = Tariffd::new();
    tariffd.publish(TariffHistory::single(tiered.clone()).unwrap());

    let publication = tariffd.prepare(&tiered, &party(), at(0)).unwrap();
    assert!(
        publication
            .notes
            .iter()
            .any(|note| note.pointer.starts_with("/station")),
        "twelve tiers do not fit OCPP's ten-line description: {:?}",
        publication.notes
    );
}

#[test]
fn a_tariff_this_service_does_not_publish_is_refused() {
    let tariffd = Tariffd::new();
    let err = tariffd
        .prepare(&successor(), &party(), at(0))
        .expect_err("a service publishes what it was given and nothing else");
    assert!(matches!(err, PublishError::UnknownTariff { .. }), "{err}");
}

/// A tariff id is a **name**, and this service publishes **content**: an edited tariff
/// that never entered the history is a price no session is rated at.
#[test]
fn a_version_the_history_does_not_hold_is_not_published_under_its_id() {
    let tariffd = service();

    // The same id, the same shape, one edited price. `in_force_at` will never
    // return it, so nothing is ever billed at 0.69.
    let edited = Tariff::simple(
        "ad-hoc".parse().unwrap(),
        Currency::EUR,
        TariffKind::AdHoc,
        TimeZone::new("Europe/Berlin").unwrap(),
        vec![PriceComponent::new(Dimension::Energy, dec("0.69")).with_vat(dec("19"))],
    )
    .valid_between(Some(at(600)), None);

    let err = tariffd
        .prepare(&edited, &party(), at(0))
        .expect_err("a price no session is rated at may not be published under a known id");
    assert!(matches!(err, PublishError::NotAVersion { .. }), "{err}");

    // …and the versions the history does hold still publish.
    for version in [version(None, Some(at(600))), successor()] {
        tariffd
            .prepare(&version, &party(), at(0))
            .expect("a version in the history publishes");
    }
}
