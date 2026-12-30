#!/usr/bin/env bash
# Stages what the Windows app bundles, in place of `tauri.conf.json`'s
# `beforeBuildCommand`, which `tauri.windows.conf.json` removes: Bazel
# does not build on Windows, so the binaries come from the Linux
# cross-build (`//datalib/backend:bin` under `--config=windows-x86_64`)
# and the notices from `scripts/third_party_notices.sh` on that host
# (docs/dev/windows.md). windows.yml runs it before `tauri build`.
#
#   datalib/tauri/stage-windows.sh <bin dir> <licenses dir>

set -euo pipefail

if [[ $# -ne 2 ]]; then
    echo "usage: $0 <bin dir> <licenses dir>" >&2
    exit 2
fi
script_dir="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
mkdir -p "$script_dir/binaries"
for b in datalib-http datalib-pipeline datalib-step datalib-applet datalib-migrate-config datalib-doltlite \
    datalib-sandbox-exec latchkey-curl-router curl-impersonate; do
    cp -f "$1/$b.exe" "$script_dir/binaries/$b.exe"
done
cp -f "$1/git-hash" "$script_dir/binaries/git-hash"
rm -rf "$script_dir/licenses"
cp -R "$2" "$script_dir/licenses"
mkdir -p "$script_dir/licenses/fluentui-emoji"
cp "$script_dir/app-icon/LICENSE-fluentui-emoji" "$script_dir/licenses/fluentui-emoji/LICENSE"
echo "staged the Windows app's binaries and licenses under $script_dir"
