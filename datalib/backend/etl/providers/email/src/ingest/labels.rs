//! The one label vocabulary, shared by every download mode.

/// How one label maps into the raw schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LabelMap {
    /// A `mailboxes` row, with an optional JMAP role.
    Mailbox { role: Option<&'static str> },
    /// A JMAP keyword on the email, not a mailbox of its own.
    Keyword(&'static str),
    /// Explicitly *not* seen: the absence of `$seen`, which the store
    /// keeps as a read mark.
    Unread,
    /// Carries no information we store.
    Drop,
}

/// System labels, keyed by their lowercased, backslash-stripped,
/// underscore-normalized spelling. The canonical name is Takeout's.
const SYSTEM: &[(&str, &str, LabelKind)] = &[
    ("inbox", "Inbox", LabelKind::Mailbox(Some("inbox"))),
    ("sent", "Sent", LabelKind::Mailbox(Some("sent"))),
    ("draft", "Drafts", LabelKind::Mailbox(Some("drafts"))),
    ("drafts", "Drafts", LabelKind::Mailbox(Some("drafts"))),
    ("trash", "Trash", LabelKind::Mailbox(Some("trash"))),
    ("spam", "Spam", LabelKind::Mailbox(Some("junk"))),
    ("junk", "Spam", LabelKind::Mailbox(Some("junk"))),
    ("all mail", "All Mail", LabelKind::Mailbox(Some("archive"))),
    ("important", "Important", LabelKind::Keyword("$important")),
    ("starred", "Starred", LabelKind::Keyword("$flagged")),
    ("flagged", "Starred", LabelKind::Keyword("$flagged")),
    ("opened", "Opened", LabelKind::Keyword("$seen")),
    ("read", "Opened", LabelKind::Keyword("$seen")),
    ("unread", "Unread", LabelKind::Unread),
    // "Archived" in Takeout means *absence* of Inbox, not a label.
    ("archived", "Archived", LabelKind::Drop),
    ("muted", "Muted", LabelKind::Keyword("$muted")),
    // Gmail's inbox categories. Takeout spells them "Category Promotions";
    // the API spells them CATEGORY_PROMOTIONS.
    (
        "category personal",
        "Category Personal",
        LabelKind::Mailbox(None),
    ),
    (
        "category social",
        "Category Social",
        LabelKind::Mailbox(None),
    ),
    (
        "category promotions",
        "Category Promotions",
        LabelKind::Mailbox(None),
    ),
    (
        "category updates",
        "Category Updates",
        LabelKind::Mailbox(None),
    ),
    (
        "category forums",
        "Category Forums",
        LabelKind::Mailbox(None),
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LabelKind {
    Mailbox(Option<&'static str>),
    Keyword(&'static str),
    Unread,
    Drop,
}

impl LabelKind {
    fn into_map(self) -> LabelMap {
        match self {
            LabelKind::Mailbox(role) => LabelMap::Mailbox { role },
            LabelKind::Keyword(k) => LabelMap::Keyword(k),
            LabelKind::Unread => LabelMap::Unread,
            LabelKind::Drop => LabelMap::Drop,
        }
    }
}

/// Reduce a label to the key the [`SYSTEM`] table is indexed by:
/// lowercase, `_` treated as a space so the Gmail API's
/// `CATEGORY_PROMOTIONS` lands on the same entry as Takeout's
/// `Category Promotions`, and a leading backslash stripped — Google spells
/// system labels that way on some surfaces, and normalization is the right
/// place to be liberal about it.
fn lookup_key(label: &str) -> String {
    label
        .trim()
        .strip_prefix('\\')
        .unwrap_or(label.trim())
        .replace('_', " ")
        .to_ascii_lowercase()
}

fn system_entry(label: &str) -> Option<(&'static str, LabelKind)> {
    let key = lookup_key(label);
    SYSTEM
        .iter()
        .find(|(k, _, _)| *k == key)
        .map(|(_, canonical, kind)| (*canonical, *kind))
}

/// The spelling to store for `label`, whatever spelling it arrived in.
///
/// User labels pass through untouched — their name *is* the user's, and
/// every spelling a label arrives in (a Takeout mbox's, the Gmail API's,
/// the backslashed one) writes it identically (`Work/Projects`).
pub fn canonical_name(label: &str) -> String {
    match system_entry(label) {
        Some((canonical, _)) => canonical.to_string(),
        None => label.trim().to_string(),
    }
}

pub fn map_label(label: &str) -> LabelMap {
    match system_entry(label) {
        Some((_, kind)) => kind.into_map(),
        None => LabelMap::Mailbox { role: None },
    }
}

/// What every [`mailbox_id`] starts with.
pub const NAME_KEYED_PREFIX: &str = "mbox-";

/// A Gmail label's mailbox id: Google's own label id (`INBOX`,
/// `Label_7`), which survives a rename. Scoped to the account, because
/// every account has an `INBOX`.
pub fn gmail_mailbox_id(account_id: &str, gmail_label_id: &str) -> String {
    format!("{}{gmail_label_id}", gmail_mailbox_prefix(account_id))
}

/// What every [`gmail_mailbox_id`] of one account starts with.
pub fn gmail_mailbox_prefix(account_id: &str) -> String {
    format!("gmail:{account_id}:")
}

/// The Gmail labels the keywords stand for. `UNREAD` is none of them:
/// it is a read mark.
const KEYWORD_LABELS: &[(&str, &str)] = &[("$flagged", "STARRED"), ("$important", "IMPORTANT")];

/// A Gmail message's label ids as the API spells them, sorted, read back
/// from where the row files them: its mailboxes, and the keywords
/// `STARRED` and `IMPORTANT` became. `UNREAD` is left out, as the row
/// leaves out `$seen`. `None` when a mailbox is not one of the account's
/// Gmail labels (a Takeout's, keyed by name).
pub fn gmail_label_ids<'a>(
    account_id: &str,
    mailbox_ids: impl IntoIterator<Item = &'a str>,
    keywords: &[&str],
) -> Option<Vec<String>> {
    let prefix = gmail_mailbox_prefix(account_id);
    let mut out = mailbox_ids
        .into_iter()
        .map(|id| id.strip_prefix(&prefix).map(str::to_string))
        .collect::<Option<Vec<String>>>()?;
    for (keyword, label) in KEYWORD_LABELS {
        if keywords.contains(keyword) {
            out.push(label.to_string());
        }
    }
    out.sort();
    out.dedup();
    Some(out)
}

/// The id of a label known only by name — a Takeout mbox's. Prefixed
/// `mbox-`. Where the store already has a row for the name, with Gmail's
/// real id, the mbox download files the message there instead.
pub fn mailbox_id(account_id: &str, label: &str) -> String {
    let mut h = blake3::Hasher::new();
    h.update(b"mbox:");
    h.update(account_id.as_bytes());
    h.update(b":");
    h.update(label.trim().as_bytes());
    format!("{NAME_KEYED_PREFIX}{}", &h.finalize().to_hex()[..24])
}

/// [`mailbox_id`] as the builds before blake3 spelled it, from the
/// sha256 of the same text. Only the rung that rekeys those rows calls it
/// ([`rekey_name_keyed_mailboxes`]).
#[allow(clippy::disallowed_types)] // reads ids an older build wrote
fn sha256_mailbox_id(account_id: &str, label: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"mbox:");
    h.update(account_id.as_bytes());
    h.update(b":");
    h.update(label.trim().as_bytes());
    let hex: String = h.finalize()[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("{NAME_KEYED_PREFIX}{hex}")
}

/// `(old, new)` for each name-keyed `mailboxes` row, given as `(id,
/// account_id, name)`, whose id is the sha256 recipe's for its account
/// and name. A row whose id is not that recipe's is left as it is: nothing
/// says what it was made from.
pub fn name_keyed_rekeys(rows: &[(String, String, Option<String>)]) -> Vec<(String, String)> {
    rows.iter()
        .filter_map(|(id, account, name)| {
            let name = name.as_deref()?;
            (sha256_mailbox_id(account, name) == *id)
                .then(|| (id.clone(), mailbox_id(account, name)))
        })
        .collect()
}

/// The rung that moves every name-keyed mailbox from its sha256 id to its
/// blake3 one: the row, its bookkeeping, every email filed under it and
/// each email's `mailboxIds`. The label's entity uuid is minted from the
/// id, so it moves with it.
pub async fn rekey_name_keyed_mailboxes(conn: &mut sqlx::SqliteConnection) -> anyhow::Result<()> {
    use datalib_sql::sql;
    use sqlx::Row;
    let rows: Vec<(String, String, Option<String>)> = sql!(
        "email.migrate_mailbox_blake3.read_name_keyed",
        "SELECT id, account_id, name FROM mailboxes WHERE id LIKE 'mbox-%'"
    )
    .query()
    .fetch_all(&mut *conn)
    .await?
    .iter()
    .map(|r| {
        Ok((
            r.try_get("id")?,
            r.try_get("account_id")?,
            r.try_get("name")?,
        ))
    })
    .collect::<Result<_, sqlx::Error>>()?;
    let rekeys = name_keyed_rekeys(&rows);
    if rekeys.len() < rows.len() {
        tracing::warn!(
            kept = rows.len() - rekeys.len(),
            "name-keyed mailboxes whose id is not the sha256 of their name keep it"
        );
    }
    for (old, new) in &rekeys {
        for statement in [
            sql!(
                "email.migrate_mailbox_blake3.rekey_mailbox",
                "UPDATE mailboxes SET id = ?2, payload = jsonb_set(payload, '$.id', ?2) WHERE id = ?1"
            ),
            sql!(
                "email.migrate_mailbox_blake3.rekey_mailbox_bookkeeping",
                "UPDATE mailboxes_bookkeeping SET id = ?2 WHERE id = ?1"
            ),
            sql!(
                "email.migrate_mailbox_blake3.rekey_email_payloads",
                "UPDATE emails SET payload = jsonb(json(jsonb_set(
                     jsonb_remove(payload, '$.mailboxIds.\"' || ?1 || '\"'),
                     '$.mailboxIds.\"' || ?2 || '\"', json('true'))))
                 WHERE id IN (SELECT email_id FROM email_mailboxes \
                   INDEXED BY email_mailboxes_by_mailbox WHERE mailbox_id = ?1)"
            ),
            sql!(
                "email.migrate_mailbox_blake3.rekey_email_mailboxes",
                "UPDATE email_mailboxes INDEXED BY email_mailboxes_by_mailbox \
                 SET id = email_id || '#' || ?2, mailbox_id = ?2 WHERE mailbox_id = ?1"
            ),
        ] {
            statement
                .query()
                .bind(old)
                .bind(new)
                .execute(&mut *conn)
                .await?;
        }
    }
    Ok(())
}

pub fn split_gmail_labels(value: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(&next) = chars.peek() {
                cur.push(next);
                chars.next();
            }
            continue;
        }
        if c == ',' {
            out.push(cur.trim().to_string());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out.retain(|s| !s.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The property the whole module exists for: every spelling of one
    /// Gmail label must produce one mailbox row with one id.
    #[test]
    fn all_spellings_of_a_system_label_agree() {
        for (takeout, backslashed, api) in [
            ("Inbox", "\\Inbox", "INBOX"),
            ("Sent", "\\Sent", "SENT"),
            ("Trash", "\\Trash", "TRASH"),
            ("Spam", "\\Spam", "SPAM"),
            ("Starred", "\\Starred", "STARRED"),
            ("Important", "\\Important", "IMPORTANT"),
            (
                "Category Promotions",
                "Category Promotions",
                "CATEGORY_PROMOTIONS",
            ),
        ] {
            assert_eq!(
                canonical_name(takeout),
                canonical_name(backslashed),
                "{takeout}"
            );
            assert_eq!(canonical_name(takeout), canonical_name(api), "{takeout}");
            assert_eq!(map_label(takeout), map_label(backslashed), "{takeout}");
            assert_eq!(map_label(takeout), map_label(api), "{takeout}");
            // Canonicalize first — that is the documented contract of
            // `mailbox_id`, and the step every mode performs for a label
            // Google marked as a system one.
            assert_eq!(
                mailbox_id("acct", &canonical_name(takeout)),
                mailbox_id("acct", &canonical_name(api)),
                "{takeout} and {api} would produce two mailbox rows",
            );
        }
    }

    /// Every label the checked-in Takeout fixture actually carries must
    /// canonicalize to itself — that is what leaves raw stores already on
    /// disk unchanged (and keeps `jmap_mbox` passing).
    #[test]
    fn leaves_the_takeout_fixtures_own_labels_untouched() {
        for label in [
            "Inbox",
            "Sent",
            "Starred",
            "Important",
            "Unread",
            "Category Promotions",
        ] {
            assert_eq!(canonical_name(label), label, "{label} would be rewritten");
        }
    }

    #[test]
    fn maps_system_labels_to_roles_and_keywords() {
        assert_eq!(
            map_label("INBOX"),
            LabelMap::Mailbox {
                role: Some("inbox")
            }
        );
        assert_eq!(map_label("\\Starred"), LabelMap::Keyword("$flagged"));
        assert_eq!(map_label("UNREAD"), LabelMap::Unread);
        assert_eq!(map_label("\\Muted"), LabelMap::Keyword("$muted"));
        assert_eq!(map_label("Archived"), LabelMap::Drop);
    }

    /// Both Gmail spellings of the drafts folder land on one role and one
    /// canonical name, so `DRAFT` and a Takeout `Drafts` don't fork.
    #[test]
    fn folds_the_two_drafts_spellings_together() {
        assert_eq!(canonical_name("DRAFT"), canonical_name("Drafts"));
        assert_eq!(
            map_label("DRAFT"),
            LabelMap::Mailbox {
                role: Some("drafts")
            }
        );
    }

    #[test]
    fn keeps_user_labels_verbatim_and_roleless() {
        assert_eq!(canonical_name("Work/Projects"), "Work/Projects");
        assert_eq!(map_label("Work/Projects"), LabelMap::Mailbox { role: None });
        // Nesting under a system-sounding word is still a user label.
        assert_eq!(canonical_name("Archive/Inbox"), "Archive/Inbox");
        assert_eq!(map_label("Archive/Inbox"), LabelMap::Mailbox { role: None });
    }

    /// A name-keyed id is blake3's lowercase hex, cut to 24 characters,
    /// behind `mbox-`; and the rung rekeys exactly the rows an older build
    /// keyed by the sha256 of the same text.
    #[test]
    fn a_name_keyed_id_is_blake3_and_the_sha256_ones_are_rekeyed() {
        let mut h = blake3::Hasher::new();
        h.update(b"mbox:acct:Inbox");
        let want = format!("mbox-{}", &h.finalize().to_hex()[..24]);
        assert_eq!(mailbox_id("acct", "Inbox"), want);
        // `printf 'mbox:acct:Inbox' | shasum -a 256`, its first 12 bytes:
        // the id builds before blake3 wrote.
        let old = "mbox-9376d808614d6eb45ab4a088".to_string();
        let rows = vec![
            (old.clone(), "acct".to_string(), Some("Inbox".to_string())),
            (
                "mbox-0000".to_string(),
                "acct".to_string(),
                Some("Work".to_string()),
            ),
            (sha256_mailbox_id("acct", "Sent"), "acct".to_string(), None),
        ];
        assert_eq!(name_keyed_rekeys(&rows), vec![(old, want)]);
    }

    /// Different accounts must not share mailbox ids, or two mirrors in
    /// one store would collide.
    #[test]
    fn scopes_mailbox_ids_to_the_account() {
        assert_ne!(mailbox_id("a@x", "Inbox"), mailbox_id("b@x", "Inbox"));
        assert!(mailbox_id("a@x", "Inbox").starts_with("mbox-"));
    }

    /// Gmail lets a user create a label literally named `INBOX`. Folding
    /// it onto the system inbox would merge two distinct mailboxes, so
    /// `mailbox_id` must take the name it is given and nothing else.
    #[test]
    fn does_not_canonicalize_behind_the_callers_back() {
        assert_ne!(mailbox_id("acct", "INBOX"), mailbox_id("acct", "Inbox"));
        assert_eq!(
            mailbox_id("acct", &canonical_name("INBOX")),
            mailbox_id("acct", "Inbox"),
        );
    }

    /// A Gmail label's id is Google's, so a rename keeps it; two
    /// accounts' `INBOX` stay two mailboxes.
    #[test]
    fn a_gmail_mailbox_id_is_googles_label_id_scoped_to_the_account() {
        assert_eq!(gmail_mailbox_id("a@x", "Label_7"), "gmail:a@x:Label_7");
        assert_ne!(
            gmail_mailbox_id("a@x", "INBOX"),
            gmail_mailbox_id("b@x", "INBOX")
        );
        assert!(gmail_mailbox_id("a@x", "INBOX").starts_with(&gmail_mailbox_prefix("a@x")));
    }

    /// The labels a Gmail row's mailboxes and keywords came from, in the
    /// API's spelling: what `emails.label_ids` holds.
    #[test]
    fn reads_gmails_label_ids_back_from_mailboxes_and_keywords() {
        let inbox = gmail_mailbox_id("a@x", "INBOX");
        let away = gmail_mailbox_id("a@x", "Label_7");
        assert_eq!(
            gmail_label_ids("a@x", [away.as_str(), inbox.as_str()], &["$flagged"]),
            Some(vec!["INBOX".into(), "Label_7".into(), "STARRED".into()])
        );
        assert_eq!(
            gmail_label_ids("a@x", [inbox.as_str()], &["$important"]),
            Some(vec!["IMPORTANT".into(), "INBOX".into()])
        );
        let by_name = mailbox_id("a@x", "Inbox");
        assert_eq!(gmail_label_ids("a@x", [by_name.as_str()], &[]), None);
        assert_eq!(gmail_label_ids("b@x", [inbox.as_str()], &[]), None);
    }

    #[test]
    fn splits_escaped_commas_in_a_takeout_header() {
        assert_eq!(
            split_gmail_labels("Inbox,Work\\, Urgent,Starred"),
            vec!["Inbox", "Work, Urgent", "Starred"]
        );
        assert!(split_gmail_labels("").is_empty());
    }
}
