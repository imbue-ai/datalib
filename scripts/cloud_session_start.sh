#!/usr/bin/env bash
# The SessionStart hook `.claude/settings.json` runs. In a Claude Code
# cloud session whose environment carries BUILDBUDDY_API_KEY, it writes
# the `.bazelrc.user` CI's prepare-bazel action writes, so bazel reads
# and writes the contributor cache, and gives every git worktree of the
# checkout a link to it (scripts/worktree_bazelrc_user.sh). Anywhere
# else it does nothing.
set -euo pipefail

[[ "${CLAUDE_CODE_REMOTE:-}" == "true" ]] || exit 0
[[ -n "${BUILDBUDDY_API_KEY:-}" ]] || exit 0

repo="${CLAUDE_PROJECT_DIR:-$PWD}"
rc="$repo/.bazelrc.user"

link_worktrees() {
    git -C "$repo" rev-parse --git-dir >/dev/null 2>&1 || return 0
    local link="$repo/scripts/worktree_bazelrc_user.sh"
    local hooks
    hooks="$(git -C "$repo" rev-parse --path-format=absolute --git-common-dir)/hooks"
    local hook="$hooks/post-checkout"
    if [[ ! -e "$hook" ]]; then
        mkdir -p "$hooks"
        ln -s "$link" "$hook"
    elif [[ "$(readlink "$hook" || true)" != "$link" ]]; then
        echo "bazel: $hook is someone else's; new worktrees get no .bazelrc.user" >&2
    fi
    local tree
    git -C "$repo" worktree list --porcelain | sed -n 's/^worktree //p' |
        while read -r tree; do
            (cd "$tree" && "$link") || true
        done
}

if [[ -e "$rc" ]]; then
    link_worktrees
    exit 0
fi

umask 077
cat >"$rc" <<EOF
common --remote_header=x-buildbuddy-api-key=${BUILDBUDDY_API_KEY}
build --config=buildbuddy
# The VM is thrown away and BuildBuddy holds the shared cache, so a local
# disk cache would only spend the VM's small disk a second time. Both
# lines, because .bazelrc sets it for each.
build --disk_cache=
test --disk_cache=
EOF
echo "bazel: BuildBuddy cache on (wrote .bazelrc.user from BUILDBUDDY_API_KEY)"
link_worktrees
