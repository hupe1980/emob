//! The pages a daemon serves: one look, one shell, one set of headers.
//!
//! Pages are server-rendered HTML with their assets compiled in — no npm, no
//! build step, no external URL. A page renders a document a daemon already
//! holds and computes nothing that decides: every figure on it comes from the
//! function that billed, published or refused. Script, where a page has any,
//! only enhances; every page works without it.
//!
//! What lives here and nowhere else:
//!
//! - [`STYLESHEET`], served at [`STYLESHEET_PATH`] by [`assets`]: the stack's
//!   `stack.css`, copied unchanged, then emob's own rules in its tokens —
//!   light, dark and more contrast, 320 px reflow;
//! - [`ICONS`], the stack's sprite at [`ICONS_PATH`], and [`Status`] with
//!   [`status`] and [`icon`]: status as the word, an icon and the tint;
//! - [`gallery`], every shared part in light and dark at [`GALLERY_PATH`];
//! - [`page`], the document shell (skip link, header, `lang`, viewport);
//! - [`hardened`], the headers every page carries (a `default-src 'self'`
//!   content security policy, no framing, no sniffing, no referrer);
//! - [`escape`], the only way text reaches markup;
//! - [`Lang`], German first with English typed against it, and the way a date
//!   and a decimal are written in each;
//! - [`operator_page`], the door an operator's browser comes through — HTTP
//!   Basic over the estate's operator tokens, so a page needs no login form,
//!   no session store and no script;
//! - [`script`], a page's own same-origin script, served with the same headers.

use axum::Router;
use axum::http::{HeaderValue, header};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;

/// The stack's design tokens and base layer, copied unchanged from the
/// umbrella's `design/stack.css`; its first line carries the stamp.
pub const STACK_CSS: &str = include_str!("stack.css");

/// emob's own rules, written in the stack's tokens.
pub const OWN_CSS: &str = include_str!("ui.css");

/// The shared stylesheet: [`STACK_CSS`], then [`OWN_CSS`].
pub const STYLESHEET: &str = concat!(include_str!("stack.css"), "\n", include_str!("ui.css"));

/// The stack's icons as one sprite, copied unchanged from the umbrella's
/// `design/icons.svg`.
pub const ICONS: &str = include_str!("icons.svg");

/// Where [`assets`] serves the sprite.
pub const ICONS_PATH: &str = "/ui/icons.svg";

/// Where [`gallery`] shows every shared part.
pub const GALLERY_PATH: &str = "/ui/gallery";

/// Where [`assets`] serves the stylesheet.
pub const STYLESHEET_PATH: &str = "/ui/emob.css";

/// The content security policy every page carries.
///
/// Nothing loads from another origin, nothing frames the page, nothing writes
/// HTML into the DOM except
/// through the `emob-heute` Trusted Types policy, and a page that needs
/// WebAssembly says so with [`CSP_WITH_WASM`]. Inside a daemon's server
/// [`hardened`] adds the answer's nonce and `'strict-dynamic'`, so only the
/// page's own script tags run; `'self'` stays for a browser without CSP 3.
pub const CSP: &str = "default-src 'self'; img-src 'self' data:; style-src 'self'; \
                       script-src 'self'; connect-src 'self'; object-src 'none'; \
                       frame-ancestors 'none'; base-uri 'none'; form-action 'self'; \
                       require-trusted-types-for 'script'; trusted-types emob-heute";

/// [`CSP`] plus the one permission WebAssembly compilation needs.
pub const CSP_WITH_WASM: &str = "default-src 'self'; img-src 'self' data:; style-src 'self'; \
                                 script-src 'self' 'wasm-unsafe-eval'; connect-src 'self'; \
                                 object-src 'none'; frame-ancestors 'none'; base-uri 'none'; \
                                 form-action 'self'; require-trusted-types-for 'script'; \
                                 trusted-types emob-heute";

tokio::task_local! {
    /// The answer's CSP nonce, set by the server for the request it serves.
    static NONCE: String;
}

/// A fresh nonce: 128 random bits, base64.
pub(crate) fn fresh_nonce() -> String {
    use base64::Engine as _;
    let mut bytes = [0u8; 16];
    aws_lc_rs::rand::fill(&mut bytes).expect("the system RNG");
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Run `future` with `nonce` as the answer's CSP nonce.
pub(crate) async fn with_nonce<F: std::future::Future>(nonce: String, future: F) -> F::Output {
    NONCE.scope(nonce, future).await
}

/// The nonce of the answer being rendered, inside a daemon's server.
#[must_use]
pub fn nonce() -> Option<String> {
    NONCE.try_with(Clone::clone).ok()
}

/// `policy` with the answer's nonce and `'strict-dynamic'` in its `script-src`,
/// when there is a nonce.
fn with_answer_nonce(policy: &str) -> String {
    nonce().map_or_else(
        || policy.to_owned(),
        |nonce| {
            policy.replacen(
                "script-src ",
                &format!("script-src 'nonce-{nonce}' 'strict-dynamic' "),
                1,
            )
        },
    )
}

/// The language a page is rendered in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Lang {
    /// German — the source language, because the rules are German.
    #[default]
    De,
    /// English.
    En,
}

impl Lang {
    /// `?lang=en|de` first, then the first supported language in
    /// `Accept-Language`, then German.
    #[must_use]
    pub fn negotiate(query_lang: Option<&str>, accept_language: Option<&str>) -> Self {
        if let Some(lang) = query_lang.and_then(Self::parse) {
            return lang;
        }
        accept_language
            .into_iter()
            .flat_map(|value| value.split(','))
            .filter_map(|part| part.split(';').next())
            .find_map(|tag| Self::parse(tag.trim()))
            .unwrap_or_default()
    }

    fn parse(tag: &str) -> Option<Self> {
        let primary = tag.split('-').next()?.to_ascii_lowercase();
        match primary.as_str() {
            "de" => Some(Self::De),
            "en" => Some(Self::En),
            _ => None,
        }
    }

    /// The BCP 47 tag for the `lang` attribute.
    #[must_use]
    pub const fn tag(self) -> &'static str {
        match self {
            Self::De => "de",
            Self::En => "en",
        }
    }

    /// Pick the text for this language.
    #[must_use]
    pub const fn pick(self, de: &'static str, en: &'static str) -> &'static str {
        match self {
            Self::De => de,
            Self::En => en,
        }
    }

    /// A calendar date as a reader of this language writes it: `01.01.2027`,
    /// `1 Jan 2027`.
    #[must_use]
    pub fn date(self, date: time::Date) -> String {
        match self {
            Self::De => format!(
                "{:02}.{:02}.{}",
                date.day(),
                u8::from(date.month()),
                date.year()
            ),
            Self::En => {
                const MONTHS: [&str; 12] = [
                    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
                    "Dec",
                ];
                let month = MONTHS[usize::from(u8::from(date.month())) - 1];
                format!("{} {month} {}", date.day(), date.year())
            }
        }
    }

    /// A decimal as a reader of this language writes it — a comma in German.
    /// The digits are the decimal's own; nothing is rounded here.
    #[must_use]
    pub fn decimal(self, value: rust_decimal::Decimal) -> String {
        let text = value.to_string();
        match self {
            Self::De => text.replace('.', ","),
            Self::En => text,
        }
    }
}

/// Escape text for HTML element content and quoted attribute values.
#[must_use]
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The four states a page colours. Anything else stays grey text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Refused, failed, overdue.
    Critical,
    /// A deadline is near; nothing else.
    Soon,
    /// Accepted, delivered, settled.
    Done,
    /// In progress, waiting on someone.
    Info,
}

impl Status {
    /// Every status, in the order the stack lists them.
    pub const ALL: [Self; 4] = [Self::Critical, Self::Soon, Self::Done, Self::Info];

    /// The stack's token name, the value of `data-status`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Critical => "critical",
            Self::Soon => "soon",
            Self::Done => "done",
            Self::Info => "info",
        }
    }

    /// The stack's `STATUS_ICON`: the icon this status always shows.
    #[must_use]
    pub const fn icon(self) -> &'static str {
        match self {
            Self::Critical => "warn",
            Self::Soon => "clock",
            Self::Done => "check",
            Self::Info => "info",
        }
    }
}

/// A decorative icon from the stack's sprite, hidden from screen readers: the
/// word beside it says what it means. `name` is a symbol in [`ICONS`].
#[must_use]
pub fn icon(name: &'static str) -> String {
    format!(
        "<svg class=\"icon\" aria-hidden=\"true\" focusable=\"false\"><use href=\"{ICONS_PATH}#{name}\"/></svg>"
    )
}

/// Status as the word, its icon and the tint: `word` is text, escaped here.
#[must_use]
pub fn status(status: Status, word: &str) -> String {
    status_markup(status, &escape(word))
}

/// [`status`] around trusted markup the caller built with [`escape`].
#[must_use]
pub fn status_markup(status: Status, markup: &str) -> String {
    format!(
        "<span class=\"status\" data-status=\"{name}\">{icon}{markup}</span>",
        name = status.name(),
        icon = icon(status.icon()),
    )
}

/// What a page says about itself in its shell.
#[derive(Debug, Clone, Copy)]
pub struct Shell<'a> {
    /// The document title (escaped here).
    pub title: &'a str,
    /// Where in the estate this page is, shown beside the brand (escaped here).
    pub place: &'a str,
    /// The page's language.
    pub lang: Lang,
    /// A narrow reading column rather than the full width.
    pub reading: bool,
    /// A same-origin script to load, if the page has one.
    pub script: Option<&'a str>,
}

/// The document around a page's body. `body` is trusted markup the caller
/// built with [`escape`]; nothing else is interpolated unescaped.
#[must_use]
pub fn page(shell: &Shell<'_>, body: &str) -> String {
    page_with_navigation(shell, body, "")
}

/// Render trusted navigation markup in the header, outside the skip-to-content target.
#[must_use]
pub fn page_with_navigation(shell: &Shell<'_>, body: &str, navigation: &str) -> String {
    page_with(shell, body, navigation, "")
}

/// [`page_with_navigation`] with trusted footer markup after `main`: a
/// consumer page's imprint, privacy and accessibility links.
#[must_use]
pub fn page_with(shell: &Shell<'_>, body: &str, navigation: &str, footer: &str) -> String {
    let script = shell.script.map_or_else(String::new, |src| {
        let nonce = nonce().map_or_else(String::new, |nonce| format!(" nonce=\"{nonce}\""));
        format!(
            "<script type=\"module\"{nonce} src=\"{}\"></script>",
            escape(src)
        )
    });
    format!(
        "<!doctype html><html lang=\"{lang}\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         <meta name=\"color-scheme\" content=\"light dark\">\
         <meta name=\"robots\" content=\"noindex\">\
         <title>{title} · emob</title><link rel=\"stylesheet\" href=\"{css}\">{script}</head>\
         <body><a class=\"skip\" href=\"#main\">{skip}</a>\
         <header class=\"bar\"><span class=\"brand\">emob</span><span class=\"where\">{place}</span>{navigation}</header>\
         <main id=\"main\"{class}>{body}</main>{footer}</body></html>",
        lang = shell.lang.tag(),
        title = escape(shell.title),
        css = STYLESHEET_PATH,
        skip = shell.lang.pick("Zum Inhalt", "Skip to content"),
        place = escape(shell.place),
        class = if shell.reading {
            " class=\"reading\""
        } else {
            ""
        },
    )
}

/// A rendered page with the hardening headers applied.
#[must_use]
pub fn html(markup: String) -> Response {
    hardened(Html(markup).into_response(), CSP)
}

/// Apply the headers every page carries, with the given policy.
#[must_use]
pub fn hardened(mut response: Response, csp: &'static str) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&with_answer_nonce(csp))
            .unwrap_or_else(|_| HeaderValue::from_static(csp)),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("strict-origin-when-cross-origin"),
    );
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// A page's own script at `path`, with the headers every page carries.
///
/// Same origin by construction — the source is compiled in — so the policy's
/// `script-src 'self'` admits it and nothing else.
pub fn script(path: &'static str, source: &'static str) -> Router {
    Router::new().route(
        path,
        get(move || async move {
            let mut response = hardened(source.into_response(), CSP);
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/javascript; charset=utf-8"),
            );
            response.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=3600"),
            );
            response
        }),
    )
}

/// Put pages behind the estate's operator tokens, for a browser.
///
/// A browser does not send `Authorization: Bearer`; it sends HTTP Basic, and it
/// asks for it natively when answered `401` with a challenge — so the page
/// needs no login form, no cookie and no script. The **password** is checked
/// as an operator token by [`crate::authority::Operators`] (constant time; an
/// empty set admits nobody); the user name is ignored. The `401` carries the
/// page headers too, so even the refusal cannot be framed or cached.
///
/// Basic sends the token on every request, which is why a page daemon binds
/// loopback unless it is told otherwise and belongs behind TLS when it is.
pub fn operator_page(routes: Router, operators: crate::authority::Operators) -> Router {
    routes.layer(axum::middleware::from_fn(
        move |request: axum::extract::Request, next: axum::middleware::Next| {
            let operators = operators.clone();
            async move {
                let password = request
                    .headers()
                    .get(header::AUTHORIZATION)
                    .and_then(|value| value.to_str().ok())
                    .and_then(basic_password);
                let admitted = password
                    .as_deref()
                    .and_then(|password| operators.identify(password));
                if let Some((actor, access)) = admitted {
                    let mut request = request;
                    crate::serve::acting(&mut request, actor.clone());
                    request.extensions_mut().insert(access);
                    next.run(request).await
                } else {
                    let mut refused =
                        hardened(axum::http::StatusCode::UNAUTHORIZED.into_response(), CSP);
                    refused.headers_mut().insert(
                        header::WWW_AUTHENTICATE,
                        HeaderValue::from_static("Basic realm=\"emob\", charset=\"UTF-8\""),
                    );
                    refused
                }
            }
        },
    ))
}

/// The password of an `Authorization: Basic` value.
fn basic_password(value: &str) -> Option<String> {
    use base64::Engine as _;
    let encoded = value.strip_prefix("Basic ")?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded.trim())
        .ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (_, password) = text.split_once(':')?;
    Some(password.to_owned())
}

/// A compiled-in asset with the page headers, cacheable for an hour.
fn asset(body: &'static str, content_type: &'static str) -> Response {
    let mut response = hardened(body.into_response(), CSP);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=3600"),
    );
    response
}

/// The shared assets: the stylesheet at [`STYLESHEET_PATH`] and the icon
/// sprite at [`ICONS_PATH`].
pub fn assets() -> Router {
    Router::new()
        .route(
            STYLESHEET_PATH,
            get(|| async { asset(STYLESHEET, "text/css; charset=utf-8") }),
        )
        .route(
            ICONS_PATH,
            get(|| async { asset(ICONS, "image/svg+xml; charset=utf-8") }),
        )
}

#[derive(serde::Deserialize)]
struct GalleryQuery {
    lang: Option<String>,
}

/// Every shared part of a page, light and dark side by side, at [`GALLERY_PATH`].
///
/// It shows invented text and no data, so a daemon may serve it publicly; one
/// whose pages are an operator's mounts it behind [`operator_page`]. Under the
/// system's "more contrast" both sides show the stack's more-contrast values.
pub fn gallery() -> Router {
    Router::new().route(
        GALLERY_PATH,
        get(
            |query: axum::extract::Query<GalleryQuery>, headers: axum::http::HeaderMap| async move {
                let lang = Lang::negotiate(
                    query.lang.as_deref(),
                    headers
                        .get(header::ACCEPT_LANGUAGE)
                        .and_then(|value| value.to_str().ok()),
                );
                html(gallery_page(lang))
            },
        ),
    )
}

/// The gallery's markup: one pane per scheme, each with every part.
#[must_use]
pub fn gallery_page(lang: Lang) -> String {
    let parts = gallery_parts(lang);
    let pane = |scheme: &str, title: &str| {
        format!(
            "<section data-theme=\"{scheme}\" aria-labelledby=\"g-{scheme}\"><h2 id=\"g-{scheme}\">{title}</h2>{}</section>",
            parts
                .replace(" id=\"", &format!(" id=\"{scheme}-"))
                .replace(" for=\"", &format!(" for=\"{scheme}-"))
                .replace(
                    "aria-labelledby=\"",
                    &format!("aria-labelledby=\"{scheme}-")
                )
                .replace(
                    "aria-describedby=\"",
                    &format!("aria-describedby=\"{scheme}-")
                ),
        )
    };
    let body = format!(
        "<h1>{title}</h1><p class=\"muted\">{lead}</p><div class=\"gallery\">{light}{dark}</div>",
        title = lang.pick("Galerie", "Gallery"),
        lead = lang.pick(
            "Jeder gemeinsame Teil einer Seite, hell und dunkel nebeneinander. Mit „mehr Kontrast“ im System zeigen beide Seiten die Werte dafür.",
            "Every shared part of a page, light and dark side by side. With “more contrast” set in the system, both sides show its values.",
        ),
        light = pane("light", lang.pick("Hell", "Light")),
        dark = pane("dark", lang.pick("Dunkel", "Dark")),
    );
    page(
        &Shell {
            title: lang.pick("Galerie", "Gallery"),
            place: lang.pick("Galerie", "Gallery"),
            lang,
            reading: false,
            script: None,
        },
        &body,
    )
}

/// Each of the four states as a status, a verdict and a row of a queue.
fn gallery_states(lang: Lang) -> [String; 3] {
    use core::fmt::Write as _;
    let words = [
        (Status::Critical, lang.pick("Abgelehnt", "Refused")),
        (Status::Soon, lang.pick("Fällig in 2 Std.", "Due in 2 h")),
        (Status::Done, lang.pick("Abgerechnet", "Billed")),
        (
            Status::Info,
            lang.pick("Wartet auf Partner", "Waiting on the partner"),
        ),
    ];
    let [mut statuses, mut verdicts, mut rows] = [String::new(), String::new(), String::new()];
    for (state, word) in words {
        let _ = write!(statuses, "<li>{}</li>", status(state, word));
        let _ = write!(
            verdicts,
            "<div class=\"verdict\" data-status=\"{name}\">{icon}<div><h4>{word}</h4><p>{says}</p></div></div>",
            name = state.name(),
            icon = icon(state.icon()),
            says = lang.pick(
                "Was geschah, warum, und der nächste Schritt.",
                "What happened, why, and the next step."
            ),
        );
        let _ = write!(
            rows,
            "<li data-status=\"{name}\"><div><p class=\"what\">{badge} <strong>CP-3</strong> · DE*MUS*E00003</p>\
             <p class=\"why\">{why}</p></div><a class=\"act\" href=\"#\">{open}</a></li>",
            name = state.name(),
            badge = status(state, word),
            why = lang.pick(
                "Ein Satz, der den Grund nennt.",
                "One sentence naming the reason."
            ),
            open = lang.pick("Öffnen", "Open"),
        );
    }
    [statuses, verdicts, rows]
}

/// Every shared part, once, for one pane of the gallery.
fn gallery_parts(lang: Lang) -> String {
    let [statuses, verdicts, rows] = gallery_states(lang);
    format!(
        "<h3>{status_h}</h3><ul class=\"chips\">{statuses}</ul>\
         <h3>{verdict_h}</h3>{verdicts}\
         <h3>{stats_h}</h3><div class=\"card\"><div class=\"stats\">\
         <div class=\"stat\"><span class=\"muted\">{energy}</span><span class=\"value\">26,984 kWh</span></div>\
         <div class=\"stat\"><span class=\"muted\">{amount}</span><span class=\"value\">13,22 €</span></div></div></div>\
         <h3>{card_h}</h3><section class=\"card\" aria-labelledby=\"card-h\"><h4 id=\"card-h\">{card_title}</h4>\
         <dl class=\"kv\"><dt>EVSE</dt><dd>DE*MUS*E00003</dd><dt>{power}</dt><dd>150 kW</dd></dl>\
         <p><span class=\"cite\">[MessEG §33]</span></p></section>\
         <h3>{table_h}</h3><div class=\"scroll\"><table><thead><tr><th>{station}</th><th class=\"num\">{energy}</th><th>{state}</th></tr></thead>\
         <tbody><tr><td><a href=\"#\">CP-1</a></td><td class=\"num\">12,5 kWh</td><td>{done}</td></tr>\
         <tr><td><a href=\"#\">CP-2</a></td><td class=\"num\">0 kWh</td><td>{critical}</td></tr></tbody></table></div>\
         <h3>{rows_h}</h3><ol class=\"rows\">{rows}</ol>\
         <h3>{form_h}</h3><form class=\"card\" action=\"#\" method=\"get\"><p><label for=\"reason\">{reason}</label><br>\
         <input id=\"reason\" name=\"reason\" type=\"text\" aria-describedby=\"reason-hint\"></p>\
         <p class=\"muted\" id=\"reason-hint\">{hint}</p><p><label for=\"bad\">{amount}</label><br>\
         <input id=\"bad\" name=\"amount\" type=\"text\" value=\"1,2,3\" aria-invalid=\"true\" aria-describedby=\"bad-err\"></p>\
         <p class=\"status\" data-status=\"critical\" id=\"bad-err\" role=\"alert\">{bad_icon}{bad_says}</p>\
         <p class=\"card-controls\"><button class=\"btn\" type=\"button\">{primary}</button>\
         <button class=\"btn ghost\" type=\"button\">{secondary}</button>\
         <button class=\"btn danger\" type=\"button\">{danger}</button></p></form>\
         <h3>{map_h}</h3><figure class=\"map\"><svg viewBox=\"0 0 120 60\" role=\"img\" aria-label=\"{map_label}\">\
         <rect class=\"land\" x=\"4\" y=\"4\" width=\"112\" height=\"52\" rx=\"6\"/>\
         <circle class=\"dot\" data-status=\"done\" cx=\"30\" cy=\"30\" r=\"6\"/>\
         <circle class=\"dot\" data-status=\"critical\" cx=\"60\" cy=\"24\" r=\"6\"/>\
         <circle class=\"dot\" cx=\"90\" cy=\"36\" r=\"6\"/></svg>\
         <figcaption>{online} {offline} <span>{never}</span></figcaption></figure>\
         <h3>{callout_h}</h3><p class=\"callout\" data-status=\"soon\">{soon_icon}{callout}</p>\
         <ol class=\"notes\"><li><span class=\"muted\">ops · 08:15</span><p class=\"text\">{note}</p></li></ol>\
         <h3>{states_h}</h3><p class=\"empty\">{empty}</p>\
         <div class=\"verdict\" data-status=\"critical\" role=\"alert\">{bad_icon}<div><p>{error}</p></div></div>\
         <p class=\"callout\" data-status=\"info\">{info_icon}{partial}</p>",
        status_h = lang.pick("Status", "Status"),
        verdict_h = lang.pick("Ergebnis", "Verdict"),
        stats_h = lang.pick("Kennzahlen", "Figures"),
        energy = lang.pick("Energie", "Energy"),
        amount = lang.pick("Betrag", "Amount"),
        card_h = lang.pick("Karte", "Card"),
        card_title = lang.pick("Ladepunkt", "Charging point"),
        power = lang.pick("Leistung", "Power"),
        table_h = lang.pick("Tabelle", "Table"),
        station = lang.pick("Station", "Station"),
        state = lang.pick("Zustand", "State"),
        done = status(Status::Done, lang.pick("abgerechnet", "billed")),
        critical = status(Status::Critical, lang.pick("abgelehnt", "refused")),
        rows_h = lang.pick("Warteschlange", "Queue"),
        form_h = lang.pick("Formular", "Form"),
        reason = lang.pick("Grund", "Reason"),
        hint = lang.pick("Mindestens zehn Zeichen.", "At least ten characters."),
        bad_icon = icon(Status::Critical.icon()),
        bad_says = lang.pick(
            "Kein Betrag: ein Komma zu viel. Einen Betrag wie 1,20 eingeben.",
            "Not an amount: one comma too many. Enter an amount like 1.20."
        ),
        primary = lang.pick("Gutschrift prüfen", "Review the credit"),
        secondary = lang.pick("Zurück zur Liste", "Back to the list"),
        danger = lang.pick("Außer Betrieb nehmen", "Retire"),
        map_h = lang.pick("Karte mit Legende", "Map with legend"),
        map_label = lang.pick(
            "Drei Stationen: eine online, eine still, eine nie gehört",
            "Three stations: one online, one silent, one never heard"
        ),
        online = status(Status::Done, lang.pick("online", "online")),
        offline = status(Status::Critical, lang.pick("still", "silent")),
        never = lang.pick("nie gehört", "never heard"),
        callout_h = lang.pick("Hinweis und Notiz", "Callout and note"),
        soon_icon = icon(Status::Soon.icon()),
        callout = lang.pick(
            "Die Eichfrist endet in 14 Tagen.",
            "The calibration period ends in 14 days."
        ),
        note = lang.pick("Zugang über Tor 3.", "Access through gate 3."),
        states_h = lang.pick("Leer, Fehler, unvollständig", "Empty, error, partial"),
        empty = lang.pick(
            "Noch kein Ladevorgang. Sobald eine Station lädt, steht er hier.",
            "No session yet. Once a station charges, it appears here."
        ),
        error = lang.pick(
            "billd antwortet nicht, darum fehlen die Rechnungen. Der Rest der Seite ist aktuell.",
            "billd is not answering, so the invoices are missing. The rest of the page is current."
        ),
        info_icon = icon(Status::Info.icon()),
        partial = lang.pick(
            "20 von 143 gezeigt; die übrigen liegen auf der nächsten Seite.",
            "20 of 143 shown; the rest are on the next page."
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_cannot_become_markup() {
        assert_eq!(
            escape("<script>alert('x')</script> & \"q\""),
            "&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; &quot;q&quot;"
        );
    }

    #[test]
    fn the_shell_escapes_what_it_is_given_and_names_no_other_origin() {
        let markup = page(
            &Shell {
                title: "<x>",
                place: "Heute & morgen",
                lang: Lang::En,
                reading: true,
                script: None,
            },
            "<p>body</p>",
        );
        assert!(markup.contains("<title>&lt;x&gt; · emob</title>"));
        assert!(markup.contains("Heute &amp; morgen"));
        assert!(markup.contains("lang=\"en\""));
        assert!(!markup.contains("http://") && !markup.contains("https://"));
    }

    #[test]
    fn the_stylesheet_is_the_stack_s_then_emob_s_and_imports_nothing() {
        assert!(STYLESHEET.starts_with("/* stack.css "));
        assert!(STYLESHEET.ends_with(OWN_CSS));
        assert!(ICONS.starts_with("<!-- icons.svg "));
        // stack.css names Tailwind's import in a comment; no rule imports anything.
        let rules = strip_comments(STYLESHEET);
        assert!(!rules.contains("@import") && !rules.contains("url("));
        assert!(!OWN_CSS.contains("http://") && !OWN_CSS.contains("https://"));
        for state in Status::ALL {
            assert!(ICONS.contains(&format!("<symbol id=\"{}\"", state.icon())));
        }
    }

    fn strip_comments(css: &str) -> String {
        let mut out = String::new();
        let mut rest = css;
        while let Some(start) = rest.find("/*") {
            out.push_str(&rest[..start]);
            rest = rest[start..]
                .find("*/")
                .map_or("", |end| &rest[start + end + 2..]);
        }
        out.push_str(rest);
        out
    }

    #[test]
    fn status_is_the_word_its_icon_and_the_tint() {
        assert_eq!(
            status(Status::Done, "<billed>"),
            "<span class=\"status\" data-status=\"done\"><svg class=\"icon\" aria-hidden=\"true\" \
             focusable=\"false\"><use href=\"/ui/icons.svg#check\"/></svg>&lt;billed&gt;</span>"
        );
        let gallery = gallery_page(Lang::En);
        for state in Status::ALL {
            assert!(gallery.contains(&format!("data-status=\"{}\"", state.name())));
        }
        assert!(
            gallery.contains("data-theme=\"light\"") && gallery.contains("data-theme=\"dark\"")
        );
        assert!(
            gallery.contains(" id=\"dark-reason\"") && gallery.contains(" for=\"dark-reason\"")
        );
        assert!(gallery.contains("aria-invalid=\"true\" aria-describedby=\"light-bad-err\""));
    }

    #[test]
    fn german_unless_asked_otherwise() {
        assert_eq!(Lang::negotiate(None, None), Lang::De);
        assert_eq!(Lang::negotiate(Some("en"), Some("de-DE")), Lang::En);
        assert_eq!(Lang::negotiate(None, Some("fr-FR, en-GB;q=0.8")), Lang::En);
        assert_eq!(Lang::negotiate(Some("xx"), Some("fr")), Lang::De);
    }

    #[test]
    fn dates_and_decimals_are_written_the_reader_s_way() {
        let date = time::macros::date!(2027 - 01 - 01);
        assert_eq!(Lang::De.date(date), "01.01.2027");
        assert_eq!(Lang::En.date(date), "1 Jan 2027");
        let value = rust_decimal::Decimal::new(833, 1);
        assert_eq!(Lang::De.decimal(value), "83,3");
        assert_eq!(Lang::En.decimal(value), "83.3");
    }

    async fn status_of(router: Router, authorization: Option<&str>) -> Response {
        use tower_service::Service as _;
        let mut request = axum::http::Request::builder().uri("/");
        if let Some(value) = authorization {
            request = request.header(header::AUTHORIZATION, value);
        }
        let mut router = router;
        router
            .call(request.body(axum::body::Body::empty()).unwrap())
            .await
            .unwrap()
    }

    fn page_router(tokens: Vec<&str>) -> Router {
        let operators = crate::authority::Operators::new(
            tokens
                .into_iter()
                .map(|token| {
                    (
                        crate::Actor::operator("ops").unwrap(),
                        crate::authority::Token::new(token),
                    )
                })
                .collect(),
        );
        operator_page(
            Router::new().route("/", get(|| async { html("<p>x</p>".to_owned()) })),
            operators,
        )
    }

    fn basic(user_password: &str) -> String {
        use base64::Engine as _;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(user_password)
        )
    }

    #[tokio::test]
    async fn sr_050_a_browser_gets_in_with_an_operator_token_as_its_password_and_nothing_else() {
        let ok = status_of(
            page_router(vec!["op-token"]),
            Some(&basic("anyone:op-token")),
        )
        .await;
        assert_eq!(ok.status(), axum::http::StatusCode::OK);

        for offered in [
            None,
            Some(basic("anyone:wrong")),
            Some(basic("op-token")),
            Some("Bearer op-token".to_owned()),
            Some("Basic ???".to_owned()),
        ] {
            let refused = status_of(page_router(vec!["op-token"]), offered.as_deref()).await;
            assert_eq!(
                refused.status(),
                axum::http::StatusCode::UNAUTHORIZED,
                "{offered:?}"
            );
            assert!(
                refused.headers()[header::WWW_AUTHENTICATE]
                    .to_str()
                    .unwrap()
                    .starts_with("Basic realm=")
            );
            // SR-052: the refusal carries the page headers too.
            assert_eq!(refused.headers()[header::CONTENT_SECURITY_POLICY], CSP);
            assert_eq!(refused.headers()[header::X_FRAME_OPTIONS], "DENY");
            assert_eq!(refused.headers()[header::CACHE_CONTROL], "no-store");
        }

        // Nobody configured: nobody admitted, not everybody.
        let empty = status_of(page_router(Vec::new()), Some(&basic("a:"))).await;
        assert_eq!(empty.status(), axum::http::StatusCode::UNAUTHORIZED);
    }

    #[test]
    fn every_page_carries_its_policy() {
        let response = html("<p>x</p>".to_owned());
        let headers = response.headers();
        assert_eq!(headers[header::CONTENT_SECURITY_POLICY], CSP);
        assert_eq!(headers[header::X_FRAME_OPTIONS], "DENY");
        assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
        assert!(CSP.contains("frame-ancestors 'none'"));
        assert!(!CSP.contains("unsafe-inline"));
    }
}
