//! The networks Beeper bridges, and which one an account is on.

use strum::{EnumString, IntoStaticStr, VariantArray};

#[derive(Debug, Clone, Copy, PartialEq, Eq, EnumString, IntoStaticStr, VariantArray)]
#[strum(serialize_all = "lowercase")]
pub enum Network {
    Signal,
    GoogleChat,
    Slack,
    WhatsApp,
    Telegram,
    Discord,
    LinkedIn,
    Twitter,
    Instagram,
    Facebook,
    Sms,
}

impl Network {
    /// As the `networks` setting names it.
    pub fn as_str(self) -> &'static str {
        self.into()
    }

    pub fn label(self) -> &'static str {
        match self {
            Network::Signal => "Signal",
            Network::GoogleChat => "Google Chat",
            Network::Slack => "Slack",
            Network::WhatsApp => "WhatsApp",
            Network::Telegram => "Telegram",
            Network::Discord => "Discord",
            Network::LinkedIn => "LinkedIn",
            Network::Twitter => "Twitter",
            Network::Instagram => "Instagram",
            Network::Facebook => "Facebook",
            Network::Sms => "SMS",
        }
    }

    /// The network of an `index.db` account; none for one on a bridge this
    /// does not know, or on none, as Beeper's own `hungryserv` and `$space`.
    pub fn of_account(account_id: &str) -> Option<Self> {
        let bridge = bridge_of(account_id);
        let bridge = bridge.strip_prefix("local-").unwrap_or(bridge);
        Some(match bridge {
            "signal" => Network::Signal,
            "googlechat" => Network::GoogleChat,
            "slack" | "slackgo" => Network::Slack,
            "whatsapp" => Network::WhatsApp,
            "telegram" => Network::Telegram,
            "discord" | "discordgo" => Network::Discord,
            "linkedin" => Network::LinkedIn,
            "twitter" => Network::Twitter,
            "instagram" | "instagramgo" => Network::Instagram,
            "facebook" | "facebookgo" => Network::Facebook,
            "gmessages" => Network::Sms,
            _ => return None,
        })
    }
}

/// The bridge an account id names, which the login follows after a `.` or a
/// `_`: `slackgo` of `slackgo.T1701D-U0PICARD`.
pub fn bridge_of(account_id: &str) -> &str {
    account_id.split(['.', '_']).next().unwrap_or(account_id)
}

/// The login an account id ends in, `ba_TNG` of `local-signal_ba_TNG`; the
/// whole of one that is the bridge's name alone.
pub fn login_of(account_id: &str) -> &str {
    account_id
        .split_once(['.', '_'])
        .map_or(account_id, |(_bridge, login)| login)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_account_id_names_its_network() {
        let network = |id| Network::of_account(id).map(Network::as_str);
        assert_eq!(network("local-signal_ba_xyz"), Some("signal"));
        assert_eq!(network("googlechat"), Some("googlechat"));
        assert_eq!(network("googlechat.foo"), Some("googlechat"));
        assert_eq!(network("slackgo.TXY12345-UAB"), Some("slack"));
        assert_eq!(network("googlechatlikethis"), None);
        assert_eq!(network("$space"), None);
        assert_eq!(network("hungryserv"), None);
    }

    #[test]
    fn a_login_follows_the_bridge() {
        assert_eq!(login_of("local-signal_ba_TNG"), "ba_TNG");
        assert_eq!(login_of("slackgo.T1701D-U0RIKER"), "T1701D-U0RIKER");
        assert_eq!(login_of("googlechat"), "googlechat");
    }
}
