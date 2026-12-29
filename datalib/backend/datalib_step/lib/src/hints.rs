//! Failure classification + per-provider auth remediation hints.

use anyhow::Result;
use datalib_etl::upstream::Upstream;
use datalib_step_protocol::FailureKind;

use crate::source_type::SourceType;

use crate::events::{Emitter, OutputClaim};

/// Which [`FailureKind`] a failure is. The scheduler's retry policy keys
/// off the answer, so this is the runner's vocabulary rather than a label
/// of our own. It reads types, never the words: whoever judged a refusal
/// says so with an [`Upstream`] in the chain.
pub fn classify(e: &anyhow::Error) -> FailureKind {
    if e.chain().any(|c| {
        c.is::<datalib_store_meta::guard::NewerBuild>()
            || c.is::<datalib_store_meta::ladder::AheadOfLadder>()
    }) {
        return FailureKind::Incompatible;
    }
    if e.chain().any(|c| {
        c.is::<datalib_etl::run_problems::GaveUp>()
            || c.is::<datalib_etl::run_problems::Unfinished>()
    }) {
        return FailureKind::Incomplete;
    }
    let io_kind = e
        .chain()
        .find_map(|c| c.downcast_ref::<std::io::Error>().map(std::io::Error::kind));
    if io_kind == Some(std::io::ErrorKind::PermissionDenied) {
        return FailureKind::Permission;
    }
    match Upstream::in_chain(e) {
        Some(Upstream::CredentialRefused | Upstream::NotPermitted) => return FailureKind::Auth,
        Some(Upstream::RateLimited) => return FailureKind::RateLimited,
        Some(Upstream::Unavailable) => return FailureKind::Transient,
        None => {}
    }
    use std::io::ErrorKind::*;
    match io_kind {
        Some(TimedOut | ConnectionRefused | ConnectionReset | ConnectionAborted) => {
            FailureKind::Transient
        }
        _ => FailureKind::Data,
    }
}

/// If `res` failed in a way a person fixes — a credential, or access
/// the OS withheld — emit the fix-it hint as a structured event (before
/// the outcome line the caller will emit).
pub fn emit_hint_on_failure(
    emitter: &Emitter,
    source_type: SourceType,
    sign_in: &[(&str, String)],
    res: &Result<Vec<OutputClaim>>,
) {
    let Err(e) = res else { return };
    let gateway = std::env::var_os(datalib_env::LATCHKEY_GATEWAY).is_some_and(|v| !v.is_empty());
    let Some(msg) = hint_for(e, source_type, sign_in, gateway) else {
        return;
    };
    emitter.hint(msg);
}

/// The fix-it hint for `e`, if a person fixes it. `gateway`: latchkey's
/// credentials live behind a gateway, where `latchkey auth browser` is
/// refused and the gateway's own page is where a sign-in or a permission
/// is granted.
pub fn hint_for(
    e: &anyhow::Error,
    source_type: SourceType,
    sign_in: &[(&str, String)],
    gateway: bool,
) -> Option<String> {
    Some(match classify(e) {
        FailureKind::Auth if Upstream::in_chain(e) == Some(Upstream::NotPermitted) => {
            NOT_PERMITTED_HINT.to_string()
        }
        FailureKind::Auth if gateway => GATEWAY_AUTH_HINT.to_string(),
        FailureKind::Auth => auth_hint_for(source_type, sign_in),
        FailureKind::Permission => PERMISSION_HINT.to_string(),
        _ => return None,
    })
}

const NOT_PERMITTED_HINT: &str = "\
latchkey refused this request on its permissions before it reached the \
service, so signing in again will not help. Grant the permission it \
needs: behind a latchkey gateway, ask for it where the gateway is \
managed; on this machine, edit latchkey's permissions file.";

const GATEWAY_AUTH_HINT: &str = "\
The service did not accept the credential the latchkey gateway holds \
for it, or the gateway holds none. Sign in again where the gateway is \
managed; `latchkey auth` commands are refused through a gateway.";

/// macOS keeps some folders private (Desktop, Documents, Downloads,
/// cloud storage, removable volumes) and lets an app in only once the
/// person has chosen the path in an open panel. `docs/dev/wizard_file_pickers.md`
/// §"What the picker buys us in macOS permissions".
const PERMISSION_HINT: &str = "\
The operating system would not let Datalib read a file this source's \
settings name (\"Operation not permitted\"). On a Mac that is privacy \
protection, not a broken file: choosing the folder in Datalib's own picker \
is what grants access, and that grant can lapse.

In the app: on the Manage screen, press \"Choose folder again\" on this \
source's row and pick the same folder; it syncs again on its own. For a \
grant that lasts, give Datalib Full Disk Access in System Settings → \
Privacy & Security.

From a terminal, the terminal app is the one that needs the access.";

/// Appended to every per-provider hint whose service can hold more than
/// one stored account, so the multi-account case is answered where the
/// user is already looking rather than only in the docs.
const MULTI_ACCOUNT_NOTE: &str = "\n\n\
Signed in to this service with more than one account? Store the \
credential under the one you mean (`--account` is a latchkey *global* \
option, so it precedes the subcommand):\n\
  {LK} --account \"you@example.com\" auth set <service> -H \"...\"\n\
then name that same account on the source, so the download \
authenticates as it:\n\
  [steps.params.latchkey_settings]\n\
  account = \"you@example.com\"\n\
`{LK} auth list` shows what is stored for each service. With two \
stored and none named, latchkey refuses the request as ambiguous \
rather than guessing.";

/// A source whose page shows no sign-in command, or a build that cannot
/// find latchkey.
const GENERIC_AUTH_HINT: &str = "\
The service refused the credential, or latchkey holds none. \
`datalib-step help {TYPE} setup` says how to sign in. \
In a checkout, confirm the router curl and its impersonator sibling are \
fetched (`bazel build //third-party/latchkey-curl-shims`), or set \
$DATALIB_CURL_ROUTER / $LATCHKEY_CURL to the router explicitly, and \
that `{LK} auth list` shows entries.";

/// The fix-it text for a refused credential. `sign_in` is the source's
/// page's sign-in commands, by way in (`datalib_agent_docs::sources::sign_in`),
/// so the hint and `datalib-step help` cannot disagree. `{LK}` resolves to
/// the app-bundled `latchkey` launcher in the packaged app, else
/// `npx -y latchkey@<pin>`, so the printed commands run as they are.
pub fn auth_hint_for(source_type: SourceType, sign_in: &[(&str, String)]) -> String {
    let name = source_type.as_str();
    let mut hint = if sign_in.is_empty() {
        GENERIC_AUTH_HINT.replace("{TYPE}", name)
    } else {
        let several = sign_in.iter().any(|(way, _)| *way != sign_in[0].0);
        let mut text = String::from(
            "The service refused the credential latchkey holds for this source, \
             or latchkey holds none. Sign in again:\n",
        );
        for (way, block) in sign_in {
            text.push('\n');
            if several {
                text.push_str(&format!("{way}:\n"));
            }
            for line in block.lines() {
                let line = match line.strip_prefix("latchkey ") {
                    Some(rest) => format!("{{LK}} {rest}"),
                    None => line.to_string(),
                };
                text.push_str(&format!("  {line}\n"));
            }
        }
        text.push_str(&format!("\n`datalib-step help {name} setup` has the rest."));
        text
    };
    // The multi-account note only makes sense where latchkey holds the
    // credential.
    if source_type.uses_latchkey_account() {
        hint.push_str(MULTI_ACCOUNT_NOTE);
    }
    hint.replace("{LK}", &datalib_core::node_runtime::latchkey_cli_hint())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_reads_the_marker_a_provider_attached() {
        let auth = anyhow::Error::new(Upstream::CredentialRefused).context("fetch /me");
        assert_eq!(classify(&auth), FailureKind::Auth);
        let rl = anyhow::Error::new(Upstream::RateLimited);
        assert_eq!(classify(&rl), FailureKind::RateLimited);
        let down = anyhow::Error::new(Upstream::Unavailable);
        assert_eq!(classify(&down), FailureKind::Transient);
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert_eq!(classify(&anyhow::Error::new(reset)), FailureKind::Transient);
        let other = anyhow::anyhow!("unparseable row 17");
        assert_eq!(classify(&other), FailureKind::Data);
    }

    /// A store a newer build wrote is not this build's to touch: the
    /// runner turns a step that says so at `--prepare` off.
    #[test]
    fn a_store_from_a_newer_build_is_incompatible() {
        let newer = datalib_store_meta::guard::NewerBuild {
            store: "slack/ingest/entities.doltlite_db".into(),
            wrote: "99.0.0".into(),
            running: "0.1.0".into(),
        };
        let e = anyhow::Error::new(newer).context("open the raw store");
        assert_eq!(classify(&e), FailureKind::Incompatible);
        let ahead = datalib_store_meta::ladder::AheadOfLadder { stored: 9, top: 4 };
        assert_eq!(
            classify(&anyhow::Error::new(ahead)),
            FailureKind::Incompatible
        );
    }

    /// The words are never read. Gmail's spent daily quota is a 403 whose
    /// message says "HTTP 403", and a signed URL's refusal says it too;
    /// neither is a credential to sign in again for (both were, by text).
    #[test]
    fn a_status_in_the_words_is_not_a_classification() {
        for said in [
            "Gmail API https://gmail.googleapis.com/x → HTTP 403: the project's daily quota is spent",
            "every window was refused (HTTP 403); check the device id and its start",
            "HTTP 401 Unauthorized; rate limit; timed out",
        ] {
            assert_eq!(classify(&anyhow::anyhow!("{said}")), FailureKind::Data, "{said}");
        }
    }

    /// The transport's own failures carry their meaning to the classifier
    /// through any provider error that keeps them as a source.
    #[test]
    fn the_transports_failures_classify_through_its_source() {
        use datalib_etl_web::http::{HttpError, HttpService, ShownUrl};
        let timeout = HttpError::Timeout {
            service: HttpService::Slack,
            url: ShownUrl::new(HttpService::Slack, "https://slack.com/api/auth.test"),
            timeout_ms: 60_000,
        };
        assert_eq!(
            classify(&anyhow::Error::new(timeout).context("list channels")),
            FailureKind::Transient
        );
        let unregistered = HttpError::curl_exit(
            HttpService::Claude,
            "https://claude.ai/api/organizations",
            1,
            "Error: No service matches URL: https://claude.ai/api/organizations",
        );
        assert_eq!(
            classify(&anyhow::Error::new(unregistered)),
            FailureKind::Auth
        );
        let throttled = HttpError::GaveUp {
            service: HttpService::Slack,
            url: ShownUrl::new(
                HttpService::Slack,
                "https://slack.com/api/conversations.history",
            ),
            reason: "50 failed in a row; last attempt: HTTP 429".into(),
            last_status: Some(429),
        };
        assert_eq!(
            classify(&anyhow::Error::new(throttled)),
            FailureKind::RateLimited
        );
        let gave_up_on_500s = HttpError::GaveUp {
            service: HttpService::Slack,
            url: ShownUrl::new(
                HttpService::Slack,
                "https://slack.com/api/conversations.history",
            ),
            reason: "50 failed in a row; last attempt: HTTP 500".into(),
            last_status: Some(500),
        };
        assert_eq!(
            classify(&anyhow::Error::new(gave_up_on_500s)),
            FailureKind::Data
        );
    }

    /// macOS refusing a read of a configured path (EPERM, "Operation not
    /// permitted") is a person's to fix, not bad data.
    #[test]
    fn an_os_refusal_anywhere_in_the_chain_is_permission() {
        let eperm = std::io::Error::from_raw_os_error(1);
        let e = anyhow::Error::new(eperm)
            .context("read /backups/msgstore.db.crypt15")
            .context("decrypt /backups/msgstore.db.crypt15");
        assert_eq!(classify(&e), FailureKind::Permission);
        let eacces = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            classify(&anyhow::Error::new(eacces)),
            FailureKind::Permission
        );
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert_eq!(classify(&anyhow::Error::new(missing)), FailureKind::Data);
    }

    /// A give-up says `timeout` or `HTTP 429` in its words; it is still
    /// `incomplete`, never a kind the runner would retry at once (#1157).
    #[test]
    fn a_give_up_is_incomplete_whatever_its_words() {
        let said = "HTTP 429 too many requests; stopped after 50 failed in a row";
        let e = anyhow::Error::new(datalib_etl::run_problems::GaveUp(said.to_string()))
            .context("source tng-mail");
        assert_eq!(classify(&e), FailureKind::Incomplete);
    }

    fn email_sign_in() -> Vec<(&'static str, String)> {
        vec![
            ("Fastmail (JMAP)", "latchkey auth browser fastmail\n".into()),
            (
                "Gmail",
                "latchkey auth browser google-gmail --scopes x\n".into(),
            ),
        ]
    }

    /// latchkey's permissions refusing a call was advised as "log in
    /// again", which cannot help; and behind a gateway, `latchkey auth
    /// browser` is refused, so a hint naming it sends the person nowhere.
    #[test]
    fn a_hint_says_what_fixes_a_refusal_where_the_credential_lives() {
        let sign_in = email_sign_in();
        let not_permitted = anyhow::Error::new(Upstream::NotPermitted).context("list calendars");
        assert_eq!(classify(&not_permitted), FailureKind::Auth);
        for gateway in [false, true] {
            let hint = hint_for(&not_permitted, SourceType::Email, &sign_in, gateway).unwrap();
            assert!(hint.contains("permission"), "{hint}");
            assert!(!hint.contains("auth browser"), "{hint}");
        }
        let refused = anyhow::Error::new(Upstream::CredentialRefused);
        let local = hint_for(&refused, SourceType::Email, &sign_in, false).unwrap();
        assert!(local.contains("auth browser"), "{local}");
        let behind = hint_for(&refused, SourceType::Email, &sign_in, true).unwrap();
        assert!(behind.contains("gateway"), "{behind}");
        assert!(!behind.contains("auth browser"), "{behind}");
    }

    /// The commands are the page's, under the way in each belongs to, run
    /// through the launcher this build has.
    #[test]
    fn an_auth_hint_prints_the_pages_sign_in_by_way_in() {
        let hint = auth_hint_for(SourceType::Email, &email_sign_in());
        assert!(
            !hint.contains("{LK}"),
            "placeholder must be substituted: {hint}"
        );
        assert!(
            !hint.contains("\n  latchkey "),
            "the launcher replaces `latchkey`: {hint}"
        );
        assert!(hint.contains("Fastmail (JMAP):\n  "), "{hint}");
        assert!(
            hint.contains(" auth browser google-gmail --scopes x\n"),
            "{hint}"
        );
        assert!(hint.contains("datalib-step help email setup"), "{hint}");
        let one_way = auth_hint_for(
            SourceType::Slack,
            &[("Slack", "latchkey auth browser slack\n".into())],
        );
        assert!(
            !one_way.contains("Slack:"),
            "one way in needs no label: {one_way}"
        );
        let none = auth_hint_for(SourceType::Perseus, &[]);
        assert!(none.contains("datalib-step help perseus setup"), "{none}");
    }
}
