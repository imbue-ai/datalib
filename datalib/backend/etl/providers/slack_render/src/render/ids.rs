//! Slack entity ids, and the `ts` parsing they share with the render.

use datalib_id::{composite_key, IdNamespace, Identity, Minter};
use datalib_time::{IsoOffsetTimestamp, RecordStampPrecision};

pub const ID_NAMESPACE: IdNamespace = IdNamespace::Slack;
pub const STAMP_PRECISION: RecordStampPrecision = RecordStampPrecision::Seconds;

pub const KIND_WORKSPACE: &str = "workspace";
pub const KIND_DMS: &str = "dms";
pub const KIND_CHANNEL: &str = "channel";
pub const KIND_THREAD: &str = "thread";
pub const KIND_MESSAGE: &str = "message";
pub const KIND_REACTION: &str = "reaction";
pub const KIND_PEOPLE: &str = "people";
pub const KIND_USER: &str = "user";

/// A `ts` as microseconds since the epoch, so two of them order exactly.
pub fn ts_micros(ts: &str) -> Option<i64> {
    let (secs, frac) = ts.split_once('.').unwrap_or((ts, ""));
    let secs: i64 = secs.parse().ok()?;
    let micros: i64 = format!("{frac:0<6}").get(..6)?.parse().ok()?;
    secs.checked_mul(1_000_000)?.checked_add(micros)
}

/// Two `ts`es in time order, as a decimal; `None` when either will not
/// parse. The order `datalib_etl_chat_common::unread::is_unread` asks for.
pub fn ts_order(a: &str, b: &str) -> Option<std::cmp::Ordering> {
    Some(ts_micros(a)?.cmp(&ts_micros(b)?))
}

/// Parse a Slack `ts` — unix seconds with a fractional part, always UTC
/// (`"1728499573.123456"`) — into an offsetted instant. `None` on a
/// shape we do not recognize; the message's caller records that.
pub fn parse_slack_ts(ts: &str) -> Option<IsoOffsetTimestamp> {
    let (secs_str, frac_str) = ts.split_once('.').unwrap_or((ts, ""));
    let secs: i64 = secs_str.parse().ok()?;
    let micros: i64 = if frac_str.is_empty() {
        0
    } else {
        let mut frac = frac_str.to_string();
        if frac.len() < 6 {
            frac.push_str(&"0".repeat(6 - frac.len()));
        } else {
            frac.truncate(6);
        }
        frac.parse().ok()?
    };
    let base = IsoOffsetTimestamp::from_unix_millis(secs.checked_mul(1000)?)?;
    Some(base.bump_micros(micros))
}

pub fn ts_to_iso(ts: &str) -> Option<String> {
    parse_slack_ts(ts).map(|t| t.to_rfc3339_micros())
}

pub fn ts_to_ms(ts: &str) -> Option<i64> {
    parse_slack_ts(ts).map(|t| t.to_unix_millis())
}

/// A message's `ts` is its time as well as its key, so the stamp in a
/// message's or reaction's id comes from the `ts` in its key; nothing
/// else has to agree with it. A thread's id carries none: its row's
/// stamp is derived from its items.
const IDS: Minter = Minter::new(ID_NAMESPACE, STAMP_PRECISION);

pub fn workspace(source_id: &str, team_id: &str) -> Identity {
    IDS.mint_in(
        source_id,
        team_id,
        KIND_WORKSPACE,
        team_id.to_string(),
        None,
    )
}

/// The node every DM and group DM of a workspace sits under. Slack has no
/// record for it, so it is keyed on the workspace.
pub fn dms(source_id: &str, team_id: &str) -> Identity {
    IDS.mint_in(source_id, team_id, KIND_DMS, team_id.to_string(), None)
}

/// The place a workspace's people are filed under. Slack has no record
/// for it, so it is keyed on the workspace.
pub fn people(source_id: &str, team_id: &str) -> Identity {
    IDS.mint_in(source_id, team_id, KIND_PEOPLE, team_id.to_string(), None)
}

/// A person's card, by the key it records: their `slack:` handle.
pub fn user(source_id: &str, team_id: &str, handle: &str) -> Identity {
    IDS.mint_in(source_id, team_id, KIND_USER, handle.to_string(), None)
}

pub fn channel(source_id: &str, team_id: &str, channel_id: &str) -> Identity {
    IDS.mint_in(
        source_id,
        team_id,
        KIND_CHANNEL,
        channel_id.to_string(),
        None,
    )
}

pub fn thread(source_id: &str, team_id: &str, channel_id: &str, thread_ts: &str) -> Identity {
    IDS.mint_in(
        source_id,
        team_id,
        KIND_THREAD,
        composite_key(&[channel_id, thread_ts]),
        None,
    )
}

pub fn message(source_id: &str, team_id: &str, channel_id: &str, ts: &str) -> Identity {
    IDS.mint_in(
        source_id,
        team_id,
        KIND_MESSAGE,
        composite_key(&[channel_id, ts]),
        ts_to_ms(ts),
    )
}

pub fn reaction(
    source_id: &str,
    team_id: &str,
    channel_id: &str,
    ts: &str,
    name: &str,
    user: &str,
) -> Identity {
    IDS.mint_in(
        source_id,
        team_id,
        KIND_REACTION,
        composite_key(&[channel_id, ts, name, user]),
        ts_to_ms(ts),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_id::{entity_id_str, stamp_of};

    /// The collision the *documented* recipe had: a thread root's
    /// `thread_ts` equals its own `ts`, so a recipe without a
    /// thread/message discriminator gives one id for two entities.
    #[test]
    fn a_thread_root_and_its_own_message_differ() {
        let ts = "1700000000.000100";
        assert_ne!(
            thread("src", "T1", "C1", ts).uuid,
            message("src", "T1", "C1", ts).uuid,
            "thread root and its message must not share an id"
        );
    }

    #[test]
    fn workspaces_are_separated() {
        // `channel_id` is unique per workspace, not globally.
        assert_ne!(
            message("src", "T_A", "C1", "1.1").uuid,
            message("src", "T_B", "C1", "1.1").uuid,
        );
    }

    #[test]
    fn natural_key_regenerates_the_uuid() {
        for (team, got) in [
            ("T1", workspace("src", "T1")),
            ("T1", dms("src", "T1")),
            ("T1", people("src", "T1")),
            ("T1", user("src", "T1", "slack:T1/U1")),
            ("T1", channel("src", "T1", "C1")),
            ("T1", thread("src", "T1", "C1", "1.1")),
            ("T1", message("src", "T1", "C1", "1.1")),
            ("T1", reaction("src", "T1", "C1", "1.1", "wave", "U1")),
        ] {
            assert_eq!(
                got.uuid,
                entity_id_str(
                    ID_NAMESPACE,
                    "src",
                    Some(team),
                    got.entity_kind,
                    &got.natural_key,
                    got.at,
                ),
            );
        }
    }

    /// The stamp is the `ts` in the key, to the second — what the
    /// row's `created_at` stores — and a thread carries none.
    #[test]
    fn the_stamp_is_the_ts_in_the_key() {
        let ts = "1700000000.123456";
        assert_eq!(
            stamp_of(&message("src", "T1", "C1", ts).uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(
            stamp_of(&reaction("src", "T1", "C1", ts, "wave", "").uuid),
            Some(1_700_000_000_000)
        );
        assert_eq!(stamp_of(&thread("src", "T1", "C1", ts).uuid), None);
        assert_eq!(stamp_of(&message("src", "T1", "C1", "not-a-ts").uuid), None);
    }

    /// A reaction's per-user row and the aggregate row (empty `user`)
    /// are distinct, and two emoji on one message are distinct.
    #[test]
    fn reactions_separate_by_user_and_emoji() {
        assert_ne!(
            reaction("src", "T1", "C1", "1.1", "wave", "U1").uuid,
            reaction("src", "T1", "C1", "1.1", "wave", "").uuid,
        );
        assert_ne!(
            reaction("src", "T1", "C1", "1.1", "wave", "U1").uuid,
            reaction("src", "T1", "C1", "1.1", "tada", "U1").uuid,
        );
    }
}
