//! `cargo xtask check`: an estate refused before a daemon reads it.
//!
//! First the whole file against [`Estate`], which knows every section and refuses one no
//! daemon reads, reported with the place, the line and what would be valid. Then each
//! daemon's own checks, the functions it runs at start, on the same text. Secrets are
//! named, never printed: without `--secrets` every `*_env` reads as a placeholder so the
//! checks that need a value still run; with it, each variable must be set in this
//! environment.
//!
//! Exit status: `0` every daemon would start · `1` refused · `2` unreadable or usage.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use emob_service::estate::{self, Env, Estate, EstateError};

/// `cargo xtask check [--secrets] [--schema] <path>`.
pub fn main(args: &[String], out: &mut impl Write, err: &mut impl Write) -> u8 {
    let mut secrets = false;
    let mut path = None;
    for arg in args {
        match arg.as_str() {
            "--secrets" => secrets = true,
            "--schema" => {
                let _ = writeln!(
                    out,
                    "{}",
                    serde_json::to_string_pretty(&estate::json_schema()).unwrap_or_default()
                );
                return 0;
            }
            other if path.is_none() && !other.starts_with('-') => path = Some(other.to_owned()),
            _ => {
                let _ = writeln!(
                    err,
                    "usage: cargo xtask check [--secrets] [--schema] <estate.toml>"
                );
                return 2;
            }
        }
    }
    let Some(path) = path else {
        let _ = writeln!(
            err,
            "usage: cargo xtask check [--secrets] [--schema] <estate.toml>"
        );
        return 2;
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            let _ = writeln!(err, "error: {path} could not be read ({error})");
            return 2;
        }
    };
    let env: Env = if secrets {
        estate::process_env()
    } else {
        placeholders()
    };
    match check(&text, &path, &env) {
        Ok(whole) => {
            let subscriptions = estate::subscriptions(&whole.subscribers, &env).unwrap_or_default();
            for name in
                estate::plain_personal(&subscriptions, &whole.deployment, &empd::roles::every())
            {
                let _ = writeln!(
                    err,
                    "warning: subscriber `{name}` takes personal data over plain http\n  = help: the estate's origin is public; give it an https url"
                );
            }
            let _ = writeln!(
                out,
                "✓ {path}: {stations} {s_word}, {tariffs} {t_word}, {partners} {p_word}, {agents} {a_word} — every daemon would start{secrets}",
                stations = whole.stations.len(),
                s_word = plural(whole.stations.len(), "station", "stations"),
                tariffs = whole.tariffs.len(),
                t_word = plural(whole.tariffs.len(), "tariff", "tariffs"),
                partners = whole.partners.len(),
                p_word = plural(whole.partners.len(), "partner", "partners"),
                agents = whole.agents.len(),
                a_word = plural(whole.agents.len(), "agent", "agents"),
                secrets = if secrets {
                    ", and every secret is set"
                } else {
                    ""
                },
            );
            0
        }
        Err(error) => {
            let _ = write!(err, "{}", report(&error, &path));
            1
        }
    }
}

/// Distinct placeholders exercise credential separation and webhook formatting.
fn placeholders() -> Env {
    use base64::Engine as _;
    Arc::new(move |name: &str| {
        Some(format!(
            "whsec_{}",
            base64::engine::general_purpose::STANDARD.encode(name)
        ))
    })
}

const fn plural<'a>(n: usize, one: &'a str, many: &'a str) -> &'a str {
    if n == 1 { one } else { many }
}

/// The checks, in the order a refusal is most useful in.
///
/// # Errors
///
/// The first refusal.
pub fn check(text: &str, path: &str, env: &Env) -> Result<Estate, EstateError> {
    let whole: Estate = estate::from_str_at(text, path)?;

    estate::check_public_plans(&whole)?;
    estate::validate_retail_accounts(&whole.retail_accounts)?;
    estate::led_accounts(whole.account_system.as_ref(), &whole.retail_accounts)?;
    estate::consents_are_past(
        &whole.retail_accounts,
        time::OffsetDateTime::now_utc().date(),
    )?;
    if !whole.card_stock.is_empty() {
        let provider: empd::daemon::Estate = estate::from_str_at(text, path)?;
        empd::daemon::validate_enrolment(&provider).map_err(|error| EstateError::Invalid {
            key: "card_stock".into(),
            reason: error.to_string(),
        })?;
    }
    // csmsd: the fleet, the keys, the zone, the displays.
    if !whole.stations.is_empty() {
        let view: csmsd::estate::Estate = estate::from_str_at(text, path)?;
        csmsd::estate::fleet(&view)?;
        csmsd::estate::registry(&view.meter_keys)?;
        csmsd::estate::zone(&view)?;
        csmsd::display::check(&view.stations)?;
        csmsd::quota::Terms::of(&view)?;
        for (index, station) in view.stations.iter().enumerate() {
            if let Some(day) = &station.commissioned {
                time::Date::parse(day, &time::format_description::well_known::Iso8601::DATE)
                    .map_err(|_| EstateError::Invalid {
                        key: format!("stations[{index}].commissioned"),
                        reason: format!("{day} is not a date like 2024-05-02"),
                    })?;
            }
        }
        // roamd: every location a CDR will carry; poid: every site's zone.
        for (index, station) in view.stations.iter().enumerate() {
            roamd::daemon::location(index, station)?;
        }
        poid::http::sites(&estate::from_str_at(text, path)?)?;
    }
    // tariffd: every tariff builds and its history holds.
    if !whole.tariffs.is_empty() {
        tariffd::http::published(&estate::from_str_at(text, path)?)?;
    }
    for (contract, seed) in whole.contracts.iter().enumerate() {
        for (index, token) in seed.tokens.iter().enumerate() {
            if token
                .visual_number
                .as_deref()
                .is_some_and(|number| estate::printed_card_number(number).is_none())
            {
                return Err(EstateError::Invalid {
                    key: format!("contracts[{contract}].tokens[{index}].visual_number"),
                    reason: "expected 1 to 64 printable characters".to_owned(),
                });
            }
        }
    }
    // Everyone: the staff's provider is one, the subscribers are reachable and
    // subscribe to something that is emitted, the secrets are named.
    if let Some(staff) = &whole.staff {
        emob_service::Operators::of(Some(staff), emob_service::system_clock())?;
        staff.sign_in.client_secret("staff.sign_in", env)?;
        if let Some(portal) = &whole.portal {
            staff.apart_from(&portal.sign_in)?;
        }
    }
    let subscribers = estate::subscriptions(&whole.subscribers, env)?;
    estate::check_types(&subscribers, &empd::roles::every())?;
    empd::roles::senders(&whole.senders, &subscribers, env)?;
    let internal = whole
        .services
        .as_ref()
        .map(|services| estate::webhook_secret(services, env))
        .transpose()?;
    if let Some(key) = &internal {
        estate::separate_subscriber_keys(&subscribers, key)?;
    }
    if let Some(services) = &whole.services {
        estate::service_credential(services, env)?;
    }
    for (index, partner) in whole.partners.iter().enumerate() {
        partner
            .token_a_env
            .resolve_in(&format!("partners[{index}].token_a_env"), env)?;
    }
    if let Some(delivery) = whole.billing.as_ref().and_then(|b| b.delivery.as_ref()) {
        delivery.signing_key(env, &subscribers, internal.as_ref())?;
    }
    for account in whole
        .partners
        .iter()
        .filter_map(|p| p.account_system.as_ref())
    {
        account.validate()?;
    }
    // billd: the account system's secrets are named, set, and its own.
    if let Some(system) = &whole.account_system {
        system.credentials(env, &subscribers, internal.as_ref())?;
    }
    if let Some(portal) = &whole.portal {
        // portald and empd: the identity provider is named, its secret by variable.
        portal.sign_in.client_secret("portal.sign_in", env)?;
        let portal: portald::Estate = estate::from_str_at(text, path)?;
        portal.validate().map_err(|error| EstateError::Invalid {
            key: "portal".into(),
            reason: error.to_string(),
        })?;
    }
    // csmsd, sited and deskd: each site fits its stations, and its token is its own.
    let sites = estate::sites(&whole.sites, &whole.stations)?;
    if let Some(services) = &whole.services {
        csmsd::site::Sites::of(sites, services, env, emob_service::Shutdown::new())?;
    }
    // deskd: where the provider sends the staff back to.
    if let Some(public) = whole.desk.as_ref().and_then(|d| d.public_url.as_deref()) {
        deskd::public_origin(public)?;
    }
    // csmsd: each agent's client and manifest, by the loader csmsd starts with.
    let agents = csmsd::agent::configured(
        &whole.agents,
        Path::new(path).parent().unwrap_or_else(|| Path::new("")),
    )?;
    csmsd::agent::signed_in(&agents, whole.staff.as_ref(), emob_service::system_clock())?;
    // billd and agentd: the same manifests, by their own rules.
    for (index, agent) in agents.iter().enumerate() {
        let (credential, invalid) = (&agent.credential, |reason| EstateError::Invalid {
            key: format!("agents[{index}].manifest"),
            reason,
        });
        let path = credential.manifest.as_deref();
        billd::cancel::agent::manifest(&credential.name, path).map_err(invalid)?;
        if credential.client_secret_env.is_some() {
            agentd::manifest::load(&credential.name, path).map_err(invalid)?;
        }
    }
    Ok(whole)
}

/// A refusal as `rustc` would print it. A parse error already is one; a value
/// refused by a daemon's check names its key.
fn report(error: &EstateError, path: &str) -> String {
    match error {
        EstateError::Malformed { detail, .. } => detail.clone(),
        EstateError::Invalid { key, reason } => {
            format!("error: {reason}\n --> {path}: {key}\n")
        }
        EstateError::Unset { variable, key } => format!(
            "error: {variable} is not set\n --> {path}: {key}\n  = help: a secret is never written into the estate; export it, or `just dev-keys > .env` for this machine\n"
        ),
        other => format!("error: {other}\n"),
    }
}

/// Check the estate at `path`, for the demo's own.
///
/// # Errors
///
/// What a person would be told.
pub fn passes(path: &Path) -> Result<(), String> {
    let shown = path.display().to_string();
    let text = std::fs::read_to_string(path).map_err(|error| format!("{shown}: {error}"))?;
    check(&text, &shown, &placeholders())
        .map(drop)
        .map_err(|error| report(&error, &shown))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> String {
        std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../deploy/estate.example.toml"
        ))
        .unwrap()
    }

    fn run(text: &str, secrets: bool) -> (u8, String, String) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("emob-check-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("estate.toml");
        std::fs::write(&path, text).unwrap();
        let mut args = vec![path.display().to_string()];
        if secrets {
            args.insert(0, "--secrets".to_owned());
        }
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = main(&args, &mut out, &mut err);
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    #[test]
    fn an_invalid_printed_card_number_is_refused_without_showing_the_card() {
        let number = "Private".repeat(10);
        let (status, _, error) = run(&example().replace("MOB-1001", &number), false);
        assert_eq!(status, 1);
        assert!(error.contains("contracts[0].tokens[0].visual_number"));
        assert!(!error.contains(&number));
        assert!(!error.contains("04A1B2C3D4E5F6"));
    }

    #[test]
    fn a_site_that_does_not_fit_is_refused_by_name() {
        let text = example().replace(r#"{ identity = "DEPOT-1" }"#, r#"{ identity = "DEPOT-9" }"#);
        let (status, _, error) = run(&text, false);
        assert_eq!(status, 1);
        assert!(
            error.contains("DEPOT-9") && error.contains("sites[0]"),
            "{error}"
        );
    }

    #[test]
    fn the_example_estate_passes() {
        let (code, out, err) = run(&example(), false);
        assert_eq!(code, 0, "{err}");
        assert!(out.contains("every daemon would start"), "{out}");

        let text = example();
        // A customer's token would open the desk.
        let customers = text.replace(
            "https://emob.example/staff",
            "https://emob.example/customer",
        );
        assert_ne!(customers, text);
        let shared = customers.replace("realms/betreiber", "realms/kunden");
        let (status, _, diagnostic) = run(&shared, false);
        assert_eq!(status, 1);
        assert!(diagnostic.contains("staff.sign_in"), "{diagnostic}");
    }

    #[test]
    fn the_account_system_is_checked_with_the_accounts_it_bills() {
        let text = example();
        let (before, rest) = text.split_once("[account_system]").unwrap();
        let (_, after) = rest.split_once("[[retail_accounts]]").unwrap();
        let (status, _, error) = run(&format!("{before}[[retail_accounts]]{after}"), false);
        assert_eq!(status, 1);
        assert!(error.contains("account_system"), "{error}");

        let shared = text.replace("EMOB_KONTO_SIGNING_SECRET", "EMOB_WEBHOOK_SECRET");
        let (status, _, error) = run(&shared, false);
        assert_eq!(status, 1);
        assert!(
            error.contains("account_system.signing_secret_env"),
            "{error}"
        );

        let plain = text.replace("http://127.0.0.1:9591/v1", "http://konto.example/v1");
        let (status, _, error) = run(&plain, false);
        assert_eq!(status, 1);
        assert!(error.contains("account_system.url"), "{error}");

        let future = text.replacen(
            "country = \"DE\"\n",
            "country = \"DE\"\ndelivery = \"portal\"\nconsented_on = 9999-01-01\n",
            1,
        );
        let (status, _, error) = run(&future, false);
        assert_eq!(status, 1);
        assert!(error.contains("consented_on"), "{error}");
    }

    // 070-invoice-cancel-and-zone/SR-484, SR-491
    #[test]
    fn sr_484_an_unknown_billing_zone_and_a_partners_foreign_contract_are_refused() {
        for (was, now, named) in [
            (
                "time_zone = \"Europe/Berlin\"   # of months",
                "time_zone = \"Mars/Base\"   # of months",
                "Mars/Base",
            ),
            (
                "\"emob:partner/DE-MSP\"",
                "\"mako:partner/DE-MSP\"",
                "contract",
            ),
        ] {
            assert!(example().contains(was), "{was}");
            let (status, _, error) = run(&example().replacen(was, now, 1), false);
            assert_eq!(status, 1, "{was}");
            assert!(error.contains(named), "{error}");
        }
    }

    /// The example estate with the agent `support` and its `manifest`
    /// beside it; the check's exit code and what it printed.
    fn with_an_agent(manifest: &str) -> (u8, String) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("emob-check-agent-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("support.yaml"), manifest).unwrap();
        let text = example()
            + "\n[[agents]]\nname = \"support\"\nparty = \"DE*ABC\"\nclient_id = \"support\"\nmanifest = \"support.yaml\"\npublic_key = \"11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo=\"\n";
        let path = dir.join("estate.toml");
        std::fs::write(&path, text).unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = main(&[path.display().to_string()], &mut out, &mut err);
        (code, String::from_utf8(err).unwrap())
    }

    // 064-the-estate-among-others/SR-462
    #[test]
    fn sr_462_a_manifest_that_grants_a_remote_start_is_refused_naming_the_tool() {
        let manifest = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../deploy/agents/support.yaml"
        ))
        .unwrap();
        let (code, err) = with_an_agent(&manifest);
        assert_eq!(code, 0, "{err}");

        let granting = manifest.replace("tool://csmsd/reset", "tool://csmsd/remote_start");
        let (code, err) = with_an_agent(&granting);
        assert_eq!(code, 1);
        assert!(err.contains("tool://csmsd/remote_start"), "{err}");
        assert!(err.contains("agents"), "{err}");
    }

    #[test]
    fn a_misspelt_key_is_shown_on_its_line_with_the_key_it_meant() {
        let (code, _, err) = run(&example().replacen("evse = ", "evse_id = ", 1), false);
        assert_eq!(code, 1);
        assert!(err.starts_with("error: unknown field `evse_id`"), "{err}");
        assert!(err.contains("= help: did you mean `evse`?"), "{err}");
        assert!(err.contains("^^^^^^^"), "{err}");
    }

    /// A sender of `erasure@1` needs a subscriber of its own name for
    /// its answers, and its own key.
    #[test]
    fn a_sender_without_its_own_subscription_is_refused_by_name() {
        let sender = "\n[[senders]]\nname = \"konto\"\nsecret_env = \"KONTO_SEND\"\ndataschemas = [\"urn:open-utility-stack:erasure:1\"]\n";
        let (code, _, err) = run(&format!("{}{sender}", example()), false);
        assert_eq!(code, 1, "{err}");
        assert!(err.contains("senders[0].name"), "{err}");
        assert!(err.contains("de.emob.erasure.answered"), "{err}");
        let subscriber = "\n[[subscribers]]\nname = \"konto\"\nurl = \"https://konto.example/events\"\nsecret_env = \"KONTO_SUB\"\ntypes = [\"de.emob.erasure.answered\"]\n";
        let (code, out, err) = run(&format!("{}{sender}{subscriber}", example()), false);
        assert_eq!(code, 0, "{err}");
        assert!(out.starts_with('✓'));
    }

    #[test]
    fn a_section_nobody_reads_is_refused() {
        let (code, _, err) = run(
            &format!("{}\n[[subscriber]]\nname = \"x\"\n", example()),
            false,
        );
        assert_eq!(code, 1);
        assert!(err.contains("subscriber"), "{err}");
    }

    #[test]
    fn sr_141_a_secret_is_named_and_never_printed() {
        // Only the service credential is set, to a value the output must not hold.
        let text = example();
        let dir = std::env::temp_dir().join(format!("emob-check-secret-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("estate.toml");
        std::fs::write(&path, &text).unwrap();
        let value = "a-very-secret-service-token-0123456789";
        let env: Env =
            Arc::new(move |name| (name == "EMOB_SERVICE_TOKEN").then(|| value.to_owned()));
        let error = check(&text, &path.display().to_string(), &env).unwrap_err();
        let printed = report(&error, "estate.toml");
        assert!(!printed.contains(value), "{printed}");
        assert!(printed.contains("is not set"), "{printed}");
    }
}
