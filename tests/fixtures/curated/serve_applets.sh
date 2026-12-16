#!/usr/bin/env bash
# Serve the applets that write `datalib_curated/` on a data root, as the
# gateway would, without datalib-http and so without its sync loop
# (`curated_client.py`'s `Served`). For curating a root by hand through
# the applets' routes; see datalib/backend/curated_overlay/README.md.
#
#   serve_applets.sh <data_root> <state_dir>
#
# The path of each applet's unix socket lands in
# <state_dir>/socket.<applet id> (`curl --unix-socket <path>`); send the
# secret in <state_dir>/applet-secret as `X-Datalib-Applet-Secret`. Runs
# until interrupted. DATALIB_APPLET names the binary; the default is
# the one `bazelisk build //datalib/backend:bin` stages.
set -euo pipefail

root="${1:?usage: serve_applets.sh <data_root> <state_dir>}"
state="${2:?usage: serve_applets.sh <data_root> <state_dir>}"
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
applet="${DATALIB_APPLET:-$here/../../../bazel-bin/datalib/backend/bin/datalib-applet}"
[[ -x "$applet" ]] || { echo "no datalib-applet at $applet: bazelisk build //datalib/backend:bin" >&2; exit 1; }
exec python3 "$here/curated_client.py" serve "$root" "$state" "$applet"
