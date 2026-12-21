#!/usr/bin/env bash
# Prints flyer.html to two A4 PDFs, one for each picture of the app. Run it
# on a Mac: the headline's typeface, Superclarendon, comes with macOS.
#
#   site/flyer/build.sh ~/Desktop
set -euo pipefail

out="$(cd "${1:?usage: site/flyer/build.sh <output folder>}" && pwd)"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
chrome="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"

[[ -x "$chrome" ]] || { echo "error: this needs Google Chrome, at $chrome" >&2; exit 1; }
wordmark="$(grep '<symbol id="imbue"' "$here/../index.html")" ||
  { echo 'error: site/index.html has no <symbol id="imbue">' >&2; exit 1; }

scratch="$(mktemp -d)"
# The page has to sit beside flyer.html for its relative links to work.
page="$here/.printing.html"
trap 'rm -rf "$scratch" "$page"' EXIT

for picture in chat search; do
  html="$(<"$here/flyer.html")"
  html="${html/<!-- imbue wordmark -->/"$wordmark"}"
  html="${html/<body class=\"chat\">/<body class=\"$picture\">}"
  printf '%s\n' "$html" >"$page"

  pdf="$out/datalib-flyer-a4-$picture.pdf"
  "$chrome" --headless=new --disable-gpu --user-data-dir="$scratch/chrome" \
    --allow-file-access-from-files --no-pdf-header-footer \
    --print-to-pdf="$scratch/$picture.pdf" "file://$page" 2>"$scratch/log" ||
    { cat "$scratch/log" >&2; exit 1; }
  [[ -s "$scratch/$picture.pdf" ]] || { cat "$scratch/log" >&2; exit 1; }
  mv "$scratch/$picture.pdf" "$pdf"
  echo "$pdf"
done
