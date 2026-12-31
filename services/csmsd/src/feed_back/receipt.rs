//! What the driver's receipt says of the energy their car fed back: how much,
//! what it earns or why nothing, on the signed values the page already shows.

use emob_cdr::FeedBackCredit;
use emob_core::Energy;
use emob_service::ui::{Lang, escape};

use super::{FeedBack, Payment, Unpaid};
use crate::journal::Key;
use crate::receipt::{money, number};

/// One transaction's discharge, as the page shows it.
pub(crate) enum Back {
    Paid {
        fed: Energy,
        credit: FeedBackCredit,
    },
    Unpaid {
        fed: Energy,
        why: Unpaid,
    },
    /// No signed value supports it.
    Unsigned {
        reported: Option<Energy>,
    },
}

pub(crate) fn of(held: &FeedBack, key: &Key) -> Option<Back> {
    if let Some(record) = held.records.get(key) {
        let fed = record.cdr.total_energy;
        return Some(match &record.payment {
            Payment::Credited { credit } => Back::Paid {
                fed,
                credit: credit.clone(),
            },
            Payment::Unpaid { why } => Back::Unpaid { fed, why: *why },
        });
    }
    held.lost.get(key).map(|lost| Back::Unsigned {
        reported: lost.reported,
    })
}

const fn why(why: Unpaid, lang: Lang) -> &'static str {
    let (de, en) = match why {
        Unpaid::NotDeclared => (
            "Dieser Ladepunkt ist nicht für das Zurückspeisen eingerichtet. Die Energie ist erfasst und wird nicht vergütet.",
            "This charge point is not set up for feeding back. The energy is recorded and not paid for.",
        ),
        Unpaid::NoMeteringConcept => (
            "Für diesen Standort gibt es noch kein genehmigtes Messkonzept. Ohne das darf die Energie nicht vergütet werden; sie ist erfasst.",
            "This site has no approved metering concept yet. Without one the energy may not be paid for; it is recorded.",
        ),
        Unpaid::NoPrice => (
            "Der Tarif, der vor dem Laden angezeigt wurde, vergütet Zurückspeisen nicht.",
            "The tariff shown before the session pays nothing for feeding back.",
        ),
        Unpaid::NoAgreement => (
            "Vergütet wird nur mit einem Vertrag dieses Betreibers.",
            "Only a contract with this operator is paid.",
        ),
    };
    match lang {
        Lang::De => de,
        Lang::En => en,
    }
}

fn kwh(energy: Energy, lang: Lang) -> String {
    escape(&format!("{} kWh", number(&energy.kwh().to_string(), lang)))
}

impl Back {
    /// The figure beside what was charged.
    pub(crate) fn stat(&self, lang: Lang) -> String {
        let fed = match self {
            Self::Paid { fed, .. } | Self::Unpaid { fed, .. } => *fed,
            Self::Unsigned { .. } => return String::new(),
        };
        format!(
            "<div class=\"stat\"><span class=\"muted\">{}</span><span class=\"value\">{}</span></div>",
            lang.pick("Zurückgespeist", "Fed back"),
            kwh(fed, lang),
        )
    }

    /// The part of its own.
    pub(crate) fn section(&self, lang: Lang) -> String {
        let title = lang.pick("Rückspeisung", "Feeding back");
        match self {
            Self::Paid { fed, credit } => {
                let currency = credit.amount.currency();
                format!(
                    "<h2>{title}</h2><div class=\"scroll\"><table class=\"price\"><tbody>\
                     <tr><td>{}<br><span class=\"muted num\">{} × {}/kWh</span></td><td class=\"num\">{}</td></tr>\
                     </tbody></table></div><p class=\"muted\">{}</p>",
                    lang.pick("Vergütung", "Payment to you"),
                    kwh(*fed, lang),
                    escape(&format!(
                        "{} {}",
                        number(&credit.per_kwh.normalize().to_string(), lang),
                        if currency == emob_core::Currency::EUR {
                            "€".to_owned()
                        } else {
                            currency.to_string()
                        }
                    )),
                    escape(&money(credit.amount.amount(), currency, lang)),
                    lang.pick(
                        "Sie steht als eigene Position auf der Monatsabrechnung Ihres Vertrags. Der Preis für das Laden bleibt, wie er oben steht.",
                        "It is a line of its own on your contract's monthly bill. The price for charging stays as above."
                    ),
                )
            }
            Self::Unpaid { why: reason, .. } => {
                format!("<h2>{title}</h2><p>{}</p>", why(*reason, lang))
            }
            Self::Unsigned { reported } => format!(
                "<h2>{title}</h2><p>{}{} <span class=\"cite\">[MessEG §33]</span></p>",
                reported
                    .map(|energy| format!("{}: ", kwh(energy, lang)))
                    .unwrap_or_default(),
                lang.pick(
                    "Das Auto hat Energie zurückgespeist, der Zähler hat sie nicht signiert. Ohne signierten Messwert darf sie nicht vergütet werden.",
                    "The car fed energy back and the meter did not sign it. Without a signed value it may not be paid for."
                ),
            ),
        }
    }
}
