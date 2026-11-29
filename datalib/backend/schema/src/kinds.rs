// What a row or a data node is, for a person: the label the grid's Kind
// column and the Library tree show and `kind:` matches. A kind is a
// constant, defined once by the crate that knows what it means: a source's
// own in its render crate's `kinds.rs`, one several sources write (an AI
// chat's `LLM Response`, a `Contact`) in the crate they share. A row and
// the node of the same thing take the one constant, so they cannot spell
// it two ways, and a document's `markdowns.kind` is its own row's.

/// A kind of row or data node: see the file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Kind(&'static str);

impl Kind {
    pub const fn new(label: &'static str) -> Self {
        Kind(label)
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
            return Kind(held);
        }
        let held: &'static str = Box::leak(label.into_boxed_str());
        labels.insert(held);
        Kind(held)
    }

    pub const fn label(self) -> &'static str {
        self.0
    }
}

impl std::fmt::Display for Kind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl serde::Serialize for Kind {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.0)
    }
}

impl From<Kind> for String {
    fn from(k: Kind) -> String {
        k.0.to_string()
    }
}

impl PartialEq<Kind> for String {
    fn eq(&self, other: &Kind) -> bool {
        self == other.0
    }
}

impl PartialEq<Kind> for &str {
    fn eq(&self, other: &Kind) -> bool {
        *self == other.0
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
