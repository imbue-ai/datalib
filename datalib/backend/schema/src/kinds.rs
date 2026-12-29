// What a row or a data node is, for a person: the label the grid's Kind
// column and the Library tree show and `kind:` matches. A kind is a
// constant, defined once by the crate that knows what it means: a source's
// own in its render crate's `kinds.rs`, one several sources write (an AI
// chat's `LLM Response`, a `Contact`) in the crate they share. A row and
// the node of the same thing take the one constant, so they cannot spell
// it two ways.

/// A kind of row or data node: see the file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Kind {
    label: &'static str,
    key: Option<NodeKey>,
}

/// The search key that finds a node of a kind by its name, and every row
/// under it: `channel:bridge`, `project:"Bridge Operations"`. Written on
/// the node as `datalib_nodes.search_key`.
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Hash,
    PartialOrd,
    Ord,
    strum::EnumString,
    strum::IntoStaticStr,
    strum::VariantArray,
)]
#[strum(serialize_all = "snake_case")]
pub enum NodeKey {
    /// A Slack or Discord channel, a named Google Chat space.
    Channel,
    /// A project, a repository, a project folder, or a folder a source
    /// files its conversations in (Takeout's products, Facebook's inboxes
    /// and groups).
    Project,
    /// A Slack workspace, a Discord server, a Claude organization.
    Org,
    /// A login a source holds several of: an email account.
    Account,
    /// A calendar.
    Calendar,
}

impl NodeKey {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

impl Kind {
    pub const fn new(label: &'static str) -> Self {
        Kind { label, key: None }
    }

    /// This kind, found by `key`.
    pub const fn found_by(self, key: NodeKey) -> Self {
        Kind {
            key: Some(key),
            ..self
        }
    }

    pub const fn key(self) -> Option<NodeKey> {
        self.key
    }

    /// A kind composed while running from parts upstream names, as
    /// Beeper's network and event type are: each distinct label is kept
    /// once for the life of the process. Only a crate's `kinds.rs` calls
    /// it, so the composition is still written in one place.
    pub fn interned(label: String) -> Self {
        use std::collections::HashSet;
        use std::sync::{LazyLock, Mutex};
        static LABELS: LazyLock<Mutex<HashSet<&'static str>>> =
            LazyLock::new(|| Mutex::new(HashSet::new()));
        let mut labels = LABELS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(held) = labels.get(label.as_str()) {
            return Kind::new(held);
        }
        let held: &'static str = Box::leak(label.into_boxed_str());
        labels.insert(held);
        Kind::new(held)
    }

    pub const fn label(self) -> &'static str {
        self.label
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label)
    }
}

impl serde::Serialize for Kind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.label)
    }
}

impl From<Kind> for String {
    fn from(k: Kind) -> String {
        k.label.to_string()
    }
}

impl PartialEq<Kind> for String {
    fn eq(&self, other: &Kind) -> bool {
        self == other.label
    }
}

impl PartialEq<Kind> for &str {
    fn eq(&self, other: &Kind) -> bool {
        *self == other.label
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A label composed twice is one kind, kept once.
    #[test]
    fn an_interned_label_is_kept_once() {
        let a = Kind::interned(format!("{} Message", "Signal"));
        let b = Kind::interned("Signal Message".to_string());
        assert_eq!(a, b);
        assert!(std::ptr::eq(a.label(), b.label()));
        assert_eq!(a, Kind::new("Signal Message"));
    }
}
