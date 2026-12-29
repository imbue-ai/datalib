# `datalib_etl_web`: what a source that reaches a web service shares

A source that asks a web service for its data links this crate; one that
reads local files does not, so an edit here rebuilds only the sources
that do. Each module's header says what it is for. The main ones:

- `http.rs`: `latchkey_curl`, the one way a download sends a request,
  with the retries below. `playback.rs` answers it from a tape in tests.
- `latchkey.rs`: starting `latchkey` ([`latchkey.md`](/docs/dev/latchkey.md)).
- `owed.rs`, `coverage.rs`: what upstream listed less what the store
  holds, and which stretches of a range were looked at
  ([What is left to fetch](/docs/dev/data_architecture_ingestion.md#what-is-left-to-fetch-listed-minus-held)).
  `interrupt.rs` cuts a replayed download off, for
  [the test that one cut off anywhere resumes](/datalib/backend/etl/test_support/src/interrupt.rs).
- `dav/`, `google.rs`: what the CardDAV and CalDAV sources, and the
  Google ones, have in common.
- `remote_media.rs`: the files a record loads from elsewhere
  ([`etl/README.md`](../README.md#a-documents-remote-media)).

## A plain request

A request normally goes out as `latchkey curl`, which adds the
credential. **A URL that carries its own authority, or a file anyone may
read, goes out with `HttpRequest::plain` instead**: plain `curl`, no
latchkey, the same retries and playback. YoLink's signed CSV links,
Notion's signed file links, Discord's file links, Google Drive's image
and export links, a Google contact's photo, Slack's emoji images and
Perseus's texts are fetched this way.

Such a URL usually came from upstream, so it is not trusted, and curl is
told (`plain_curl_guards` and `request_args` in `http.rs`):

- **to read no `~/.curlrc`** (`-q`, which works only as the first
  argument);
- **to speak https and nothing else** (`--proto =https`, and the same
  for redirects, which it is not asked to follow);
- **the URL after `--url`**, so it cannot be read as an option, and with
  `--globoff`, so `[1-9]` or `{a,b}` in it is not many requests;
- **to stop at the request's `max_bytes`** (1 GiB unless set), since the
  body is read into memory whole.

A body past `max_bytes` is `HttpError::TooLarge`. It is not retried, and
it is not a failure: a source that fetches files records it as
`Outcome::Skipped(Reason::OverSizeLimit, …)`, a warning on the record.

Nothing here limits which host is asked. A source that knows where its
files live checks the link's host first, as Discord, Slack and the
Google sources do, and sends nothing to another. An image a record loads
from anyone's host goes through `datalib_remote_fetch` instead, which
reaches only public addresses.

A signed URL is a credential: print or store it only as a `ShownUrl`,
which leaves off the query, and the signed end of a YoLink path.

## Retries and giving up

`latchkey_curl` sorts each answer into three kinds.

1. **Sent again until the source gives up**: a 429, a 502 to 504, and a
   request that got no answer (a timeout, or any curl failure but the
   few that go the same every time: a malformed URL, a certificate it
   will not trust, a fault on this machine). It waits what `Retry-After`
   says, at most ten minutes, or backs off exponentially. So a laptop
   waking from sleep keeps going through its first seconds without DNS.
2. **Sent again at most twice more** (`Retryability::Unexpected`): a
   500, an unassigned 5xx (509, or 512 and above), and, with
   `json_api_retryability`, a 2xx whose body is not JSON. The waits are
   a few seconds, 30 in all. When the last send fails the same way the
   answer is handed back unchanged.
3. **Handed back as it came**: everything else, every 4xx and the 5xx
   HTTP defines as lasting (`LASTING_5XX`) included.

A provider whose service says more in the body passes a classifier of
its own to `latchkey_curl_classified`: Slack's HTTP-200
`error:"ratelimited"`, GitHub's rate-limit `403`, Linear's
`extensions.type: "internal error"`. Sending a request twice is safe
because every request a download sends only reads; its POSTs are queries.

**The source gives up** when its guard (`retry.rs`) has seen no answer
for too long or too many failures in a row (`download_params`: 30 minutes
and 50 unless set). Only an answer counts as progress. The request that
tripped it fails as itself, for its caller to report; the source's next
request stops the whole source (`StopFlag::give_up`), so every loop ends
at its next boundary with what it has sealed, and the step ends
`incomplete`, saying why. A provider needs no failure budget of its own
for an outage, only for failures this layer does not retry, such as a run
of 404s (YoLink's `CONSECUTIVE_FAILURE_BUDGET`).

**One request can fail by itself while its service is fine**: a file
whose link always breaks would hold the source until the guard gave up.
Such a request says so with `HttpRequest::attempts(n)`: after `n`
failures that are about it alone (no answer, or a 5xx with no
`Retry-After`) it is handed back, for its caller to record as that
record's. A rate limit uses up no attempts. Its failures still count
toward the source's streak, so in an outage the guard still takes its
full time. Set it only where the caller records the failure as one
record's (`Outcome::Failed`); a fetcher that turns any error into
`BatchError::Abort` would end the run on one bad record instead.
