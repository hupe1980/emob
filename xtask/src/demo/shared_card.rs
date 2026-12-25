//! The card uid two partners hold (spec 064): `DE*MSP` and `NL*FLX` both
//! pushed it, the first has blocked its card since. A tap asks both, and it
//! is the card of the one that allowed it.

use std::net::{IpAddr, SocketAddr};

use anyhow::{Context as _, Result};
use ocpi_kit::client::{ClientConfig, OcpiClient, Peer};
use serde_json::{Value, json};

use super::inbox::{self, Partner, Who};

/// The uid both hold.
pub(super) const UID: &str = "04C0FFEE00AB12";
/// The second holder.
pub(super) const SECOND: Who = Who {
    country: "NL",
    id: "FLX",
    name: "Flex Laden B.V.",
    version: "2.1.1",
};
/// The variable the second holder's Token A is named by.
pub(super) const TOKEN_A_ENV: &str = "EMOB_PARTNER_NL_FLX_TOKEN_A";

/// Start the second holder's platform beside the first and register it.
pub(super) async fn start(
    listen: IpAddr,
    roamd: SocketAddr,
    token_a: &str,
    token_b: &str,
) -> Result<(Partner, Peer)> {
    let listener = tokio::net::TcpListener::bind((listen, 0))
        .await
        .context("the second partner's port")?;
    let partner = inbox::start(listener, SECOND, token_b)?;
    let peer = inbox::register(roamd, partner.addr, SECOND, token_a, token_b)
        .await
        .context("the second partner registering with roamd")?;
    Ok((partner, peer))
}

fn card(who: Who, valid: bool) -> Result<ocpi_kit::v2_3_0::tokens::Token> {
    let at = time::OffsetDateTime::now_utc()
        .replace_nanosecond(0)?
        .format(&time::format_description::well_known::Rfc3339)?;
    serde_json::from_value(json!({
        "country_code": who.country, "party_id": who.id, "uid": UID, "type": "RFID",
        "contract_id": format!("{}-{}-C0SHARED01-X", who.country, who.id),
        "issuer": who.name, "valid": valid, "whitelist": "ALLOWED", "last_updated": at,
    }))
    .context("the shared card as an OCPI token")
}

/// `who` pushes the uid to roamd as a valid card; on its own platform the
/// card is valid only when `live`: a block roamd has not been told of yet.
async fn push(partner: &Partner, roamd: &Peer, who: Who, live: bool) -> Result<()> {
    partner.peer.tokens.put(card(who, live)?);
    let client = OcpiClient::with_config(ClientConfig::for_testing())?;
    client
        .peer(roamd, who.party()?)
        .tokens_receiver()
        .put_token(&who.party()?, &card(who, true)?)
        .await
        .with_context(|| format!("{}*{} pushing the shared card", who.country, who.id))
}

/// Both hold the uid; only the second would let it charge.
pub(super) async fn hold(first: (&Partner, &Peer), second: (&Partner, &Peer)) -> Result<()> {
    push(first.0, first.1, inbox::MSP, false).await?;
    push(second.0, second.1, SECOND, true).await
}

/// What `roamd` shows of shared uids on its read model, and the collision
/// facts it journalled, oldest first.
pub(super) fn seen(roamd: &roamd::daemon::Running) -> (Value, Vec<String>) {
    use emob_service::journal::Journal as _;
    let node = roamd
        .node
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let today = roamd::receive::Today::of(&node, 0, &roamd::receive::Params::default())
        .ok()
        .and_then(|today| serde_json::to_value(today).ok())
        .map_or(Value::Null, |mut today| today["collisions"]["items"].take());
    let journalled = node.journal().records().map_or_else(
        |_| Vec::new(),
        |records| {
            records
                .into_iter()
                .filter(|record| record.kind.starts_with("collision_"))
                .map(|record| record.kind.clone())
                .collect()
        },
    );
    (today, journalled)
}

/// The tap as the demo prints it.
pub(super) fn told(station: &str, status: &str, collisions: &Value) -> String {
    let row = &collisions[0];
    let holders: Vec<&str> = row["holders"]
        .as_array()
        .map(|holders| holders.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let settled = match row["last"]["party"].as_str() {
        Some(party) => format!("every holder was asked, {party} allowed it"),
        None => "every holder was asked, nobody charges on a guess".to_owned(),
    };
    format!(
        "  🪪 card …{} held by {} · {station} answered {status} — {settled}",
        row["last4"].as_str().unwrap_or("?"),
        holders.join(" and "),
    )
}

/// What the station heard, what `roamd` shows and what it journalled, against
/// what the story should have produced; one sentence per difference.
pub(super) fn judge(status: &str, collisions: &Value, journalled: &[String]) -> Vec<String> {
    let mut failures = Vec::new();
    let second = format!("{}*{}", SECOND.country, SECOND.id);
    if status != "Accepted" {
        failures.push(format!(
            "spec 064: the shared card is accepted for the one partner that allowed it: {status}"
        ));
    }
    let row = &collisions[0];
    if collisions.as_array().map(Vec::len) != Some(1)
        || row["holders"] != json!(["DE*MSP", second])
        || row["last4"] != UID[UID.len() - 4..]
    {
        failures.push(format!(
            "spec 064: roamd shows one uid held by DE*MSP and {second}, by its last four \
             characters: {collisions}"
        ));
    }
    if row["last"]["outcome"] != "accepted" || row["last"]["party"] != second {
        failures.push(format!(
            "spec 064: the shared card settled for {second}, the partner that allowed it: {}",
            row["last"]
        ));
    }
    if journalled != ["collision_raised", "collision_tapped"] {
        failures.push(format!(
            "spec 064: roamd journalled the collision and its one tap: {journalled:?}"
        ));
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    fn as_told() -> (Value, Vec<String>) {
        (
            json!([{
                "card": "digest", "last4": "AB12", "holders": ["DE*MSP", "NL*FLX"],
                "since": "2026-12-04T10:00:00Z",
                "last": { "outcome": "accepted", "party": "NL*FLX", "at": "2026-12-04T10:00:01Z" },
            }]),
            ["collision_raised", "collision_tapped"]
                .map(ToOwned::to_owned)
                .to_vec(),
        )
    }

    #[test]
    fn a_card_settled_for_the_wrong_partner_or_on_a_guess_fails_by_name() {
        let (collisions, journalled) = as_told();
        assert!(judge("Accepted", &collisions, &journalled).is_empty());
        assert_eq!(
            told("CP-1", "Accepted", &collisions),
            "  🪪 card …AB12 held by DE*MSP and NL*FLX · CP-1 answered Accepted — every holder was asked, NL*FLX allowed it"
        );

        assert!(judge("Invalid", &collisions, &journalled)[0].contains("is accepted"));

        let mut wrong = collisions.clone();
        wrong[0]["last"]["party"] = "DE*MSP".into();
        assert!(judge("Accepted", &wrong, &journalled)[0].contains("settled for NL*FLX"));

        let mut alone = collisions.clone();
        alone[0]["holders"] = json!(["NL*FLX"]);
        assert!(judge("Accepted", &alone, &journalled)[0].contains("held by DE*MSP and NL*FLX"));

        // Nobody asked: no collision on the read model, no tap in the journal.
        let unasked = judge("Accepted", &json!([]), &journalled[..1]);
        assert_eq!(unasked.len(), 3, "{unasked:?}");
        assert!(unasked[2].contains("journalled"));
    }

    #[test]
    fn the_card_is_one_ocpi_takes_from_either_holder() {
        assert!(card(inbox::MSP, false).is_ok());
        assert_eq!(card(SECOND, true).unwrap().uid.as_str(), UID);
    }
}
