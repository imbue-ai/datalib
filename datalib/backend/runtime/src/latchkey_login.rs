//! What a browser login asks each latchkey service for. Datalib only
//! reads, so a service whose pinned latchkey offers a read-only scope is
//! asked for that alone (`docs/dev/latchkey.md` §"Read-only sign-ins").

const DRIVE_READONLY: &str = "https://www.googleapis.com/auth/drive.readonly";

/// Each service Datalib signs in to with narrower scopes than latchkey's
/// default, and those scopes. The Drive source's four services all get
/// `drive.readonly`: the Docs, Sheets and Slides APIs answer every read
/// the download makes with it, and `google-docs` also carries Drive's
/// file URLs.
pub const LOGIN_SCOPES: &[(&str, &[&str])] = &[
    ("google-drive", &[DRIVE_READONLY]),
    ("google-docs", &[DRIVE_READONLY]),
    ("google-sheets", &[DRIVE_READONLY]),
    ("google-slides", &[DRIVE_READONLY]),
    (
        "google-gmail",
        &["https://www.googleapis.com/auth/gmail.readonly"],
    ),
    (
        "google-calendar",
        &["https://www.googleapis.com/auth/calendar.readonly"],
    ),
    (
        "google-people",
        &["https://www.googleapis.com/auth/contacts.readonly"],
    ),
    (
        "google-chat",
        &[
            "https://www.googleapis.com/auth/chat.spaces.readonly",
            "https://www.googleapis.com/auth/chat.messages.readonly",
            "https://www.googleapis.com/auth/chat.memberships.readonly",
            "https://www.googleapis.com/auth/chat.messages.reactions.readonly",
        ],
    ),
];

pub fn login_scopes(service: &str) -> Option<&'static [&'static str]> {
    LOGIN_SCOPES
        .iter()
        .find(|(name, _)| *name == service)
        .map(|(_, scopes)| *scopes)
}

/// `auth browser <service>`, with `--scopes` for a service in
/// [`LOGIN_SCOPES`]. Global options such as `--account` go before it.
pub fn browser_login_args(service: &str) -> Vec<String> {
    let mut args = vec![
        "auth".to_string(),
        "browser".to_string(),
        service.to_string(),
    ];
    if let Some(scopes) = login_scopes(service) {
        args.push("--scopes".to_string());
        args.push(scopes.join(","));
    }
    args
}

/// The same login as a person would type it, for a hint that says
/// `latchkey auth browser …`.
pub fn browser_login_command(service: &str) -> String {
    format!("latchkey {}", browser_login_args(service).join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_google_login_asks_for_read_only_scopes() {
        assert_eq!(
            browser_login_args("google-drive"),
            [
                "auth",
                "browser",
                "google-drive",
                "--scopes",
                "https://www.googleapis.com/auth/drive.readonly"
            ]
        );
        for (_, scopes) in LOGIN_SCOPES {
            assert!(
                scopes.iter().all(|s| s.ends_with(".readonly")),
                "{scopes:?}"
            );
        }
    }

    #[test]
    fn another_service_gets_latchkeys_default() {
        assert_eq!(browser_login_args("slack"), ["auth", "browser", "slack"]);
        assert_eq!(
            browser_login_command("slack"),
            "latchkey auth browser slack"
        );
    }
}
