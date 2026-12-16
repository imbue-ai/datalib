//! Where a piece sits in its document: `sections.order_key`. A renderer
//! that knows an order of its own (a chat's messages by when they were
//! sent, then upstream's id) keys each piece by it, so a piece keeps its key
//! when another is put before it; one that does not is keyed by position.
//! Keys compare as text the way their parts compare as a tuple, in SQL and
//! in Rust alike.

use std::fmt;

/// An encoded tuple of numbers and text. A number is `i` and 16 hex
/// digits, its sign bit flipped so negative numbers sort first; text is
/// `t`, the hex of its bytes, and `.`, which sorts before any digit so a
/// shorter text sorts first. A tuple that starts another sorts before it.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OrderKey(String);

impl OrderKey {
    /// The key of the piece at `position` among its document's.
    pub fn position(position: usize) -> Self {
        Self::default().number(i64::try_from(position).unwrap_or(i64::MAX))
    }

    /// The key with `n` after its parts.
    pub fn number(mut self, n: i64) -> Self {
        let flipped = (n as u64) ^ (1 << 63);
        self.0.push_str(&format!("i{flipped:016x}"));
        self
    }

    /// The key with `text` after its parts.
    pub fn text(mut self, text: &str) -> Self {
        self.0.push('t');
        for b in text.bytes() {
            self.0.push_str(&format!("{b:02x}"));
        }
        self.0.push('.');
        self
    }

    /// `key` where it spells a key, as one a reader sent back.
    pub fn parse(key: &str) -> Option<Self> {
        let hex = |s: &str| s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !key.is_ascii() {
            return None;
        }
        let mut rest = key;
        while !rest.is_empty() {
            rest = match rest.as_bytes()[0] {
                b'i' if rest.len() >= 17 && hex(&rest[1..17]) => &rest[17..],
                b't' => {
                    let end = rest.find('.')?;
                    let digits = &rest[1..end];
                    if !digits.len().is_multiple_of(2) || !hex(digits) {
                        return None;
                    }
                    &rest[end + 1..]
                }
                _ => return None,
            };
        }
        (!key.is_empty()).then(|| Self(key.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Display for OrderKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    enum P {
        N(i64),
        T(&'static str),
    }

    fn key(parts: &[P]) -> OrderKey {
        parts.iter().fold(OrderKey::default(), |k, p| match p {
            P::N(n) => k.number(*n),
            P::T(t) => k.text(t),
        })
    }

    #[test]
    fn keys_sort_as_their_tuples_do() {
        use P::*;
        let sorted = [
            key(&[N(i64::MIN)]),
            key(&[N(-1)]),
            key(&[N(0)]),
            key(&[N(0), N(5)]),
            key(&[N(0), T("")]),
            key(&[N(0), T("a")]),
            key(&[N(0), T("a"), N(1)]),
            key(&[N(0), T("ab")]),
            key(&[N(0), T("b")]),
            key(&[N(0), T("é")]),
            key(&[N(1)]),
            key(&[N(255)]),
            key(&[N(256)]),
            key(&[N(i64::MAX)]),
            key(&[T("")]),
        ];
        for w in sorted.windows(2) {
            assert!(w[0] < w[1], "{} < {}", w[0], w[1]);
        }
    }

    #[test]
    fn a_key_parses_back_and_nothing_else_does() {
        let k = key(&[P::N(-7), P::T("x.y"), P::N(3)]);
        assert_eq!(OrderKey::parse(k.as_str()), Some(k));
        for bad in [
            "",
            "5",
            "i12",
            "tab",
            "t6.",
            "t6g.",
            "iFFFFFFFFFFFFFFFF",
            "x",
            "ié0000000000000000",
        ] {
            assert_eq!(OrderKey::parse(bad), None, "{bad}");
        }
    }
}
