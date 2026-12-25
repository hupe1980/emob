//! Driver contracts: enrol a card, look an agreement up, change it, handle its
//! withdrawal. The provider (`empd`) owns every decision; the desk checks that
//! an answer is the one it asked for. Private inputs travel in bodies only.

pub(crate) mod lifecycle;
pub(crate) mod withdrawal;

use std::sync::Arc;

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use emob_core::{Emaid, EvseId, PartyId};
use emob_service::estate::RetailOffer;
use emob_tariff::Dimension;
use rust_decimal::Decimal;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use time::OffsetDateTime;

use crate::Page;
use crate::api::{Answer, Body, Problem, Writer, at, valid_reference};
use crate::fetch::Why;
use crate::retail::{AccountChoice, valid_account};

pub(crate) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/contracts", get(options))
        .route("/contracts/preview", post(preview))
        .route("/contracts/confirm", post(confirm))
        .route("/contracts/lookup", post(lookup))
        .route("/contracts/change/preview", post(lifecycle::preview))
        .route("/contracts/change/confirm", post(lifecycle::confirm))
        .merge(withdrawal::routes())
}

fn endpoint(desk: &Page, action: &str) -> String {
    at(&desk.empd, &format!("/v1/empd/contracts/{action}"))
}

/// An order another platform placed, as an enrolment fulfils it.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OrderLink {
    /// Who ordered.
    pub sender: String,
    /// Under which reference.
    pub client_reference: String,
    /// Which item of it.
    pub item: String,
}

impl OrderLink {
    fn valid(&self) -> bool {
        [&self.sender, &self.client_reference, &self.item]
            .iter()
            .all(|part| !part.is_empty() && part.len() <= 200)
    }
}

/// `GET /v1/empd/orders`: the `add` items waiting for a card.
#[derive(Deserialize)]
struct Waiting {
    orders: Vec<WaitingOrder>,
}

/// An order that waits for a card.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct WaitingOrder {
    /// Who ordered.
    pub sender: String,
    /// Under which reference.
    pub client_reference: String,
    /// Which item of it.
    pub item: String,
    /// The offer it names.
    #[serde(default)]
    pub offer: Option<String>,
}

#[derive(Deserialize)]
struct Options {
    accounts: Vec<AccountChoice>,
    offers: Vec<OfferChoice>,
}

/// An offer a card can be enrolled under.
#[derive(Debug, Clone, Deserialize, Serialize, JsonSchema)]
pub struct OfferChoice {
    /// The charging point.
    #[schemars(with = "String")]
    pub point: EvseId,
    /// The provider.
    #[schemars(with = "String")]
    pub provider: PartyId,
    /// The plan's code.
    pub plan: String,
    /// The plan's name.
    pub name: String,
}

/// `GET /api/contracts`: what an enrolment chooses from.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Enrolment {
    /// The billing accounts.
    pub accounts: Vec<AccountChoice>,
    /// The offers.
    pub offers: Vec<OfferChoice>,
    /// Orders that wait for a card; `None` when they could not be read.
    pub orders: Option<Vec<WaitingOrder>>,
}

async fn options(State(desk): State<Arc<Page>>, _: Writer) -> Answer<Enrolment> {
    let (offered, listed) = (
        endpoint(&desk, "options"),
        at(&desk.empd, "/v1/empd/orders"),
    );
    let (options, waiting) = tokio::join!(
        desk.reader.fetch::<Options>(&offered),
        desk.reader.fetch::<Waiting>(&listed),
    );
    let options = options.map_err(|why| Problem::read("empd", why))?;
    Ok(Json(Enrolment {
        accounts: options.accounts,
        offers: options.offers,
        orders: waiting.ok().map(|waiting| waiting.orders),
    }))
}

/// Prices as the driver agrees to them, gross.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct OfferView {
    /// The plan's name.
    pub name: String,
    /// Who offers it.
    pub provider: String,
    /// The plan's code.
    pub plan: String,
    /// At which charging point.
    pub point: String,
    /// What is charged, by what.
    pub prices: Vec<PriceLine>,
    /// Per month.
    pub monthly: String,
    /// In which currency.
    pub currency: String,
    /// The VAT included, per cent.
    pub vat: String,
    /// The part of the energy price that is the provider's.
    pub energy_fee: String,
    /// The part of the session price that is the provider's.
    pub session_fee: String,
    /// The fee of a session at a partner.
    pub roaming_fee: String,
    /// From when.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub from: OffsetDateTime,
    /// Until when.
    #[serde(with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    pub until: Option<OffsetDateTime>,
    /// The version of the provider's fees.
    pub version: String,
    /// The digest of these terms.
    pub reference: String,
}

/// One component of a price.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct PriceLine {
    /// What it is charged by.
    pub per: Per,
    /// The amount.
    pub amount: String,
}

/// What a price is charged by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Per {
    /// Kilowatt-hour.
    Energy,
    /// Session.
    Session,
    /// Minute of charging.
    ChargingMinute,
    /// Minute of occupancy.
    ParkingMinute,
}

/// The terms, when they are the ones their reference names.
fn terms(offer: &RetailOffer) -> Option<OfferView> {
    if !valid_reference(&offer.reference) || offer.terms.reference() != offer.reference {
        return None;
    }
    let t = &offer.terms;
    let tariff = t.retail_tariff().ok()?;
    let prices = emob_tariff::describe_gross(&tariff, t.from()).ok()?;
    let amount = |value: Decimal| {
        let mut value = value.normalize();
        value.rescale(value.scale().max(2));
        value.to_string()
    };
    Some(OfferView {
        name: t.name.clone(),
        provider: t.provider.to_string(),
        plan: t.code.clone(),
        point: t.point.to_string(),
        prices: prices
            .lines
            .iter()
            .map(|line| PriceLine {
                per: match line.dimension {
                    Dimension::Energy => Per::Energy,
                    Dimension::Flat => Per::Session,
                    Dimension::Time => Per::ChargingMinute,
                    Dimension::ParkingTime => Per::ParkingMinute,
                },
                amount: amount(line.price),
            })
            .collect(),
        monthly: amount(t.fees.monthly),
        currency: t.fees.currency.to_string(),
        vat: t.fees.vat.normalize().to_string(),
        energy_fee: amount(t.fees.energy),
        session_fee: amount(t.fees.session),
        roaming_fee: amount(t.fees.roaming),
        from: t.from(),
        until: t.until(),
        version: t.fees.version.clone(),
        reference: offer.reference.clone(),
    })
}

/// A card's number as the provider prints it for an operator.
fn masked(label: &str) -> bool {
    label.strip_prefix("EM-").is_some_and(|s| {
        s.len() == 12
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
    })
}

fn valid_stock(stock: &str) -> bool {
    !stock.is_empty() && stock.len() <= 32
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Intake {
    account: String,
    point: EvseId,
    plan: String,
    stock: String,
}

#[derive(Deserialize)]
struct Previewed {
    account: String,
    card: String,
    operation: String,
    offer: RetailOffer,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

/// `POST /api/contracts/preview`: what a confirmation would issue.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct EnrolmentReview {
    /// Who pays.
    pub account: String,
    /// The card's number.
    pub card: String,
    /// The reference to confirm with.
    pub operation: String,
    /// Under which terms.
    pub offer: OfferView,
    /// Until when it can be confirmed.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub expires_at: OffsetDateTime,
}

async fn preview(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(input): Body<Intake>,
) -> Answer<EnrolmentReview> {
    if !valid_account(&input.account)
        || !valid_stock(&input.stock)
        || input.plan.is_empty()
        || input.plan.len() > 40
    {
        return Err(Problem::invalid());
    }
    let asked = json!({"point": input.point, "plan": input.plan, "stock": input.stock,
        "account": input.account});
    let answer = desk
        .reader
        .operator_action::<Previewed>(&endpoint(&desk, "preview"), &operator.token, &asked)
        .await
        .map_err(|why| Problem::asked("empd", why))?;
    terms(&answer.offer)
        .filter(|_| {
            answer.account == input.account
                && valid_reference(&answer.operation)
                && masked(&answer.card)
                && answer.offer.terms.point == input.point
                && answer.offer.terms.code == input.plan
        })
        .map(|offer| {
            Json(EnrolmentReview {
                account: answer.account,
                card: answer.card,
                operation: answer.operation,
                offer,
                expires_at: answer.expires_at,
            })
        })
        .ok_or(Problem::unavailable("empd"))
}

#[derive(Deserialize)]
struct Receipt {
    withdrawal_status: Option<withdrawal::Stage>,
    lifecycle: Option<lifecycle::AgreementChange>,
    #[serde(default)]
    account: String,
    agreement: String,
    emaid: Emaid,
    card: String,
    reference: String,
    actor: String,
    offer: RetailOffer,
    #[serde(with = "time::serde::rfc3339")]
    at: OffsetDateTime,
}

/// `POST /api/contracts/lookup`: one agreement and what became of it.
#[derive(Debug, Clone, Serialize, JsonSchema)]
pub struct Agreement {
    /// Its reference.
    pub reference: String,
    /// The contract id.
    pub emaid: String,
    /// Who pays; `None` for an agreement that names no account.
    pub account: Option<String>,
    /// The card it was issued with.
    pub card: String,
    /// That card's reference at the provider.
    pub card_reference: String,
    /// Who issued it.
    pub actor: String,
    /// When.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    pub at: OffsetDateTime,
    /// Under which terms.
    pub offer: OfferView,
    /// The last change to it.
    pub change: Option<lifecycle::AgreementChange>,
    /// Where its withdrawal stands.
    pub withdrawal: Option<withdrawal::Stage>,
}

fn agreement(receipt: Receipt, expected: &str) -> Option<Agreement> {
    let consistent = (receipt.account.is_empty() || valid_account(&receipt.account))
        && receipt.agreement == expected
        && valid_reference(&receipt.reference)
        && masked(&receipt.card)
        && receipt.reference[..12].eq_ignore_ascii_case(&receipt.card[3..])
        && receipt.lifecycle.as_ref().is_none_or(|change| {
            change.matches(&receipt.agreement) && change.account == receipt.account
        });
    let offer = terms(&receipt.offer).filter(|_| consistent)?;
    Some(Agreement {
        reference: receipt.agreement,
        emaid: receipt.emaid.to_string(),
        account: (!receipt.account.is_empty()).then_some(receipt.account),
        card: receipt.card,
        card_reference: receipt.reference,
        actor: receipt.actor,
        at: receipt.at,
        offer,
        change: receipt.lifecycle,
        withdrawal: receipt.withdrawal_status,
    })
}

/// An agreement's reference.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    agreement: String,
}

async fn lookup(State(desk): State<Arc<Page>>, Body(asked): Body<Lookup>) -> Answer<Agreement> {
    if !valid_reference(&asked.agreement) {
        return Err(Problem::invalid());
    }
    let receipt = desk
        .reader
        .lookup::<Receipt>(&endpoint(&desk, "lookup"), &json!(asked))
        .await
        .map_err(|why| Problem::read("empd", why))?;
    agreement(receipt, &asked.agreement)
        .map(Json)
        .ok_or(Problem::unavailable("empd"))
}

/// The confirmation, with the order it fulfils when there is one.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Confirm {
    operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    order: Option<OrderLink>,
}

async fn confirm(
    State(desk): State<Arc<Page>>,
    Writer(operator): Writer,
    Body(asked): Body<Confirm>,
) -> Answer<Agreement> {
    if !valid_reference(&asked.operation)
        || asked.order.as_ref().is_some_and(|order| !order.valid())
    {
        return Err(Problem::invalid());
    }
    desk.reader
        .operator_action::<Receipt>(&endpoint(&desk, "confirm"), &operator.token, &json!(asked))
        .await
        .and_then(|receipt| agreement(receipt, &asked.operation).ok_or(Why::Unreadable))
        .map(Json)
        .map_err(|why| Problem::confirmed("empd", why))
}

#[cfg(test)]
mod tests {
    use super::*;

    // 049-seller-intake-lifecycle/SR-143
    #[test]
    fn sr_143_an_order_goes_to_the_confirmation_as_its_sender_wrote_it() {
        let order = OrderLink {
            sender: "esales".into(),
            client_reference: "<script>|1".into(),
            item: "i1".into(),
        };
        assert!(order.valid());
        let sent = json!(Confirm {
            operation: "a".repeat(64),
            order: Some(order.clone()),
        });
        assert_eq!(sent["order"]["client_reference"], "<script>|1");
        assert!(
            !OrderLink {
                item: String::new(),
                ..order
            }
            .valid()
        );
        let none = json!(Confirm {
            operation: "a".repeat(64),
            order: None,
        });
        assert!(none.get("order").is_none());
    }

    #[test]
    fn only_the_providers_own_card_number_is_one() {
        assert!(masked("EM-0123456789AB"));
        for no in ["EM-0123456789ab", "EM-0123", "04A1B2C3D4E5F6"] {
            assert!(!masked(no), "{no}");
        }
    }
}
