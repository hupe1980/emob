//! Seed a customer's own charging history through the provider and billing APIs.
use anyhow::{Context as _, Result, ensure};
use reqwest::Client;
use serde_json::{Value, json};

use super::estate::Ports;

/// The second successful charge on CP-1 in the demo morning.
pub(super) const PRIVATE_SESSION: usize = 4;
pub(super) const PRIVATE_CARD: &str = "04AB0000000006";
pub(super) const FLEET_CARDS: [&str; 2] = ["04AB0000000007", "04AB0000000008"];

/// Keep both fleet sessions on one calendar invoice even with a custom start at month end.
pub(super) fn fleet_sessions(sessions: &[super::story::Session]) -> [usize; 2] {
    let month = |index: usize| {
        sessions[index]
            .charged
            .ended_at
            .to_offset(time::UtcOffset::UTC)
            .month()
    };
    if month(5) == month(8) {
        [5, 8]
    } else if month(5) == month(7) {
        [5, 7]
    } else {
        [7, 8]
    }
}

async fn post(client: &Client, url: &str, operator: &str, body: &Value) -> Result<Value> {
    Ok(client
        .post(url)
        .bearer_auth(operator)
        .json(body)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

pub(super) async fn enrol(
    ports: &Ports,
    writer: &str,
    stock: &str,
    point: &str,
    account: &str,
) -> Result<String> {
    let client = Client::builder().no_proxy().build()?;
    let base = format!("http://{}/v1/empd", ports.empd);
    let body = json!({"stock":stock,"point":point,"plan":"standard","account":account});
    let review = post(&client, &format!("{base}/contracts/preview"), writer, &body).await?;
    let issued = post(
        &client,
        &format!("{base}/contracts/confirm"),
        writer,
        &json!({"operation":review["operation"]}),
    )
    .await?;
    issued["agreement"]
        .as_str()
        .map(str::to_owned)
        .context("demo agreement")
}

/// The desk invites, the customer redeems: the demo's person gets the
/// agreement and the private account, as `token` names them.
pub(super) async fn grant_private(
    ports: &Ports,
    writer: &str,
    agreement: &str,
    token: &str,
) -> Result<()> {
    let client = Client::builder().no_proxy().build()?;
    let base = format!("http://{}/v1/empd/customer/invitations", ports.empd);
    for (kind, reference) in [("agreement", agreement), ("account", "PAYER-PRIVATE")] {
        let invited = post(
            &client,
            &base,
            writer,
            &json!({"kind":kind,"reference":reference}),
        )
        .await?;
        client
            .post(format!("{base}/redeem"))
            .bearer_auth(token)
            .json(&json!({"code":invited["code"]}))
            .send()
            .await?
            .error_for_status()
            .context("the demo's customer redeems an invitation")?;
    }
    Ok(())
}

/// A customer's way in, as a browser walks it: the portal sends to the
/// provider, the provider back, and the overview then shows `agreement`.
pub(super) async fn signs_in(portald: std::net::SocketAddr, agreement: &str) -> Result<()> {
    use reqwest::header::{COOKIE, LOCATION, SET_COOKIE};
    let client = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let header = |answer: &reqwest::Response, name| -> Result<String> {
        let value = answer.headers().get(&name).with_context(|| {
            format!(
                "{} answered {} without {name}",
                answer.url().path(),
                answer.status()
            )
        })?;
        Ok(value.to_str()?.to_owned())
    };
    // The cookie as the browser sends it back: its name and value.
    let cookie = |answer: &reqwest::Response| -> Result<String> {
        let set = header(answer, SET_COOKIE)?;
        Ok(set.split(';').next().unwrap_or_default().to_owned())
    };
    let base = format!("http://{portald}/customer");
    let begun = client.get(format!("{base}/signin")).send().await?;
    let binding = cookie(&begun)?;
    let authorize = reqwest::Url::parse(&header(&begun, LOCATION)?)?;
    let mut form: Vec<(String, String)> = authorize.query_pairs().into_owned().collect();
    form.push(("sub".into(), super::idp::PERSON.into()));
    let mut page = authorize.clone();
    page.set_query(None);
    let approved = client.post(page).form(&form).send().await?;
    let finished = client
        .get(header(&approved, LOCATION)?)
        .header(COOKIE, binding)
        .send()
        .await?;
    let session = cookie(&finished)?;
    let overview = client
        .get(format!("{base}/"))
        .header(COOKIE, session)
        .send()
        .await?
        .text()
        .await?;
    ensure!(
        overview.contains(agreement),
        "the overview after sign-in lacks the customer's agreement"
    );
    Ok(())
}

/// Close one account's month; the account and its period.
pub(super) async fn close(
    ports: &Ports,
    writer: &str,
    account: &str,
    agreements: &[&str],
    ended: time::OffsetDateTime,
) -> Result<(String, String)> {
    let client = Client::builder().no_proxy().build()?;
    let base = format!("http://{}/v1/billd/retail", ports.billd);
    let ended = ended.to_offset(time::UtcOffset::UTC);
    let period = format!("{:04}-{:02}", ended.year(), u8::from(ended.month()));
    let mut query = json!({"account":account,"period":period});
    let review = post(&client, &format!("{base}/review"), writer, &query).await?;
    ensure!(
        review["state"] == "ready",
        "the demo's month of {account} was held"
    );
    let lines = review["lines"]
        .as_array()
        .context("the demo's month has no lines")?;
    ensure!(
        agreements
            .iter()
            .all(|id| lines.iter().any(|l| l["agreement"].as_str() == Some(id))),
        "the demo's {account} month {period} lacks an enrolled driver's charge"
    );
    query["review"] = review["review"].clone();
    let closed = post(&client, &format!("{base}/close"), writer, &query).await?;
    ensure!(
        closed["state"] == "closed",
        "the demo's month of {account} did not close"
    );
    Ok((account.to_owned(), period))
}

/// How many of `months` reached the account system with a charge, within ten seconds.
pub(super) async fn handed_over(
    receiver: &super::account_system::Receiver,
    months: &[&(String, String)],
) -> usize {
    let arrived = || {
        let taken = receiver.taken();
        months
            .iter()
            .filter(|(account, _)| {
                taken
                    .iter()
                    .any(|entry| entry.kind == "charge" && entry.account == *account)
            })
            .count()
    };
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
    while arrived() < months.len() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    arrived()
}
