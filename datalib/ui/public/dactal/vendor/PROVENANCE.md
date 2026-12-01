# Vendored DACTAL

Source: https://dactal.org (`dactal.js`, `dactal_utils.js`), fetched
2026-06-18. The site's third script, `dactal_storage_indexeddb.js`, is
not vendored: the page runs sandboxed, where IndexedDB does not exist,
and `main.js` supplies an in-memory store in its place.

These are pinned copies with two changes. To update, re-fetch from
dactal.org, diff, and make both again:

1. In `dactal.js`, inline math calls `dactalCalc` (`../calc.js`) where
   upstream calls `eval`, because a query can arrive in a link. Without it
   the page's CSP refuses the `eval` and math shows as text.
2. In `dactal_utils.js`, `h()` escapes every `&`. Upstream passes the
   pattern `'&(?![a-zA-Z]+\;)'` to `replaceAll` as a string, which matches
   only that literal text, so no `&` is escaped and a value holding
   `&lt;b&gt;` shows as `<b>`. `tests/dactal_escape.test.ts` checks it.

The files are dependency-free browser scripts with no build step.

## License

DACTAL is Imbue's own work. The files carry no header and dactal.org
states no license; Imbue licenses these copies under this repository's
MIT license (`LICENSE` at the root), the same as everything else here.
