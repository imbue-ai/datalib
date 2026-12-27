#!/usr/bin/env bash
# Assembles the landing page into a folder: this directory's pages, plus the
# images they share with the app and the README. Fails when a page names an
# image or a file in this repo that is not there.
#
#   site/build.sh /tmp/datalib-site && open /tmp/datalib-site/index.html
set -euo pipefail

out="${1:?usage: site/build.sh <output folder>}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(dirname "$here")"
pages=("$here/index.html" "$here/try/index.html")

mkdir -p "$out/icons" "$out/try"
cp "$here/index.html" "$here/style.css" "$here"/images/* "$repo"/docs/assets/mission-light.png "$out/"
cp "$here/try/index.html" "$out/try/"

for icon in $(grep -ohE 'icons/[a-z_]+\.(svg|png)' "${pages[@]}" | sort -u); do
  cp "$repo/datalib/ui/src/assets/${icon#icons/}" "$out/icons/"
done

missing=0
for path in $(grep -ohE 'https://github\.com/imbue-ai/datalib/(blob|tree)/main/[^"#]+' "${pages[@]}" |
  sed -E 's#.*/(blob|tree)/main/##' | sort -u); do
  [[ -e "$repo/$path" ]] || { echo "error: a page links to $path, which is not in the repo" >&2; missing=1; }
done
for page in "${pages[@]}"; do
  dir="$out${page#"$here"}"
  dir="$(dirname "$dir")"
  for file in $(grep -oE '(src|srcset|href)="(\.\./)?[a-z0-9_/-]+\.(png|svg|jpg|webp|css|js)"' "$page" |
    sed -E 's/^[a-z]+="//; s/"$//' | sort -u); do
    [[ -e "$dir/$file" ]] || { echo "error: ${page#"$here"/} shows $file, which the build did not write" >&2; missing=1; }
  done
done
# try/ is checked, but published only once it links to the demo, which is
# not served anywhere yet (docs/dev/plans/read_only_library.md, step 3).
if grep -q 'DEMO_URL' "$here/try/index.html"; then
  echo "note: try/ is not published: try/index.html still links to DEMO_URL" >&2
  rm -r "$out/try"
fi
exit "$missing"
