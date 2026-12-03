#!/usr/bin/env bash
# Links the main checkout's `.bazelrc.user` into the git worktree this
# runs in, so bazel there uses the same BuildBuddy cache and downloader.
# Bazel reads `.bazelrc.user` from the checkout it runs in, and a
# worktree is a checkout of its own. `scripts/cloud_session_start.sh`
# installs this as git's post-checkout hook, which `git worktree add`
# runs. It changes nothing in the main checkout, or where the worktree
# has a `.bazelrc.user` already, and never fails the checkout.
set -uo pipefail

common="$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null)" || exit 0
main="$(dirname "$common")"
here="$(git rev-parse --show-toplevel 2>/dev/null)" || exit 0

[[ "$here" != "$main" ]] || exit 0
[[ -e "$main/.bazelrc.user" ]] || exit 0
[[ -e "$here/.bazelrc.user" || -L "$here/.bazelrc.user" ]] && exit 0

ln -s "$main/.bazelrc.user" "$here/.bazelrc.user" || exit 0
echo "bazel: linked $main/.bazelrc.user into this worktree"
