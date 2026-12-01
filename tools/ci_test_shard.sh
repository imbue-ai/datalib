#!/usr/bin/env bash
# Prints the bazel target patterns one shard of test.yml's `bazel test
# //...` job builds and tests, one per line. Usage: ci_test_shard.sh <shard>,
# or `ci_test_shard.sh --names` for every shard's name, in order.
#
# A shard below takes its patterns less every earlier shard's, and `rest`
# takes `//...` less all of them and less `//datalib/ui:e2e_test` (the e2e
# jobs run that). So the shards never overlap and always add up to the
# whole tree: a new test lands in some shard without anyone choosing.
#
# Each shard runs on a runner of its own. What decides the split is where
# compile and test time goes (docs/dev/ci.md § "The test job's shards").
set -euo pipefail

# `providers-a` is every other provider by name (the 1st, 3rd, ...), each
# with its `_render` and `_config` crates, so a provider's crates compile
# in one shard; `providers-b` is every other target under providers/.
# Alternating spreads the costly providers: the first half by name held
# most of them, and took 773 s to the second half's 421 s.
providers="$(dirname "$0")/../datalib/backend/etl/providers"
mapfile -t stems < <(ls "${providers}" | sed -E 's/_(render|config)$//' | sort -u)
alternate=()
for i in "${!stems[@]}"; do
    (( i % 2 == 0 )) || continue
    stem="${stems[$i]}"
    for dir in "${providers}/${stem}" "${providers}/${stem}_render" "${providers}/${stem}_config"; do
        if [[ -d "${dir}" ]]; then
            alternate+=("//datalib/backend/etl/providers/$(basename "${dir}")/...")
        fi
    done
done

names=(providers-a providers-b fixtures etl rest)
patterns=(
    "${alternate[*]}"
    "//datalib/backend/etl/providers/..."
    "//tests/... //tools/..."
    "//datalib/backend/etl/... //datalib/backend/datalib_step/..."
)

if [[ "${1:-}" == "--names" ]]; then
    printf '%s\n' "${names[@]}"
    exit 0
fi
shard="${1:?usage: ci_test_shard.sh <shard> | --names}"

earlier=()
for i in "${!patterns[@]}"; do
    read -r -a mine <<<"${patterns[$i]}"
    if [[ "${names[$i]}" == "${shard}" ]]; then
        printf '%s\n' "${mine[@]}"
        for p in ${earlier[@]+"${earlier[@]}"}; do
            printf -- '-%s\n' "$p"
        done
        exit 0
    fi
    earlier+=("${mine[@]}")
done

if [[ "${shard}" == "rest" ]]; then
    echo "//..."
    for p in "${earlier[@]}"; do
        printf -- '-%s\n' "$p"
    done
    echo "-//datalib/ui:e2e_test"
    exit 0
fi

echo "no such shard: ${shard} (shards: ${names[*]})" >&2
exit 2
