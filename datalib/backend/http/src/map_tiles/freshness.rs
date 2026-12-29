//! What the cache decides about a tile, as functions over values: how
//! long a copy is current from the headers upstream sent (RFC 9111 §4.2,
//! which OpenStreetMap's tile policy asks a client to honour), whether it
//! may be kept at all, whether it may still be shown while upstream cannot
//! be reached, how long the browser may keep it, and which tiles go when
//! the cache is past its size.

use std::time::{Duration, Instant};

use datalib_remote_fetch::{CacheHeaders, Refusal};
use jiff::{SignedDuration, Timestamp};

/// How long a copy is current when upstream names no lifetime: the
/// policy's floor for a cache that cannot read the headers.
pub const UNSAID_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// The longest the browser keeps a tile before asking the server again.
pub const BROWSER_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
/// How stale a tile's `used_at_utc` may get before a read writes it
/// again. The order of eviction needs no finer grain, and a map that
/// draws fifty tiles then writes nothing.
pub const TOUCH_AFTER: Duration = Duration::from_secs(60 * 60);
/// A cache past its limit sheds down to this share of it, so that a full
/// cache does not evict on every tile it fetches.
const EVICT_TO_PERCENT: u64 = 90;
/// How long after upstream could not be reached the server answers from
/// what it keeps without asking again. Offline, every request would
/// otherwise wait out a connection timeout, two at a time.
pub const RETRY_UNREACHABLE_AFTER: Duration = Duration::from_secs(30);

/// Whether a fetched tile may be kept, and until when it is current.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// `no-store`: served once, never written.
    No,
    /// Current until then; after it, the copy is checked with upstream
    /// before it is served again.
    Until(Timestamp),
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Directives {
    no_store: bool,
    no_cache: bool,
    must_revalidate: bool,
    max_age: Option<u64>,
}

fn directives(cache_control: Option<&str>) -> Directives {
    let mut out = Directives::default();
    for part in cache_control.unwrap_or("").split(',') {
        let (name, value) = match part.split_once('=') {
            Some((n, v)) => (n, Some(v.trim().trim_matches('"'))),
            None => (part, None),
        };
        match name.trim().to_ascii_lowercase().as_str() {
            "no-store" => out.no_store = true,
            "no-cache" => out.no_cache = true,
            "must-revalidate" => out.must_revalidate = true,
            // RFC 9111 §4.2.1: an invalid max-age makes the response stale.
            "max-age" => out.max_age = Some(value.and_then(|v| v.parse().ok()).unwrap_or(0)),
            _ => {}
        }
    }
    out
}

/// RFC 9111's freshness lifetime less the response's age, from when it
/// was received. `max-age` wins over `Expires`; an `Expires` that does not
/// parse is already past; with neither, [`UNSAID_LIFETIME`].
pub fn keep(headers: &CacheHeaders, received: Timestamp) -> Keep {
    let d = directives(headers.cache_control.as_deref());
    if d.no_store {
        return Keep::No;
    }
    if d.no_cache {
        return Keep::Until(received);
    }
    let lifetime = match (d.max_age, headers.expires.as_deref()) {
        (Some(secs), _) => SignedDuration::from_secs(secs.min(i64::MAX as u64) as i64),
        (None, Some(expires)) => {
            let date = headers
                .date
                .as_deref()
                .and_then(datalib_time::parse_http_date)
                .unwrap_or(received);
            datalib_time::parse_http_date(expires)
                .map(|e| e.duration_since(date))
                .unwrap_or(SignedDuration::ZERO)
        }
        (None, None) => SignedDuration::try_from(UNSAID_LIFETIME).expect("a week fits"),
    };
    let age = headers
        .age
        .as_deref()
        .and_then(|a| a.trim().parse::<i64>().ok())
        .map_or(SignedDuration::ZERO, SignedDuration::from_secs);
    let left = lifetime.saturating_sub(age).max(SignedDuration::ZERO);
    Keep::Until(received.checked_add(left).unwrap_or(Timestamp::MAX))
}

pub fn is_current(stale_at: Timestamp, now: Timestamp) -> bool {
    now < stale_at
}

/// Whether a copy that is no longer current may be shown while upstream
/// cannot be reached (RFC 9111 §4.2.4): not when it was served with
/// `no-cache` or `must-revalidate`. OpenStreetMap's policy forbids fetching
/// tiles ahead for offline use; showing one already fetched sends it
/// nothing.
pub fn may_serve_stale(cache_control: Option<&str>) -> bool {
    let d = directives(cache_control);
    !(d.no_cache || d.must_revalidate)
}

/// Whether a refusal means the tile server could not be reached or could
/// not answer just now, rather than that it answered and said no. A
/// private address or a page that is not a tile is a network's login
/// page standing in the way.
pub fn is_unreachable(refusal: &Refusal) -> bool {
    match refusal {
        Refusal::Transport(_)
        | Refusal::Unresolvable(_)
        | Refusal::PrivateAddress(_)
        | Refusal::NotMedia(_) => true,
        Refusal::UpstreamStatus(status) => *status == 429 || (500..600).contains(status),
        _ => false,
    }
}

/// Whether to ask upstream at `now`, when it could last not be reached at
/// `unreachable_at`.
pub fn worth_asking(unreachable_at: Option<Instant>, now: Instant) -> bool {
    unreachable_at.is_none_or(|at| now.duration_since(at) >= RETRY_UNREACHABLE_AFTER)
}

/// How long the browser may keep the tile: what is left of its freshness,
/// at most [`BROWSER_MAX_AGE`].
pub fn browser_max_age(stale_at: Timestamp, now: Timestamp) -> u64 {
    let left = stale_at.duration_since(now).as_secs().max(0) as u64;
    left.min(BROWSER_MAX_AGE.as_secs())
}

/// Whether serving a tile last used at `used_at` should write `now` over it.
pub fn needs_touch(used_at: Timestamp, now: Timestamp) -> bool {
    now.duration_since(used_at) >= SignedDuration::try_from(TOUCH_AFTER).expect("an hour fits")
}

/// The tiles to delete, from `oldest_first` (each tile's key and size,
/// least recently used first), so that `held` bytes fit under `limit`:
/// none while they fit, else enough to come down to
/// [`EVICT_TO_PERCENT`] of it.
pub fn evictions(oldest_first: &[(i64, u64)], held: u64, limit: u64) -> Vec<i64> {
    if held <= limit {
        return Vec::new();
    }
    let target = (u128::from(limit) * u128::from(EVICT_TO_PERCENT) / 100) as u64;
    let mut left = held;
    oldest_first
        .iter()
        .take_while(|(_, size)| {
            let go = left > target;
            left = left.saturating_sub(*size);
            go
        })
        .map(|(key, _)| *key)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECEIVED: &str = "2026-12-16T10:00:00Z";

    fn at(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn headers(cache_control: Option<&str>, expires: Option<&str>) -> CacheHeaders {
        CacheHeaders {
            cache_control: cache_control.map(str::to_string),
            expires: expires.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn max_age_wins_over_expires_and_age_is_taken_off() {
        let h = CacheHeaders {
            age: Some("600".into()),
            ..headers(
                Some("public, max-age=3600"),
                Some("Thu, 17 Dec 2026 10:00:00 GMT"),
            )
        };
        assert_eq!(
            keep(&h, at(RECEIVED)),
            Keep::Until(at("2026-12-16T10:50:00Z"))
        );
    }

    #[test]
    fn expires_counts_from_upstreams_date_not_this_clock() {
        let h = CacheHeaders {
            date: Some("Wed, 16 Dec 2026 09:00:00 GMT".into()),
            ..headers(None, Some("Wed, 16 Dec 2026 12:00:00 GMT"))
        };
        // Three hours from when upstream sent it, however late it arrived.
        assert_eq!(
            keep(&h, at(RECEIVED)),
            Keep::Until(at("2026-12-16T13:00:00Z"))
        );
    }

    #[test]
    fn what_cannot_be_read_is_stale_and_silence_is_a_week() {
        let now = at(RECEIVED);
        assert_eq!(keep(&headers(None, Some("0")), now), Keep::Until(now));
        assert_eq!(
            keep(&headers(Some("max-age=soon"), None), now),
            Keep::Until(now)
        );
        assert_eq!(
            keep(&headers(None, None), now),
            Keep::Until(at("2026-12-23T10:00:00Z"))
        );
        assert_eq!(
            keep(&headers(Some("private"), None), now),
            Keep::Until(at("2026-12-23T10:00:00Z"))
        );
    }

    #[test]
    fn no_store_is_not_kept_and_no_cache_is_checked_every_time() {
        let now = at(RECEIVED);
        assert_eq!(keep(&headers(Some("No-Store"), None), now), Keep::No);
        assert_eq!(
            keep(&headers(Some("no-cache, max-age=3600"), None), now),
            Keep::Until(now)
        );
    }

    #[test]
    fn a_lifetime_past_the_calendar_saturates() {
        assert_eq!(
            keep(&headers(Some("max-age=99999999999999"), None), at(RECEIVED)),
            Keep::Until(Timestamp::MAX)
        );
    }

    #[test]
    fn the_browser_keeps_what_is_left_up_to_a_day() {
        let now = at(RECEIVED);
        assert_eq!(browser_max_age(at("2026-12-16T10:10:00Z"), now), 600);
        assert_eq!(browser_max_age(at("2026-12-30T10:00:00Z"), now), 86400);
        assert_eq!(browser_max_age(at("2026-12-16T09:00:00Z"), now), 0);
        assert!(is_current(at("2026-12-16T10:00:01Z"), now));
        assert!(!is_current(now, now));
    }

    #[test]
    fn a_stale_copy_may_be_shown_unless_its_headers_forbid_it() {
        assert!(may_serve_stale(None));
        assert!(may_serve_stale(Some("max-age=86400, public")));
        assert!(!may_serve_stale(Some("max-age=60, Must-Revalidate")));
        assert!(!may_serve_stale(Some("no-cache")));
    }

    #[test]
    fn only_a_failure_to_reach_the_tile_server_counts_as_unreachable() {
        for r in [
            Refusal::Transport("timed out".into()),
            Refusal::Unresolvable("tile.openstreetmap.org".into()),
            Refusal::PrivateAddress("10.0.0.1".parse().unwrap()),
            Refusal::UpstreamStatus(503),
            Refusal::UpstreamStatus(429),
            Refusal::NotMedia("text/html".into()),
        ] {
            assert!(is_unreachable(&r), "{r}");
        }
        for r in [
            Refusal::UpstreamStatus(403),
            Refusal::UpstreamStatus(404),
            Refusal::TooLarge,
        ] {
            assert!(!is_unreachable(&r), "{r}");
        }
    }

    #[test]
    fn upstream_is_asked_again_thirty_seconds_after_it_failed() {
        let failed = Instant::now();
        assert!(worth_asking(None, failed));
        assert!(!worth_asking(
            Some(failed),
            failed + Duration::from_secs(29)
        ));
        assert!(worth_asking(Some(failed), failed + RETRY_UNREACHABLE_AFTER));
    }

    #[test]
    fn a_read_writes_its_use_at_most_hourly() {
        let now = at(RECEIVED);
        assert!(!needs_touch(at("2026-12-16T09:30:00Z"), now));
        assert!(needs_touch(at("2026-12-16T09:00:00Z"), now));
    }

    #[test]
    fn eviction_takes_the_oldest_until_under_ninety_percent() {
        let tiles = [(1, 30), (2, 30), (3, 30), (4, 30)];
        assert!(evictions(&tiles, 120, 120).is_empty());
        // 120 held, limit 100: down to 90 takes one tile.
        assert_eq!(evictions(&tiles, 120, 100), vec![1]);
        // 120 held, limit 50: down to 45 takes three.
        assert_eq!(evictions(&tiles, 120, 50), vec![1, 2, 3]);
        // A limit nothing fits under takes everything there is.
        assert_eq!(evictions(&tiles, 120, 0), vec![1, 2, 3, 4]);
    }
}
