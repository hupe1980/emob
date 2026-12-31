//! `billd`, started: the books folded, the receiver mounted, the calendar that
//! closes a month once it has ended.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use emob_billing::{Counterparty, PaymentDetails, Specification, TaxStatus};
use emob_service::estate::{
    Billing, BillingSection, Env, InvoiceSpecification, Parties, Partner, Services, Staff,
};
use emob_service::head::SigningKey;
use emob_service::journal::{Journal as _, Store};
use emob_service::vault::DataKey;
use emob_service::{Actor, Identity, Readiness, Server, Shutdown};
use serde::Deserialize;

use crate::{Books, ChartOfAccounts, Closing, Numbering};

/// The probe `/readyz` names while it waits.
pub const NUMBERING: &str = "numbering";

/// The variable holding the data key billd's journal is sealed under: 32 random
/// bytes, base64.
pub const DATA_KEY: &str = "BILLD_DATA_KEY";

/// billd's journal, sealed under [`DATA_KEY`], because its CDRs carry the
/// card's UID and its invoices the debtor's name and IBAN. billd refuses to
/// start on a journal written under another key.
///
/// After every append the head is signed under `BILLD_SIGNING_KEY` into
/// `<journal>.head`, so a journal cut at its end, which the chain alone cannot
/// show, is refused at start.
pub type Journal = Store;

/// How often the calendar looks for a month that has ended.
const TICK: std::time::Duration = std::time::Duration::from_hours(1);

/// What `billd` reads of the estate.
#[derive(Debug, Clone, Deserialize)]
pub struct Estate {
    /// Whom to tell about a vulnerability: `/.well-known/security.txt`.
    #[serde(default)]
    pub security: Option<emob_service::estate::Security>,
    /// Where this estate runs: the `source` of every event.
    pub deployment: emob_service::estate::Deployment,
    /// The operator.
    pub parties: Parties,
    /// Whom invoices go to.
    #[serde(default)]
    pub partners: Vec<Partner>,
    /// The operator's invoicing identity.
    pub billing: BillingSection,
    /// Public receipt origin from the station owner.
    #[serde(default)]
    pub receipts: Option<emob_service::estate::ReceiptSection>,
    /// Where the staff sign in, and what each role lets them do.
    #[serde(default)]
    pub staff: Option<Staff>,
    /// The webhook secret.
    pub services: Services,
    /// Systems outside the estate that receive events.
    #[serde(default)]
    pub subscribers: Vec<emob_service::estate::Subscriber>,
    /// The agents that may prepare a cancellation.
    #[serde(default)]
    pub agents: Vec<emob_service::estate::Agent>,
    /// Where the estate file is: the manifests are named beside it.
    #[serde(skip)]
    pub dir: PathBuf,
    /// The account system closed retail months and partner invoices are handed to.
    #[serde(default)]
    pub account_system: Option<emob_service::estate::AccountSystem>,
    /// The payers whose bills it issues.
    #[serde(default)]
    pub retail_accounts: Vec<emob_service::estate::RetailAccount>,
}

impl Estate {
    /// Token issuers whose signed CDRs this estate can account for.
    #[must_use]
    pub fn billing_issuers(&self) -> Vec<emob_core::PartyId> {
        let mut issuers = self
            .partners
            .iter()
            .map(|p| p.party.clone())
            .collect::<Vec<_>>();
        if self.billing.retail_seller.is_some() && !issuers.contains(&self.parties.provider) {
            issuers.push(self.parties.provider.clone());
        }
        issuers
    }
}

/// The party on an invoice.
#[must_use]
pub fn counterparty(billing: &Billing) -> Counterparty {
    let party = Counterparty::new(
        &billing.name,
        &billing.city,
        TaxStatus::business(&billing.country, &billing.vat_id),
    );
    let party = match (&billing.street, &billing.post_code) {
        (Some(street), Some(post_code)) => party.at(street, post_code),
        _ => party,
    };
    match &billing.electronic_address {
        // UNTDID 3155 / EAS `EM`: an e-mail address.
        Some(address) => party.reachable_at(address, "EM"),
        None => party,
    }
}

/// How a partner pays, from the estate: its mandate under the operator's
/// creditor identifier (SEPA direct debit, BG-19), else a transfer to the
/// operator's account (BG-17), else nothing stated.
///
/// A mandate without a creditor identifier states no collection: `BR-DE-30` and
/// `BR-DE-31` need both.
#[must_use]
pub fn payment(estate: &Estate, partner: &Partner) -> Option<PaymentDetails> {
    let billing = &estate.billing;
    if let (Some(mandate), Some(creditor)) = (&partner.mandate, &billing.creditor_id) {
        return Some(PaymentDetails::DirectDebit {
            mandate_reference: mandate.reference.clone(),
            creditor_identifier: creditor.clone(),
            debited_iban: mandate.iban.clone(),
        });
    }
    billing
        .iban
        .as_ref()
        .map(|iban| PaymentDetails::CreditTransfer {
            iban: iban.clone(),
            holder: Some(billing.seller.name.clone()),
        })
}

/// The EN 16931 specification a partner's documents are written in.
#[must_use]
pub const fn specification(partner: &Partner) -> Specification {
    match partner.specification {
        InvoiceSpecification::En16931 => Specification::Core,
        InvoiceSpecification::Xrechnung => Specification::XRechnung,
    }
}

/// The closing of one partner's month.
#[must_use]
pub fn closing(
    estate: &Estate,
    partner: &Partner,
    year: i32,
    month: time::Month,
    issued_on: time::Date,
) -> Closing {
    Closing {
        partner: partner.party.clone(),
        year,
        month,
        issued_on,
        seller: match &estate.billing.contact {
            Some(contact) => counterparty(&estate.billing.seller).contactable(
                &contact.name,
                &contact.phone,
                &contact.email,
            ),
            None => counterparty(&estate.billing.seller),
        },
        buyer: counterparty(&partner.billing),
        vat_rate: estate.billing.vat_rate,
        specification: specification(partner),
        payment: payment(estate, partner),
        buyer_reference: partner.buyer_reference.clone(),
    }
}

/// What a `billd` is started with.
pub struct Options {
    /// The HTTP address.
    pub http: SocketAddr,
    /// The operations listener: `/livez`, `/readyz`, `/metrics` (port `0` in a test).
    pub ops: SocketAddr,
    /// The journal file.
    pub journal: PathBuf,
    /// The estate.
    pub estate: Estate,
    /// Where secrets are looked up.
    pub env: Env,
    /// The stop signal.
    pub shutdown: Shutdown,
    /// Who this is.
    pub identity: Identity,
}

/// A `billd` that is running.
pub struct Running {
    /// Where it answers.
    pub http: SocketAddr,
    /// Where the probes and metrics answer.
    pub ops: SocketAddr,
    /// The books.
    pub books: Arc<Mutex<Books<Journal>>>,
    /// The key the invoice pages are linked under.
    pub invoices: Arc<crate::invoice_page::Invoices>,
    /// The estate it runs on.
    pub estate: Estate,
    shutdown: Shutdown,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    /// Stop as a crash would.
    pub async fn kill(self) {
        for task in &self.tasks {
            task.abort();
        }
        for task in self.tasks {
            let _ = task.await;
        }
    }

    /// Wait for the shutdown signal and the drain.
    pub async fn wait(self) {
        self.shutdown.wait().await;
        for task in self.tasks {
            let _ = task.await;
        }
    }
}

fn lock<T>(held: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    held.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The agents that may prepare a cancellation, by the client they sign in as.
fn preparers(estate: &Estate) -> Result<emob_service::Agents> {
    let listed = estate
        .agents
        .iter()
        .map(|agent| Ok((agent.client_id.clone(), Actor::agent(&agent.name)?)))
        .collect::<Result<Vec<_>>>()?;
    Ok(emob_service::Agents::of(
        estate.staff.as_ref(),
        listed,
        emob_service::system_clock(),
    )?)
}

/// The partners whose invoices the account system collects, where one is
/// configured: at issue, or after the operator system took them where
/// `[billing.delivery]` names one.
///
/// # Errors
///
/// An account or contract reference the account system would refuse.
pub fn collecting(
    estate: &Estate,
    clock: &emob_service::Clock,
) -> Result<Option<crate::books::Collecting>> {
    let mut accounts = std::collections::BTreeMap::new();
    for partner in &estate.partners {
        if let Some(account) = &partner.account_system {
            account.validate()?;
            accounts.insert(partner.party.clone(), account.clone());
        }
    }
    Ok(estate
        .account_system
        .as_ref()
        .map(|_| crate::books::Collecting {
            accounts,
            at_issue: estate.billing.delivery.is_none(),
            clock: Arc::clone(clock),
        }))
}

/// Close every ended month of every partner that has records on no document,
/// oldest first, missed months and late records included. The facts name
/// [`Actor::Timer`].
pub fn close_what_is_due<J: emob_service::journal::Journal>(
    books: &Mutex<Books<J>>,
    estate: &Estate,
    today: time::Date,
) {
    for partner in &estate.partners {
        let open = lock(books).state().open_months(&partner.party);
        for (year, month) in open {
            if (year, u8::from(month)) >= (today.year(), u8::from(today.month())) {
                continue;
            }
            let period = crate::period_key(&partner.party, year, month);
            let closing = closing(estate, partner, year, month, today);
            match lock(books).close(&Actor::Timer, &closing) {
                Ok(Some(number)) => tracing::info!(%number, %period, "a month closed"),
                Ok(None) => {}
                Err(error) => tracing::error!(%error, %period, "a month could not be closed"),
            }
        }
    }
}

/// The operator system's dispatcher, where the estate configures one: the
/// secret resolved, the target refused unless https or loopback.
fn dispatcher(
    estate: &Estate,
    env: &Env,
    list: &[emob_service::estate::Subscription],
    internal: &emob_service::webhook::Secret,
) -> Result<Option<crate::deliver::Dispatcher>> {
    let Some(delivery) = &estate.billing.delivery else {
        return Ok(None);
    };
    let secret = delivery.signing_key(env, list, Some(internal))?;
    Ok(Some(crate::deliver::Dispatcher::new(
        &delivery.url,
        secret,
        emob_service::cloudevent::Emitter::new(&estate.deployment, "billd"),
        std::time::Duration::from_secs(10),
    )?))
}

/// Drain the dispatcher every `every` until shutdown.
fn dispatching(
    dispatcher: crate::deliver::Dispatcher,
    books: Arc<Mutex<Books<Journal>>>,
    invoices: Arc<crate::invoice_page::Invoices>,
    stopping: Shutdown,
    every: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        loop {
            tokio::select! {
                _ = ticker.tick() => { dispatcher.drain(&books, &invoices).await; }
                () = stopping.wait() => return,
            }
        }
    })
}

/// The wire encoding to assign to newly issued invoices.
#[must_use]
pub fn delivery_syntax(estate: &Estate) -> emob_billing::Syntax {
    match estate
        .billing
        .delivery
        .as_ref()
        .map(|d| d.syntax)
        .unwrap_or_default()
    {
        emob_service::estate::InvoiceSyntax::Ubl => emob_billing::Syntax::Ubl,
        emob_service::estate::InvoiceSyntax::Cii => emob_billing::Syntax::Cii,
    }
}

/// The loops that hand issued invoices on: to the operator system, where
/// one is configured, and to the subscribers that take them.
fn deliveries(
    dispatcher: Option<crate::deliver::Dispatcher>,
    subscribers: crate::deliver::Subscribers,
    books: &Arc<Mutex<Books<Journal>>>,
    invoices: &Arc<crate::invoice_page::Invoices>,
    shutdown: &Shutdown,
    every: std::time::Duration,
) -> Vec<tokio::task::JoinHandle<()>> {
    let mut tasks = Vec::new();
    if !subscribers.names().is_empty() {
        tasks.push(announcing(
            subscribers,
            Arc::clone(books),
            Arc::clone(invoices),
            shutdown.clone(),
            every,
        ));
    }
    if let Some(dispatcher) = dispatcher {
        tasks.push(dispatching(
            dispatcher,
            Arc::clone(books),
            Arc::clone(invoices),
            shutdown.clone(),
            every,
        ));
    }
    tasks
}

/// Drain the subscribers every `every` until shutdown.
fn announcing(
    subscribers: crate::deliver::Subscribers,
    books: Arc<Mutex<Books<Journal>>>,
    invoices: Arc<crate::invoice_page::Invoices>,
    stopping: Shutdown,
    every: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(every);
        loop {
            tokio::select! {
                _ = ticker.tick() => { subscribers.drain(&books, &invoices).await; }
                () = stopping.wait() => return,
            }
        }
    })
}

/// The account system, where the estate names one: its secrets resolved and
/// its own, its URL refused unless https or loopback.
fn account_system(
    estate: &Estate,
    env: &Env,
    list: &[emob_service::estate::Subscription],
    internal: &emob_service::webhook::Secret,
    key: &Arc<DataKey>,
) -> Result<Option<Arc<crate::handover::System>>> {
    emob_service::estate::led_accounts(estate.account_system.as_ref(), &estate.retail_accounts)?;
    let Some(system) = &estate.account_system else {
        return Ok(None);
    };
    Ok(Some(Arc::new(crate::handover::System::new(
        &system.url,
        system.credentials(env, list, Some(internal))?,
        emob_service::cloudevent::Emitter::new(&estate.deployment, "billd"),
        estate.retail_accounts.clone(),
        Arc::clone(key),
        estate.parties.provider.clone(),
    )?)))
}

/// The invoice pages' key, kept beside the journal.
fn invoice_pages(
    journal: &std::path::Path,
    estate: &Estate,
) -> Result<Arc<crate::invoice_page::Invoices>> {
    let beside = journal.parent().unwrap_or(std::path::Path::new("."));
    Ok(Arc::new(
        crate::invoice_page::Invoices::open(beside, estate.billing.public_url.as_deref())
            .context("opening billd's invoice.key")?,
    ))
}

/// Close what is due, and erase what passed its retention, every [`TICK`]
/// until shutdown.
fn calendar(
    books: Arc<Mutex<Books<Journal>>>,
    estate: Estate,
    clock: emob_service::Clock,
    stopping: Shutdown,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(TICK);
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let zone = &estate.billing.time_zone;
                    close_what_is_due(&books, &estate, zone.local(clock()).date);
                    // Retention runs by the journal's own clock.
                    let today = zone.local(time::OffsetDateTime::now_utc()).date;
                    if let Err(error) = lock(&books).sweep(today) {
                        tracing::error!(%error, "personal data past its retention was not erased");
                    }
                }
                () = stopping.wait() => return,
            }
        }
    })
}

/// The longest wait between two passes while the account system does not answer.
const BACKOFF: std::time::Duration = std::time::Duration::from_mins(5);

/// Hand over what is due and read the feed, every `every`. While the account
/// system does not answer, or something waits to be tried again, each wait is
/// twice as long, up to [`BACKOFF`].
fn handing_over(
    system: Arc<crate::handover::System>,
    books: Arc<Mutex<Books<Journal>>>,
    clock: emob_service::Clock,
    stopping: Shutdown,
    every: std::time::Duration,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut wait = every;
        loop {
            let now = clock();
            let passed = crate::handover::pass(&books, &system, now).await;
            if passed != crate::handover::Passed::Stopped {
                crate::handover::feed::read(&books, &system, now).await;
            }
            wait = if passed == crate::handover::Passed::Through {
                every
            } else {
                (wait * 2).min(BACKOFF)
            };
            tokio::select! {
                () = tokio::time::sleep(wait) => {}
                () = stopping.wait() => return,
            }
        }
    })
}

/// billd's journal, sealed and signed, folded into its books.
async fn open_books(
    journal: &std::path::Path,
    estate: &Estate,
    env: &Env,
    key: Arc<DataKey>,
) -> Result<Books<Journal>> {
    let signing = SigningKey::for_daemon("billd", env)?;
    let file = Store::options()
        .named("billd")
        .signed(signing)
        .sealed(key, "billd/journal")
        // Accounting vouchers: eight years `[AO §147(3)]` `[UStG §14b(1)]`.
        .retained(8)
        .file_waiting(journal)
        .await
        .context("opening billd's journal against its signed head")?;
    let mut books = Books::open(
        "emob",
        estate.billing.time_zone.clone(),
        Numbering::series(estate.billing.series.clone()),
        ChartOfAccounts::new(),
        file,
    )
    .context("folding billd's journal")?;
    crate::deliver::book_accepted(&mut books);
    tracing::info!(
        documents = books.state().documents().count(),
        received = books.state().received().count(),
        head = books
            .journal()
            .head()
            .map(|h| h.position)
            .unwrap_or_default(),
        "the books are what the journal says they are"
    );
    Ok(books)
}

/// Start `billd`.
///
/// # Errors
///
/// An unset secret, data key or signing key, a journal that does not fold
/// (one sealed under another `BILLD_DATA_KEY` among them) or is shorter than
/// the head billd last signed, an address that cannot be bound.
pub async fn run(options: Options) -> Result<Running> {
    run_with_clock(options, emob_service::system_clock()).await
}

/// The estate's own webhook secret and its subscribers, each with a key of its own.
fn delivery_keys(
    estate: &Estate,
    env: &emob_service::estate::Env,
) -> Result<(
    emob_service::webhook::Secret,
    Vec<emob_service::estate::Subscription>,
)> {
    let secret = emob_service::estate::webhook_secret(&estate.services, env)?;
    let list = emob_service::estate::subscriptions(&estate.subscribers, env)?;
    emob_service::estate::separate_subscriber_keys(&list, &secret)?;
    Ok((secret, list))
}

/// The receiver of signed records, the view and the signed journal head.
fn received(
    estate: &Estate,
    books: &Arc<Mutex<Books<Journal>>>,
    secret: emob_service::webhook::Secret,
    service: &emob_service::config::Secret,
    operators: emob_service::Operators,
) -> axum::Router {
    let latest = lock(books).journal().latest();
    crate::receive::router(
        crate::receive::Shared {
            books: Arc::clone(books),
            secret,
            partners: estate.billing_issuers(),
            provider: estate
                .billing
                .retail_seller
                .as_ref()
                .map(|_| estate.parties.provider.clone()),
            csmsd: estate.deployment.source("csmsd"),
            roamd: estate.deployment.source("roamd"),
            refused: Arc::new(AtomicU64::new(0)),
        },
        latest,
        emob_service::Token::new(service.expose()),
        operators,
    )
}

/// What holds an agent to its key, its manifest and a pause.
fn agents_gate(
    estate: &Estate,
    service: &emob_service::Secret,
) -> Result<crate::cancel::agent::Gate> {
    Ok(crate::cancel::agent::Gate::new(
        emob_service::estate::agents(&estate.agents, &estate.dir)?,
        emob_service::agent::Pauses::new(
            &estate.services.csmsd,
            emob_service::Secret::new(service.expose()),
        )?,
    )?)
}

/// Start billing with a supplied business clock used to determine closed retail periods.
///
/// # Errors
/// As [`run`].
pub async fn run_with_clock(options: Options, clock: emob_service::Clock) -> Result<Running> {
    let Options {
        http,
        ops,
        journal,
        estate,
        env,
        shutdown,
        identity,
    } = options;
    let (secret, list) = delivery_keys(&estate, &env)?;
    let operators =
        emob_service::Operators::of(estate.staff.as_ref(), emob_service::system_clock())?;
    let collecting = collecting(&estate, &clock)?;
    let service = emob_service::estate::service_credential(&estate.services, &env)?;
    let dispatcher = dispatcher(&estate, &env, &list, &secret)?;

    let key = Arc::new(DataKey::from_env(DATA_KEY, &env)?);
    let account_system = account_system(&estate, &env, &list, &secret, &key)?;
    let subscribers = crate::deliver::Subscribers::new(
        list,
        emob_service::cloudevent::Emitter::new(&estate.deployment, "billd"),
        std::time::Duration::from_secs(10),
    )?;
    let readiness = Readiness::new().expecting(NUMBERING);
    let books = open_books(&journal, &estate, &env, Arc::clone(&key))
        .await?
        .delivering_to(subscribers.names(), delivery_syntax(&estate))
        .collected_by(collecting);
    let invoices = invoice_pages(&journal, &estate)?;

    readiness.up(NUMBERING);
    let books = Arc::new(Mutex::new(books));

    let partner_invoices = crate::cancel::http::router(
        crate::cancel::http::Shared {
            books: Arc::clone(&books),
            invoices: Arc::clone(&invoices),
            estate: estate.clone(),
            clock: Arc::clone(&clock),
            gate: agents_gate(&estate, &service)?,
        },
        operators.clone(),
        preparers(&estate)?,
    );
    let retail = crate::retail::router(
        Arc::clone(&books),
        &estate,
        Arc::clone(&clock),
        operators.clone(),
        key,
    )?;
    let handovers =
        crate::handover::http::router(&books, account_system.as_ref(), operators.clone());
    let routes = received(&estate, &books, secret, &service, operators)
        .merge(subscribers.recovery(Arc::clone(&books), Arc::clone(&invoices)))
        .merge(retail)
        .merge(crate::invoice_page::router(
            Arc::clone(&books),
            Arc::clone(&invoices),
        ))
        .merge(partner_invoices)
        .merge(handovers);
    let bound = emob_service::serve::Listeners::bind(http, ops).await?;

    let mut tasks = vec![calendar(
        Arc::clone(&books),
        estate.clone(),
        Arc::clone(&clock),
        shutdown.clone(),
    )];
    let every = std::time::Duration::from_secs(estate.services.retry_secs.max(1));
    tasks.extend(deliveries(
        dispatcher,
        subscribers,
        &books,
        &invoices,
        &shutdown,
        every,
    ));
    tasks
        .extend(account_system.map(|system| {
            handing_over(system, Arc::clone(&books), clock, shutdown.clone(), every)
        }));
    let server = Server::new(identity, readiness, shutdown.clone())
        .public(estate.billing.public_url.clone())
        .disclosing(estate.security.as_ref())
        .with(routes)
        .draining_for(std::time::Duration::from_secs(3));
    tasks.push(tokio::spawn(async move {
        if let Err(error) = server.serve_with_ops(bound.public, bound.ops).await {
            tracing::error!(%error, "billd stopped");
        }
    }));
    Ok(Running {
        http: bound.public_addr,
        ops: bound.ops_addr,
        books,
        invoices,
        estate,
        shutdown,
        tasks,
    })
}
