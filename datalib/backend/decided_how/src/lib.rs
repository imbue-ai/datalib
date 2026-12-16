//! Who decided something a person's store keeps: the person, or an agent
//! on their behalf, whose word waits for the person where the store says
//! so. The contacts app's links, the Annotations app's annotations and
//! the problem mutes all store it, spelled the same.

use serde::{Deserialize, Serialize};
use strum::{EnumString, IntoStaticStr, VariantArray};

#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    EnumString,
    IntoStaticStr,
    VariantArray,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum DecidedHow {
    Manual,
    Agent,
}

impl DecidedHow {
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    /// `None` for a spelling this build does not know.
    pub fn parse(s: &str) -> Option<Self> {
        s.parse().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// strum writes the stores, serde the wire: two spellings of one value
    /// would read a stored row back as unknown.
    #[test]
    fn strum_and_serde_spell_it_the_same() {
        for &v in DecidedHow::VARIANTS {
            assert_eq!(serde_json::to_value(v).unwrap(), v.as_str());
            assert_eq!(DecidedHow::parse(v.as_str()), Some(v));
        }
    }
}
