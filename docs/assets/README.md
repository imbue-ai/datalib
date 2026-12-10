# docs/assets

Images the docs use and the app does not. The README's source grid
takes its icons from `datalib/ui/src/assets/`, the same files the app
shows, and each of those serves both themes itself
(`datalib/ui/src/assets/README.md`). What lives here is only what the
app has no icon for:

- `google_voice.png`: the product mark gstatic.com serves for
  voice.google.com. Google Voice is read only from the one
  `google_takeout` source, which the app shows as one entry, so the app
  has no icon of its own for it.
- `mission.svg`: the mission statement at the top of the README, drawn
  as an edited page. It is an image because GitHub's markdown can set
  neither a font nor a colour. The README shows `mission-light.png` and
  `mission-dark.png`, not the SVG: the SVG names macOS fonts, and a
  phone without them draws it with the wrong letters and spacing. After
  editing the SVG, run `scripts/render_mission.sh` on a Mac to remake
  both PNGs.

Never a copy of an app icon: `scripts/lint_repo.py` (check 13) refuses a
file here that shares a name with one there.
