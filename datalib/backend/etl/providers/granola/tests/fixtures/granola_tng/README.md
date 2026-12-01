# Picard's Granola

What Granola's MCP server answers Picard's account, which
`datalib-step synthesize granola` (`src/synthesize.rs`) turns into
playback tapes. The shapes are the ones a real account was answered on
2026-12-01 (`../../../INGEST.md`); the content is made up.

| file | what it is |
|---|---|
| `account.json` | `get_account_info`'s answer |
| `meetings/<id>.xml` | each meeting's `<meeting>` element, as `get_meetings` answers it; the listing is made from these |
| `transcripts/<id>/<offset>.json` | each page `get_meeting_transcript` answers, by the offset it is asked from |
| `listing.json` | `to_dates`: the run starts the listing is asked up to, one tape each |

The listing asks for every meeting up to the run's start, so a tape
answers one start only. `to_dates` names the starts the corpus syncs
at: the pipeline's pinned now, and the two later runs of
`//tests/fixtures:ingested_tng_test`.

The four meetings, newest first:

- `not_1701briefing01`, the Dyson sphere briefing: a transcript of two
  pages, the second starting inside a turn.
- `not_1701engineer01`, an engineering meeting whose transcript Granola
  has deleted (`transcript_unavailable`).
- `not_1701readyroom1`, a ready-room talk with typed notes and no
  transcript.
- `not_1701tenforward`, poker night in Ten Forward, organized by Riker:
  one page, its voices labelled `Speaker A` and `Speaker B`.
