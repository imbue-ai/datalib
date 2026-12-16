#!/usr/bin/env bash
# Assembles the landing page into a folder: this directory's page, plus the
# images it shares with the app and the README. Fails when the page names an
# image or a file in this repo that is not there.
#
#   site/build.sh /tmp/datalib-site && open /tmp/datalib-site/index.html
set -euo pipefail

out="${1:?usage: site/build.sh <output folder>}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(dirname "$here")"
page="$here/index.html"

mkdir -p "$out/icons"
cp "$page" "$here/style.css" "$here"/images/* "$repo"/docs/assets/mission-{light,dark}.png "$out/"

for icon in $(grep -oE 'icons/[a-z_]+\.(svg|png)' "$page" | sort -u); do
  cp "$repo/datalib/ui/src/assets/${icon#icons/}" "$out/icons/"
done

missing=0
for path in $(grep -oE 'https://github\.com/imbue-ai/datalib/(blob|tree)/main/[^"#]+' "$page" |
  sed -E 's#.*/(blob|tree)/main/##' | sort -u); do
  [[ -e "$repo/$path" ]] || { echo "error: the page links to $path, which is not in the repo" >&2; missing=1; }
done
for image in $(grep -oE '(src|srcset|href)="[a-z0-9_/-]+\.(png|svg|jpg|webp|css)"' "$page" |
  sed -E 's/^[a-z]+="//; s/"$//' | sort -u); do
  [[ -e "$out/$image" ]] || { echo "error: the page shows $image, which the build did not write" >&2; missing=1; }
done
exit "$missing"
