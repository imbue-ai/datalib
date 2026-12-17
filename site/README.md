# The landing page

One static page, https://imbue-ai.github.io/datalib/, for someone who has
never heard of Datalib. `index.html` and `style.css` are the whole of it.

```sh
site/build.sh /tmp/datalib-site && open /tmp/datalib-site/index.html
```

`build.sh` copies in the source icons from `datalib/ui/src/assets/` and the
mission picture from `docs/assets/`, so neither has a second copy here. It
fails when the page links to a file in this repo that is gone.
`.github/workflows/pages.yml` runs it on a PR and publishes the result from
`main`.

- **The README is the source for what Datalib does.** The page says less of
  it, in shorter words, and links there. When a claim in the README's "What
  it's for" or "Get started" changes, change it here too.
- **It looks like [Studio's page](https://imbue.com/product/studio)**: that
  page's colours, rounded cards, melting header and Imbue wordmark. Imbue's
  typefaces are licensed to imbue.com and this repo is public, so the font
  stacks in `style.css` are the fallbacks that page names. Studio's page has
  no dark theme; this one does, and follows the visitor's system setting.
- **No scripts, and nothing loaded from another site.** The page says so in
  its footer, and its `Content-Security-Policy` holds it to that. The demo's
  page, `try/`, is the one exception (below).
- **Every claim has a source.** A statement about an outage links to the
  provider's own report, and says no more about the cause than it does.
  Microsoft 365's reports need an admin's sign-in, so that one links to
  Microsoft's public post and to a summary of the report, for its times. A
  prediction names who made it.
- **The New Year's parts are marked** with a `New year 2027` comment: the
  strip at the top and the checklist under "Get it". Delete both once
  January is over.

## The demo's page, `try/`

`try/index.html` is where a person starts the demo: the *Pride and
Prejudice* library served read-only
([`read_only_library.md`](../docs/dev/plans/read_only_library.md)). It is
the one page here that runs a script, `try/consent.js`, which counts visits
the way imbue.com does:

- **Imbue's Google Tag Manager container** (`GTM-W6KPP2NL`), loaded with
  Google's consent mode set to deny every kind of storage until the
  visitor presses "Accept all" in the banner. The choice is kept in
  `localStorage` under `consent`, as imbue.com keeps it, and "Manage privacy
  choices" in the footer shows the banner again. Google Analytics still
  sends a page view without cookies before a choice is made.
- **Its `Content-Security-Policy` lets the page reach Tag Manager and Google
  Analytics, and nothing else.** The container also loads Reddit's, X's and
  LinkedIn's ad pixels and Google Ads' conversion calls, before any choice
  (seen on imbue.com too). The policy refuses them, and the footer says the
  page loads no other tracker, so keep it that way.
- **The build fails while the page still links to `DEMO_URL`**: put the
  demo's address there once it is served, since a merge to `main` publishes
  the page.

The main page does not link to `try/` until the demo is served. The demo
itself, the app, runs no tracking.

## The pictures of the app

The first screen shows four pictures of the app, one at a time, with
the *Pride and Prejudice* sample library
([`examples/pride_and_prejudice`](../examples/pride_and_prejudice/README.md))
open:

1. `images/search*.webp`: a search for "Darcy".
2. `images/chat*.webp`: a search for "Netherfield Park", its first
   result open in the reader: the family's WhatsApp chat, with a photo.
3. `images/meaning*.webp`: a search for "emotionally intense moments with
   Darcy", scrolled to its first three photographs.
4. `images/map*.webp`: the "Darcy" search with its map beside it.

On a desktop, the sidebar's tree is open a little differently in each,
to show how the library is filed. Each picture comes four ways:
`<name>.webp` for a desktop, `-phone` for a screen 640px wide or less,
and `-dark` for the dark theme. Four radio buttons pick the picture, in
CSS alone, as the page runs no script.

One command retakes all sixteen from the current UI and writes them over
the old ones:

```sh
bazelisk run //site:screenshots
```

It builds the library and the shipped binaries, unzips the library to a
temporary folder, serves it, takes each picture in Chromium with
Playwright (`screenshots.cjs`) and converts it with `cwebp -q 80`. It
needs the network, for Playwright's Chromium and the map's OpenStreetMap
tiles, and `node` and `cwebp` on PATH (`brew install webp`). What each
picture shows, which branches of the tree it opens and how it is framed
is the list at the top of `screenshots.cjs`. After retaking them, look
at each one, and check that the `alt` text and captions in `index.html`
still say what they show.
Take them from that library, never from a real one.

## The other images

`images/mission-night.png` is `docs/assets/mission.svg` in this page's dark
colours, drawn on a Mac for the same reason that file's PNGs are.
`images/card.png` is what a chat app shows beside a link to the page.
