# Icons

One file per icon. The file's name without its extension is the token
the catalogs name (`icon: "gmail"` in `config/catalog.ts`,
`Some("gmail")` in `backend/columns/src/source_catalog.rs`), and
`config/icons.ts` picks every file here up by that name. The repo
README's source grid uses these same files by path.

**One file serves both themes, in one set of colours.** A mark that
would vanish on one background — a solid black one on the dark theme —
gets a white part the way the brand's own logo has one: `notion.svg`
fills its cube white, `github.svg` sits on a white disc. Don't flip the
fill under `prefers-color-scheme`: the desktop app's WKWebView draws an
`<img>` SVG with its light rule when the window opens in dark mode, and
only picks the dark one up after the appearance changes. Don't keep a
`_dark` copy anywhere either. `scripts/lint_repo.py` (check 13) refuses
an SVG that names `prefers-color-scheme`, and measures every SVG against
the light and dark backgrounds.

## Where each mark comes from

- **A brand whose mark is several colours keeps them all**, so the eye
  finds it by the colours it already knows. These are
  [SVG Logos](https://github.com/gilbarbara/logos) (CC0), taken from
  commit `dafdf2df`:
  - `gmail.svg`, `google_calendar.svg` and `google_drive.svg`: the
    current (2020) product icons, `google-*-2020.svg` there;
  - `google.svg`: the four-colour G, `google-icon.svg` there. It marks
    a `google:` handle, a Google account seen from any Google product;
  - `gitlab.svg`: `gitlab-icon.svg`.

  `slack.svg` is Simple Icons' shape with each part filled in Slack's
  four colours. `lightroom.svg` stays Simple Icons' LrC: the SVG Logos
  mark is the cloud Lightroom's, and its navy square all but vanishes on
  the dark theme.
- **Every other brand mark** is [Simple Icons](https://simpleicons.org)
  (CC0) in the brand's colour, except:
  - `airvisual.svg`: IQAir publishes no vector mark. This redraws the
    favicon dashboard.iqair.com serves, a white cross on red, from its
    48px bitmap.
  - `beeper.png`: Beeper publishes no vector mark. This is beeper.com's
    own favicon.
  - `fastmail.svg`: not on Simple Icons. This is the vector favicon
    fastmail.com serves.
  - `garmin.svg`: the Simple Icons mark is Garmin's black wordmark,
    unreadable at 18px. This is the delta from it on its own, in Garmin
    blue.
  - `google_chat.svg`: on neither set. This is the product icon Google
    serves (`productlogos/chat_2020q4/v8/192px.svg` on fonts.gstatic.com),
    cropped to a square around the mark.
  - `google_contacts.svg`: on neither set. This is the product icon Google
    serves (`productlogos/contacts_2022/v2/192px.svg` on fonts.gstatic.com),
    cropped to a square around the mark.
  - `yolink.png`: YoLink publishes no vector mark. This is the circle
    logo shop.yosmart.com serves as its favicon.
- **A brand's own calendar or contacts** is the generic glyph below in
  the brand's colours: `fastmail_calendar.svg` and
  `fastmail_contacts.svg` take Fastmail's blue and yellow from
  `fastmail.svg`, so they sit beside Fastmail but read as what they hold.
- **Generic glyphs** (`baby_connect`, `calendar`, `contacts`, `file_inventory`,
  `gpx`, `granola`, `markdown`, `media`, `pdf`, `perseus`, `search`, `system`) are
  [Material Design Icons](https://pictogrammers.com/library/mdi/)
  (Apache-2.0) in a mid grey that reads on both themes. Baby Connect publishes no mark (`baby_connect` is
  MDI's `baby-bottle-outline`), Granola is on neither set (`granola` is
  MDI's `note-text-outline`), and the rest are not products (`markdown` is
  MDI's `language-markdown`). `search` marks the
  unified grid and search index group, and `system` the System group.
- **Our own:**
  - `apple_photos.svg`: Apple publishes no vector app icons. This is eight
    petals drawn here in the Photos app's colours, each see-through so
    two show where they overlap.
  - `claude_code.svg` and `codex.svg`: a terminal glyph in Claude's
    colour and in OpenAI's, so a list that shows Claude Code beside Claude,
    or Codex beside ChatGPT, tells them apart.
  - `diff.svg`: a diff group's mark, the three outcomes a diff sorts rows
    into.

Nobody wrote down where `email.svg` and `sms.svg` came from.
