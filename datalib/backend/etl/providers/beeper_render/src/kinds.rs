//! The kinds of row a Beeper source writes (`datalib_schema::kinds`).
//! Beeper bridges many networks, so each kind is its network's: a
//! Signal message bridged through Beeper is a `Signal Message`, as Signal's
//! own source writes it. They are composed here from the network and the
//! event type, which upstream names.

use datalib_schema::kinds::{Kind, NodeKey};

use crate::render::normalize::network_label;

/// An account Beeper bridges: the place its chats sit in.
pub const ACCOUNT: Kind = Kind::new("Beeper Account").found_by(NodeKey::Account);

/// A chat on `network`: `Signal Chat`, and `Google Chat` for Google
/// Chat's, as Takeout's own Google Chat source names it.
pub fn chat(network: &str) -> Kind {
    let label = network_label(network);
    Kind::interned(match label.ends_with(" Chat") {
        true => label.to_string(),
        false => format!("{label} Chat"),
    })
}

pub fn reaction(network: &str) -> Kind {
    Kind::interned(format!("{} Reaction", network_label(network)))
}

/// A message of Matrix event type `ev_type`.
pub fn message(network: &str, ev_type: &str) -> Kind {
    let label = network_label(network);
    Kind::interned(match ev_type {
        "TEXT" | "NOTICE" => format!("{label} Message"),
        "IMAGE" => format!("{label} Image"),
        "VIDEO" => format!("{label} Video"),
        "FILE" => format!("{label} File"),
        "AUDIO" | "VOICE" => format!("{label} Audio"),
        "MEMBERSHIP" => format!("{label} Membership"),
        // Distinct `Hidden` kind so consumers can filter cheaply
        // (`kind = "Signal Hidden"`), as MEMBERSHIP is.
        "HIDDEN" => format!("{label} Hidden"),
        other => format!("{label} {other}"),
    })
}
