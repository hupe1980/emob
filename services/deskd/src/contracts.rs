//! Native enrolment. Forms carry private inputs to the provider in POST bodies.
mod lifecycle;
mod withdrawal;

use core::fmt::Write as _;
use std::sync::Arc;

use axum::extract::rejection::FormRejection;
use axum::extract::{DefaultBodyLimit, Form, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Extension, Router};
use emob_core::{Emaid, EvseId, PartyId, TimeZone};
use emob_service::authority::OperatorAccess;
use emob_service::estate::RetailOffer;
use emob_service::ui::{Lang, escape};
use emob_tariff::Dimension;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;
use time::OffsetDateTime;

use crate::fetch::Why;
use crate::investigation::{Params, moment, post_button, shell, valid_reference, with_status};
use crate::{Page, language, stations, writer};

pub(super) fn routes() -> Router<Arc<Page>> {
    Router::new()
        .route("/contracts", get(index))
        .route("/contracts/preview", post(preview))
        .route("/contracts/confirm", post(confirm))
        .route("/contracts/lookup", post(lookup))
        .route("/contracts/change/preview", post(lifecycle::preview))
        .route("/contracts/change/confirm", post(lifecycle::confirm))
        .layer(DefaultBodyLimit::max(2048))
        .merge(withdrawal::routes())
}

#[derive(Deserialize)]
struct IndexParams {
    lang: Option<String>,
    #[serde(default)]
    page: usize,
    /// An order the enrolment fulfils: `sender|client_reference|item`.
    order: Option<String>,
}

/// `GET /v1/empd/orders`: the `add` items waiting for a card.
#[derive(Deserialize)]
struct Waiting {
    orders: Vec<WaitingOrder>,
}

#[derive(Deserialize)]
struct WaitingOrder {
    sender: String,
    client_reference: String,
    item: String,
    #[serde(default)]
    offer: Option<String>,
}

impl WaitingOrder {
    fn key(&self) -> String {
        format!("{}|{}|{}", self.sender, self.client_reference, self.item)
    }
}

/// The order link `empd` takes on confirmation, from `sender|reference|item`.
fn order_link(key: &str) -> Option<serde_json::Value> {
    let (sender, rest) = key.split_once('|')?;
    let (client_reference, item) = rest.rsplit_once('|')?;
    (!sender.is_empty() && !client_reference.is_empty() && !item.is_empty() && key.len() <= 512)
        .then(|| json!({ "sender": sender, "client_reference": client_reference, "item": item }))
}

fn order_field(order: Option<&str>) -> String {
    order.map_or_else(String::new, |key| {
        format!(
            "<input type=\"hidden\" name=\"order\" value=\"{}\">",
            escape(key)
        )
    })
}

/// Orders another platform placed, each waiting for a card.
fn waiting_orders(waiting: &[WaitingOrder], chosen: Option<&str>, lang: Lang) -> String {
    if waiting.is_empty() {
        return String::new();
    }
    let mut rows = String::new();
    for order in waiting.iter().take(50) {
        let key = order.key();
        let action = if chosen == Some(key.as_str()) {
            format!("<strong>{}</strong>", lang.pick("Ausgewählt", "Selected"))
        } else {
            format!(
                "<form method=\"get\" action=\"/contracts\"><input type=\"hidden\" name=\"lang\" value=\"{tag}\">{field}<button type=\"submit\" class=\"btn ghost\">{label}</button></form>",
                tag = lang.tag(),
                field = order_field(Some(&key)),
                label = lang.pick("Für diese Bestellung anmelden", "Enrol for this order"),
            )
        };
        let _ = write!(
            rows,
            "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{action}</td></tr>",
            escape(&order.sender),
            escape(&order.client_reference),
            escape(order.offer.as_deref().unwrap_or("–")),
        );
    }
    format!(
        "<section class=\"card noprint\"><h2>{heading}</h2><p>{hint}</p><table><thead><tr><th>{sender}</th><th>{reference}</th><th>{offer}</th><th></th></tr></thead><tbody>{rows}</tbody></table></section>",
        heading = lang.pick("Bestellungen warten auf eine Karte", "Orders waiting for a card"),
        hint = lang.pick(
            "Wählen Sie eine Bestellung und melden Sie die Karte an. Die Bestätigung erfüllt die Bestellung und meldet es dem Absender.",
            "Choose an order, then enrol the card. Confirming fulfils the order and tells its sender."
        ),
        sender = lang.pick("Absender", "Sender"),
        reference = lang.pick("Bestellreferenz", "Order reference"),
        offer = lang.pick("Angebot", "Offer"),
    )
}

#[derive(Deserialize)]
struct Options {
    accounts: Vec<crate::retail::AccountChoice>,
    offers: Vec<OptionView>,
}

#[derive(Deserialize)]
struct OptionView {
    point: EvseId,
    provider: PartyId,
    plan: String,
    name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Intake {
    account: String,
    selection: String,
    stock: String,
    #[serde(default)]
    order: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Confirmation {
    operation: String,
    #[serde(default)]
    order: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    agreement: String,
}

#[derive(Deserialize)]
struct Review {
    account: String,
    card: String,
    operation: String,
    offer: RetailOffer,
    #[serde(with = "time::serde::rfc3339")]
    expires_at: OffsetDateTime,
}

#[derive(Deserialize)]
struct Receipt {
    withdrawal_status: Option<withdrawal::Stage>,
    lifecycle: Option<lifecycle::Changed>,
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

fn endpoint(desk: &Page, action: &str) -> String {
    format!(
        "{}/v1/empd/contracts/{action}",
        desk.empd.trim_end_matches('/')
    )
}

fn back(lang: Lang) -> String {
    format!(
        "<p class=\"back noprint\"><a href=\"/contracts?lang={}\">{}</a></p>",
        lang.tag(),
        lang.pick("Zur Vertragsübersicht", "Back to driver contracts")
    )
}

fn failure(code: StatusCode, lang: Lang, message: &str) -> Response {
    with_status(
        shell(
            lang,
            lang.pick("Ladeverträge", "Driver contracts"),
            &format!("<p role=\"alert\">{message}</p>{}", back(lang)),
        ),
        code,
    )
}

fn access_error(lang: Lang) -> Response {
    failure(
        StatusCode::FORBIDDEN,
        lang,
        lang.pick(
            "Öffnen Sie die Vertragsübersicht mit einem Schreibzugang auf dieser Seite.",
            "Open driver contracts on this site with an account that can enrol a card.",
        ),
    )
}

fn invalid(lang: Lang, code: StatusCode) -> Response {
    failure(
        code,
        lang,
        lang.pick(
            "Prüfen Sie die Eingabe und öffnen Sie das Formular erneut.",
            "Check the details and reopen the form.",
        ),
    )
}

fn masked(label: &str) -> bool {
    label.strip_prefix("EM-").is_some_and(|s| {
        s.len() == 12
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'A'..=b'F').contains(&c))
    })
}

fn receipt_lookup(lang: Lang) -> String {
    format!(
        "<section class=\"card noprint\"><h2>{heading}</h2><form method=\"post\" action=\"/contracts/lookup?lang={tag}\" autocomplete=\"off\"><p><label>{reference}<br><input name=\"agreement\" type=\"text\" required minlength=\"64\" maxlength=\"64\" pattern=\"[0-9a-f]{{64}}\" spellcheck=\"false\"></label></p><button type=\"submit\" class=\"btn ghost\">{open}</button></form></section>",
        tag = lang.tag(),
        heading = lang.pick("Vertrag nachschlagen", "Find an agreement"),
        reference = lang.pick("Vertragsreferenz", "Agreement reference"),
        open = lang.pick("Vertrag öffnen", "Open agreement")
    )
}

fn enrol_form(
    offers: &[OptionView],
    accounts: &[crate::retail::AccountChoice],
    requested_page: usize,
    order: Option<&str>,
    lang: Lang,
) -> String {
    const PAGE: usize = 24;
    let last = offers.len().saturating_sub(1) / PAGE;
    let page = requested_page.min(last);
    let mut options = String::new();
    for item in offers.iter().skip(page * PAGE).take(PAGE) {
        let _ = write!(
            options,
            "<option value=\"{point}|{plan}\">{name} · {provider} · {point} ({plan})</option>",
            point = item.point,
            provider = item.provider,
            name = escape(&item.name),
            plan = escape(&item.plan)
        );
    }
    let mut links = String::new();
    for (index, label) in [
        (
            page.checked_sub(1),
            lang.pick("Vorherige Angebote", "Previous offers"),
        ),
        (
            (page < last).then_some(page + 1),
            lang.pick("Weitere Angebote", "Next offers"),
        ),
    ] {
        if let Some(index) = index {
            let _ = write!(
                links,
                "<a class=\"btn ghost\" href=\"/contracts?lang={}&amp;page={index}\">{label}</a>",
                lang.tag()
            );
        }
    }
    let content = if options.is_empty() {
        format!(
            "<p>{}</p>",
            lang.pick(
                "Der Anbieter hat kein Angebot für die Anmeldung freigegeben.",
                "The provider has no offers available for enrolment."
            )
        )
    } else if accounts.is_empty() {
        format!(
            "<p>{}</p>",
            lang.pick(
                "Es ist kein Rechnungskonto eingerichtet.",
                "No billing accounts are configured."
            )
        )
    } else {
        format!(
            "<form method=\"post\" action=\"/contracts/preview?lang={tag}\" autocomplete=\"off\">{ordered}<p><label>{offer}<br><select name=\"selection\" required><option value=\"\">{choose}</option>{options}</select></label></p>{payer}<p><label>{card}<br><input name=\"stock\" type=\"text\" required maxlength=\"32\" pattern=\"[A-Z0-9][A-Z0-9\\-]{{0,31}}\" spellcheck=\"false\" aria-describedby=\"stock-help\"></label><br><small id=\"stock-help\">{help}</small></p><button type=\"submit\" class=\"btn\">{review}</button></form><div class=\"card-controls\">{links}</div>",
            tag = lang.tag(),
            ordered = order_field(order),
            payer = crate::retail::account_field(accounts, lang),
            offer = lang.pick("Tarif und Ladepunkt", "Plan and charging point"),
            choose = lang.pick("Angebot auswählen", "Choose an offer"),
            card = lang.pick("Bestandsnummer der Karte", "Card stock number"),
            help = lang.pick(
                "Die Nummer auf der noch nicht zugeteilten Karte besteht aus Großbuchstaben, Ziffern und Bindestrichen.",
                "Enter the inventory code on the unissued card (uppercase letters, digits and hyphens)."
            ),
            review = lang.pick("Vertrag prüfen", "Review contract")
        )
    };
    format!(
        "<section class=\"card noprint\"><h2>{}</h2>{content}</section>",
        lang.pick("Karte für einen Vertrag anmelden", "Enrol a card")
    )
}

async fn index(
    State(desk): State<Arc<Page>>,
    Extension(access): Extension<OperatorAccess>,
    Query(params): Query<IndexParams>,
    headers: HeaderMap,
) -> Response {
    let lang = language(params.lang.as_deref(), &headers);
    let waiting = if access.can_write() {
        desk.reader
            .fetch::<Waiting>(&format!(
                "{}/v1/empd/orders",
                desk.empd.trim_end_matches('/')
            ))
            .await
            .map(|w| w.orders)
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    // Only an order still waiting is carried into the form.
    let order = params
        .order
        .as_deref()
        .filter(|key| waiting.iter().any(|o| o.key() == *key));
    let (code, mut body) = if !access.can_write() {
        (StatusCode::OK, format!("<p>{}</p>", crate::read_only(lang)))
    } else if let Ok(options) = desk
        .reader
        .fetch::<Options>(&endpoint(&desk, "options"))
        .await
    {
        (
            StatusCode::OK,
            waiting_orders(&waiting, order, lang)
                + &enrol_form(&options.offers, &options.accounts, params.page, order, lang),
        )
    } else {
        let message = lang.pick(
            "Die Angebote des Anbieters sind derzeit nicht verfügbar. Versuchen Sie es später erneut.",
            "Provider offers are temporarily unavailable. Try again later.",
        );
        (
            StatusCode::BAD_GATEWAY,
            format!("<p role=\"alert\">{message}</p>"),
        )
    };
    body.push_str(&receipt_lookup(lang));
    if access.can_write() {
        body.push_str(&withdrawal::link(lang));
    }
    with_status(
        shell(lang, lang.pick("Ladeverträge", "Driver contracts"), &body),
        code,
    )
}

/// The confirmation, carrying the order it fulfils when there is one.
fn confirm_form(operation: &str, order: Option<&str>, label: &str, lang: Lang) -> String {
    format!(
        "<form method=\"post\" class=\"noprint\" action=\"/contracts/confirm?lang={}\"><input type=\"hidden\" name=\"operation\" value=\"{}\">{}<button type=\"submit\" class=\"btn\">{label}</button></form>",
        lang.tag(),
        escape(operation),
        order_field(order)
    )
}

fn action_form(action: &str, name: &str, value: &str, label: &str, lang: Lang) -> String {
    format!(
        "<form method=\"post\" class=\"noprint\" action=\"/contracts/{action}?lang={}\"><input type=\"hidden\" name=\"{name}\" value=\"{}\"><button type=\"submit\" class=\"btn\">{label}</button></form>",
        lang.tag(),
        escape(value)
    )
}

fn terms(offer: &RetailOffer, lang: Lang, zone: &TimeZone) -> Option<String> {
    if offer.terms.reference() != offer.reference {
        return None;
    }
    let t = &offer.terms;
    let tariff = t.retail_tariff().ok()?;
    let prices = emob_tariff::describe_gross(&tariff, t.from()).ok()?;
    let currency = t.fees.currency;
    let amount = |value: Decimal| {
        let mut value = value.normalize();
        value.rescale(value.scale().max(2));
        lang.decimal(value)
    };
    let mut rows = String::new();
    for line in &prices.lines {
        let (dimension, unit) = match line.dimension {
            Dimension::Energy => (lang.pick("Energie", "Energy"), "kWh"),
            Dimension::Flat => (
                lang.pick("Sitzungsgebühr", "Session fee"),
                lang.pick("Sitzung", "session"),
            ),
            Dimension::Time => (lang.pick("Ladezeit", "Charging time"), "min"),
            Dimension::ParkingTime => (lang.pick("Belegung", "Occupancy"), "min"),
        };
        let _ = write!(
            rows,
            "<dt>{dimension}</dt><dd>{} {currency}/{unit}</dd>",
            amount(line.price)
        );
    }
    let until = t.until().map_or_else(
        || lang.pick("auf Weiteres", "Until further notice").to_owned(),
        |at| moment(at, zone, lang),
    );
    Some(format!(
        "<section class=\"card\"><h2>{heading}</h2><p><strong>{name}</strong> · {provider} · {plan}</p><dl class=\"kv\"><dt>{point}</dt><dd>{evse}</dd>{rows}<dt>{monthly}</dt><dd>{amount} {currency}/{month}</dd><dt>{vat}</dt><dd>{rate}%</dd><dt>{from}</dt><dd>{start}</dd><dt>{to}</dt><dd>{until}</dd><dt>{version}</dt><dd>{v}</dd><dt>{digest}</dt><dd><code>{id}</code></dd></dl><details><summary>{breakdown}</summary><dl class=\"kv\"><dt>{energy_fee}</dt><dd>{energy} {currency}/kWh</dd><dt>{flat_fee}</dt><dd>{flat} {currency}/{session}</dd><dt>E-Roaming</dt><dd>{roaming} {currency}/{session}</dd></dl></details></section>",
        heading = lang.pick("Vereinbarte Bruttopreise", "Gross contract prices"),
        name = escape(&t.name),
        provider = t.provider,
        plan = escape(&t.code),
        point = lang.pick("Ladepunkt", "Charging point"),
        evse = t.point,
        monthly = lang.pick("Monatsbeitrag", "Monthly subscription"),
        month = lang.pick("Monat", "month"),
        amount = amount(t.fees.monthly),
        vat = lang.pick("Enthaltene MwSt.", "VAT included"),
        rate = lang.decimal(t.fees.vat.normalize()),
        from = lang.pick("Preis gültig ab", "Price valid from"),
        start = moment(t.from(), zone, lang),
        to = lang.pick("Preis gültig bis", "Price valid until"),
        version = lang.pick("Anbieterpreisstand", "Provider fee version"),
        v = escape(&t.fees.version),
        digest = lang.pick("Preisreferenz", "Offer reference"),
        id = escape(&offer.reference),
        breakdown = lang.pick("Enthaltene Anbietergebühren", "Included provider charges"),
        energy_fee = lang.pick("Energieaufschlag", "Energy surcharge"),
        flat_fee = lang.pick("Sitzungsaufschlag", "Session surcharge"),
        energy = amount(t.fees.energy),
        flat = amount(t.fees.session),
        roaming = amount(t.fees.roaming),
        session = lang.pick("Sitzung", "session"),
    ))
}

fn review_view(
    review: &Review,
    order: Option<&str>,
    lang: Lang,
    zone: &TimeZone,
) -> Option<Response> {
    let price = terms(&review.offer, lang, zone)?;
    let body = format!("<section class=\"card\"><h2>{heading}</h2><dl class=\"kv\"><dt>{payer}</dt><dd>{account}</dd><dt>{card}</dt><dd>{masked}</dd><dt>{by}</dt><dd>{expiry}</dd></dl><p>{effect}</p></section>{price}<div class=\"card-controls\">{confirm}{back}</div>",
        heading=lang.pick("Karte anmelden","Enrol card"),card=lang.pick("Kartennummer des Anbieters","Provider card number"),masked=escape(&review.card),by=lang.pick("Bestätigen bis","Confirm by"),expiry=moment(review.expires_at,zone,lang),
        payer=crate::retail::account_label(lang),account=escape(&review.account),
        effect=lang.pick("Mit der Bestätigung teilt der Anbieter die Karte für diesen Ladepunkt und genau diesen Preisstand zu.","Confirmation issues the card for online charging at this point under these exact terms."),
        confirm=confirm_form(&review.operation,order,lang.pick("Vertrag anlegen und Karte zuteilen","Confirm enrolment"),lang),back=back(lang));
    Some(shell(
        lang,
        lang.pick("Ladevertrag prüfen", "Review driver contract"),
        &body,
    ))
}

fn error_page(error: Why, lang: Lang, action: &str) -> Response {
    match error {
        Why::Refused => access_error(lang),
        Why::Status(404) if action == "change" => failure(StatusCode::NOT_FOUND,lang,lang.pick("Vertrag oder Ersatzkarte unbekannt. Prüfen Sie die eingegebenen Angaben.","Agreement or replacement card not found. Check the details you entered.")),
        Why::Status(409) if action == "change" => failure(StatusCode::CONFLICT,lang,lang.pick("Der Vertrag oder die Karte wurde geändert. Prüfen Sie den aktuellen Vertrag.","The agreement or card has changed. Reopen the agreement to review its current state.")),
        Why::Status(404) if action == "lookup" => failure(StatusCode::NOT_FOUND,lang,lang.pick("Zu dieser Referenz wurde kein Vertrag gefunden.","No agreement was found for this reference.")),
        Why::Status(404) => failure(StatusCode::NOT_FOUND,lang,lang.pick("Die Bestandsnummer oder das gewählte Angebot ist unbekannt. Prüfen Sie beides.","The stock number or selected offer could not be found. Check both details.")),
        Why::Status(409) => failure(StatusCode::CONFLICT,lang,lang.pick("Die Vorschau ist nicht mehr gültig oder die Karte wurde bereits zugeteilt. Prüfen Sie die Vertragsreferenz und fordern Sie bei Bedarf eine neue Vorschau an.","The review is no longer current or the card has already been issued. Check the agreement reference before starting another review.")),
        Why::Status(400 | 422) => invalid(lang, StatusCode::BAD_REQUEST),
        _ => failure(StatusCode::BAD_GATEWAY,lang,lang.pick("Der Anbieter ist derzeit nicht verfügbar. Versuchen Sie es später erneut.","The provider is currently unavailable. Try again later.")),
    }
}

fn valid_stock(stock: &str) -> bool {
    !stock.is_empty() && stock.len() <= 32
}

async fn preview(
    State(desk): State<Arc<Page>>,
    Extension(access): Extension<OperatorAccess>,
    Query(params): Query<Params>,
    headers: HeaderMap,
    input: Result<Form<Intake>, FormRejection>,
) -> Response {
    let lang = language(params.lang.as_deref(), &headers);
    let Ok(token) = writer(&headers, access) else {
        return access_error(lang);
    };
    let Form(input) = match input {
        Ok(form) => form,
        Err(error) => return invalid(lang, error.status()),
    };
    let Some((point, plan)) = input.selection.split_once('|') else {
        return invalid(lang, StatusCode::BAD_REQUEST);
    };
    if input
        .order
        .as_deref()
        .is_some_and(|key| order_link(key).is_none())
        || !crate::retail::valid_account(&input.account)
        || !valid_stock(&input.stock)
        || plan.is_empty()
        || plan.len() > 40
        || point.parse::<EvseId>().is_err()
    {
        return invalid(lang, StatusCode::BAD_REQUEST);
    }
    let payload = json!({"point":point,"plan":plan,"stock":input.stock,"account":input.account});
    match desk
        .reader
        .operator_action::<Review>(&endpoint(&desk, "preview"), &token, &payload)
        .await
    {
        Ok(r)
            if r.account == input.account
                && valid_reference(&r.operation)
                && masked(&r.card)
                && valid_reference(&r.offer.reference)
                && r.offer.terms.point.to_string() == point
                && r.offer.terms.code == plan =>
        {
            review_view(&r, input.order.as_deref(), lang, &desk.zone)
                .unwrap_or_else(|| error_page(Why::Unreadable, lang, "preview"))
        }
        Ok(_) => error_page(Why::Unreadable, lang, "preview"),
        Err(e) => error_page(e, lang, "preview"),
    }
}

fn receipt_view(
    receipt: &Receipt,
    expected: &str,
    may_write: bool,
    lang: Lang,
    zone: &TimeZone,
) -> Option<Response> {
    if (!receipt.account.is_empty() && !crate::retail::valid_account(&receipt.account))
        || receipt.agreement != expected
        || !valid_reference(&receipt.reference)
        || !masked(&receipt.card)
        || !receipt.reference[..12].eq_ignore_ascii_case(&receipt.card[3..])
        || !valid_reference(&receipt.offer.reference)
    {
        return None;
    }
    let pricing = terms(&receipt.offer, lang, zone)?;
    let withdrawn = receipt.withdrawal_status == Some(withdrawal::Stage::Approved);
    let mut lifecycle = lifecycle::section(receipt, may_write && !withdrawn, zone, lang)?;
    if withdrawn {
        let _ = write!(
            lifecycle,
            "<section class=\"card\"><h2>{}</h2><p>{}</p></section>",
            lang.pick("Widerruf anerkannt", "Withdrawal approved"),
            lang.pick(
                "Der Anbieter verweigert die nächste Online-Autorisierung.",
                "The provider will refuse the next online charging authorization."
            )
        );
    }
    if may_write {
        lifecycle.push_str(&withdrawal::open_case(&receipt.agreement, lang));
    }
    let body = format!(
        "<section class=\"card\"><h2>{issued}</h2><dl class=\"kv\"><dt>{reference}</dt><dd><code>{agreement}</code></dd><dt>eMAID</dt><dd>{emaid}</dd><dt>{payer}</dt><dd>{account}</dd><dt>{card}</dt><dd>{masked}</dd><dt>{operator}</dt><dd>{actor}</dd><dt>{at_label}</dt><dd>{at}</dd></dl></section>{pricing}{lifecycle}<div class=\"card-controls\">{history}{back}</div>",
        issued = lang.pick("Vertrag angelegt", "Agreement issued"),
        reference = lang.pick("Vertragsreferenz", "Agreement reference"),
        agreement = escape(&receipt.agreement),
        emaid = receipt.emaid,
        payer = crate::retail::account_label(lang),
        account = if receipt.account.is_empty() {
            lang.pick("Keine Zuordnung", "Unassigned").to_owned()
        } else {
            escape(&receipt.account)
        },
        card = lang.pick("Kartennummer des Anbieters", "Provider card number"),
        masked = escape(&receipt.card),
        operator = lang.pick("Angelegt durch", "Issued by"),
        actor = escape(&receipt.actor),
        at_label = lang.pick("Zeitpunkt", "Issued at"),
        at = moment(receipt.at, zone, lang),
        history = post_button(
            "reference",
            &receipt.reference,
            None,
            lang.pick("Kartenstatus öffnen", "Open card status"),
            lang
        ),
        back = back(lang)
    );
    Some(shell(
        lang,
        lang.pick("Ladevertrag", "Driver contract"),
        &body,
    ))
}

async fn lookup(
    State(desk): State<Arc<Page>>,
    Extension(access): Extension<OperatorAccess>,
    Query(params): Query<Params>,
    headers: HeaderMap,
    input: Result<Form<Lookup>, FormRejection>,
) -> Response {
    let lang = language(params.lang.as_deref(), &headers);
    if !stations::same_origin(&headers) {
        return failure(
            StatusCode::FORBIDDEN,
            lang,
            lang.pick(
                "Öffnen Sie die Vertragssuche auf dieser Seite.",
                "Start the agreement search on this site.",
            ),
        );
    }
    let Form(query) = match input {
        Ok(form) => form,
        Err(e) => return invalid(lang, e.status()),
    };
    if !valid_reference(&query.agreement) {
        return invalid(lang, StatusCode::BAD_REQUEST);
    }
    match desk
        .reader
        .lookup::<Receipt>(
            &endpoint(&desk, "lookup"),
            &json!({"agreement":query.agreement}),
        )
        .await
    {
        Ok(r) => receipt_view(&r, &query.agreement, access.can_write(), lang, &desk.zone)
            .unwrap_or_else(|| error_page(Why::Unreadable, lang, "lookup")),
        Err(e) => error_page(e, lang, "lookup"),
    }
}

fn unconfirmed(id: &str, order: Option<&str>, lang: Lang) -> Response {
    let body=format!("<p role=\"alert\">{message}</p><p>{reference} <code>{id}</code></p><div class=\"card-controls\">{check}{retry}</div>{back}",
        message=lang.pick("Die Bestätigung des Anbieters fehlt. Der Vertrag kann bereits bestehen. Prüfen Sie zuerst die Vertragsreferenz.","The provider’s response is unavailable. The agreement may already exist. Look up its reference first."),
        reference=lang.pick("Vertragsreferenz","Agreement reference"),id=escape(id),
        check=action_form("lookup","agreement",id,lang.pick("Vertrag suchen","Check agreement"),lang),
        retry=confirm_form(id,order,lang.pick("Dieselbe Bestätigung wiederholen","Retry this confirmation"),lang),back=back(lang));
    with_status(
        shell(
            lang,
            lang.pick("Vertragsstatus prüfen", "Check agreement status"),
            &body,
        ),
        StatusCode::BAD_GATEWAY,
    )
}

async fn confirm(
    State(desk): State<Arc<Page>>,
    Extension(access): Extension<OperatorAccess>,
    Query(params): Query<Params>,
    headers: HeaderMap,
    input: Result<Form<Confirmation>, FormRejection>,
) -> Response {
    let lang = language(params.lang.as_deref(), &headers);
    let Ok(token) = writer(&headers, access) else {
        return access_error(lang);
    };
    let Form(input) = match input {
        Ok(form) => form,
        Err(e) => return invalid(lang, e.status()),
    };
    let link = input.order.as_deref().map(order_link);
    if !valid_reference(&input.operation) || matches!(link, Some(None)) {
        return invalid(lang, StatusCode::BAD_REQUEST);
    }
    let mut payload = json!({"operation":input.operation});
    if let Some(Some(link)) = link {
        payload["order"] = link;
    }
    let order = input.order.as_deref();
    match desk
        .reader
        .operator_action::<Receipt>(&endpoint(&desk, "confirm"), &token, &payload)
        .await
    {
        Ok(r) => receipt_view(&r, &input.operation, true, lang, &desk.zone)
            .unwrap_or_else(|| unconfirmed(&input.operation, order, lang)),
        Err(Why::Status(404 | 409)) => {
            let message = lang.pick(
                "Diese Vorschau ist nicht mehr gültig. Prüfen Sie, ob ein Vertrag vorliegt, oder wählen Sie ein aktuelles Angebot.",
                "This review is no longer current. Check for an existing agreement or review a current offer.",
            );
            let check = action_form(
                "lookup",
                "agreement",
                &input.operation,
                lang.pick("Vertrag suchen", "Check agreement"),
                lang,
            );
            with_status(
                shell(
                    lang,
                    lang.pick("Vertragsstatus prüfen", "Check agreement status"),
                    &format!("<p role=\"alert\">{message}</p>{check}{}", back(lang)),
                ),
                StatusCode::CONFLICT,
            )
        }
        Err(e @ (Why::Refused | Why::Status(400 | 422))) => error_page(e, lang, "confirm"),
        Err(_) => unconfirmed(&input.operation, order, lang),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offer_pages_keep_every_selection_reachable_in_both_languages() {
        let offers: Vec<_> = (1..=256)
            .map(|number| OptionView {
                point: "DE*ABC*E00001".parse().unwrap(),
                provider: "DE*MSP".parse().unwrap(),
                plan: format!("plan-{number}"),
                name: "<&>".repeat(53),
            })
            .collect();
        let accounts = serde_json::from_value::<Vec<crate::retail::AccountChoice>>(
            json!([{"id":"PAYER-PRIVATE","kind":"private"}]),
        )
        .unwrap();
        for (lang, next, previous) in [
            (Lang::De, "Weitere Angebote", "Vorherige Angebote"),
            (Lang::En, "Next offers", "Previous offers"),
        ] {
            let mut choices = 0;
            for page in 0..11 {
                let form = enrol_form(&offers, &accounts, page, None, lang);
                choices += form.matches("DE*ABC*E00001|plan-").count();
                assert!(
                    form.contains("&lt;&amp;&gt;") && !form.contains("<&>") && form.len() < 150_000
                );
                assert_eq!(form.contains(next), page < 10);
                assert_eq!(form.contains(previous), page > 0);
            }
            assert_eq!(choices, 256);
            assert!(enrol_form(&offers, &accounts, usize::MAX, None, lang).contains("plan-256"));
            assert!(!enrol_form(&[], &accounts, 0, None, lang).contains("/contracts/preview"));
        }
    }

    // 049-seller-intake-lifecycle/SR-143
    #[test]
    fn sr_143_a_waiting_order_is_shown_escaped_and_carried_to_the_confirmation() {
        let order = WaitingOrder {
            sender: "esales".into(),
            client_reference: "<script>|1".into(),
            item: "i1".into(),
            offer: Some("plan-<b>".into()),
        };
        for lang in [Lang::De, Lang::En] {
            let page = waiting_orders(std::slice::from_ref(&order), None, lang);
            assert!(!page.contains("<script>") && !page.contains("plan-<b>"));
            assert!(page.contains("&lt;script&gt;|1"));
        }
        let link = order_link(&order.key()).expect("a well-formed key");
        assert_eq!(link["client_reference"], "<script>|1");
        assert_eq!(link["item"], "i1");
        assert!(order_link("esales|").is_none() && order_link("nobar").is_none());
        let form = confirm_form(&"a".repeat(64), Some(&order.key()), "Go", Lang::En);
        assert!(form.contains("name=\"order\""));
        assert!(waiting_orders(&[], None, Lang::En).is_empty());
    }
}
