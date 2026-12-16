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
  its footer, and its `Content-Security-Policy` holds it to that.
- **Every claim has a source.** A statement about an outage links to the
  provider's own report, and says no more about the cause than it does.
  Microsoft 365's reports need an admin's sign-in, so that one links to
  Microsoft's public post and to a summary of the report, for its times. A
  prediction names who made it.
- **The New Year's parts are marked** with a `New year 2027` comment: the
  strip at the top and the checklist under "Get it". Delete both once
  January is over.

`images/search*.webp` are the app, in its light and dark themes, searching
the *Pride and Prejudice* sample library
([`examples/pride_and_prejudice`](../examples/pride_and_prejudice/README.md))
for "Darcy". Retake them from that library, never from a real one.
`images/mission-night.png` is `docs/assets/mission.svg` in this page's dark
colours, drawn on a Mac for the same reason that file's PNGs are.
`images/card.png` is what a chat app shows beside a link to the page.
