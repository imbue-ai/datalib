---
name: release
description: Cut a new Datalib release — bump the workspace version, repin lockfiles, run the consistency tests, land the bump on main through a PR, tag vX.Y.Z (which triggers release.yml), watch the release publish, and bump the pin in imbue-ai/default-workspace-template (DWT). Use when asked to "make a new release", "cut a release", or "bump the version".
---

# Release

A release is cut by pushing a `v*` tag. `.github/workflows/release.yml`
then builds the per-triple dist tarballs (incl. fully-static musl
variants), the signed + notarized macOS .app/dmg (Tauri), and the
docker images, and attaches everything to a GitHub Release. Nothing is
published from a local machine — the tag is the trigger.

## Versioning

- Single source of truth: `[package].version` in
  `datalib/backend/Cargo.toml`.
- Must match the `version = "..."` fields in
  `datalib/backend/dag/BUILD.bazel`,
  `datalib/backend/http/BUILD.bazel` and
  `datalib/backend/runtime/BUILD.bazel`, and `[package].version` in
  `datalib/backend/step_protocol/Cargo.toml` and
  `datalib/backend/parent_watch/Cargo.toml` — asserted by
  `//datalib/backend:version_consistency_test`, which names the
  offending file on failure. If that test's `data` list has grown, bump
  every file it checks.
- The git tag is `vX.Y.Z` with the same number. Minor bump for
  feature releases, patch for fix-only ones — and **a change that
  moves any store's shape is a minor bump**: what counts, and why, is
  `docs/dev/release_steps.md` §"A patch release never changes a store's
  shape".
- `datalib/tauri/tauri.conf.json`'s `"version"` is the desktop
  app's own version and is **not** part of this procedure.
- One repo outside this one pins the released version:
  `imbue-ai/default-workspace-template` (DWT), the Minds workspace
  template. Its `datalib` skill installs the musl binaries from a tag on
  first use and reads that tag's `docs/agent_user.md`. It is bumped
  *after* the release publishes (step 13), not with it.

## Procedure

0. Run the release's own steps on Linux before anything is bumped —
   `release.yml` runs the tag's tree, so a bug in a step costs a
   release. A green step 0 is only as good as what the test's tree has
   in it (`tools/check_stage_tarball.sh` stages a read-only `git-hash`
   because the release overwrites one):

   ```sh
   bazelisk run //tools:release_steps_docker
   ```

   `docs/dev/release_steps.md` §"Before a tag: the Linux run from a
   mac" says what it runs and how long it takes, and the rest of that
   page what stays release-only.
1. Start from a clean, current main:
   `git fetch origin && git checkout -b release-vX.Y.Z origin/main`.
2. Pick the version by reviewing what's shipping:
   `git log --first-parent v<last>..origin/main --oneline` (find `<last>` with
   `git tag | sort -V | tail -1` — fetch tags first).
3. Bump every version field `version_consistency_test` checks:
   `datalib/backend/Cargo.toml`, the three `BUILD.bazel`, and the
   `Cargo.toml` of `step_protocol/` and `parent_watch/`. Then record the raw-store shapes this release leaves
   behind, so later builds are tested migrating them: run
   `bazel run //datalib/backend/datalib_step:raw_shapes.update`, and if
   `datalib/backend/datalib_step/raw_shapes/current.json` differs from
   the newest `<version>.json` beside it, copy it to `X.Y.Z.json`
   (`raw_shapes/README.md`). Do the same for the curated stores:
   `bazel run //tests/fixtures/curated:freeze -- X.Y.Z`, then
   `bazel test //datalib/backend/curated_overlay:tng_overlay_test`; if
   it says the new set is in the shape of the one before, delete
   `tests/fixtures/curated/shapes/X.Y.Z/`
   (`datalib/backend/curated_overlay/README.md` §"At a release").
4. Run `tools/repin_cargo.sh` to refresh
   `datalib/backend/Cargo.lock`. Do **not** rely on
   `CARGO_BAZEL_REPIN=1 bazel test //...` for this — when every target
   cache-hits, the repin never runs and Cargo.lock silently stays at
   the old version (the script's header comment tells the war story).
5. Refresh the tauri lockfile:
   `(cd datalib/tauri && cargo metadata --format-version=1 >/dev/null)`.
   Usually a no-op: the shell depends on no backend crate.
6. Verify:
   `CARGO_BAZEL_REPIN=1 bazel test //datalib/backend:version_consistency_test //datalib/backend:cargo_lock_versions_test`.
   (A one-off "FAILED TO BUILD" from bazel's test-xml generator is a
   known local flake — rerun before believing it.)
   Then refresh `MODULE.bazel.lock`. It records content hashes of
   `datalib/backend/Cargo.{toml,lock}`, which steps 3–4 just changed —
   but **the two tests above will not update it**. Both are shell tests,
   so nothing in that invocation needs the `crate_universe` extension,
   and the stale hashes sit there behind a green result. Build one Rust
   target to force the re-resolve, then check explicitly rather than
   waiting to notice it in the diff:

   ```sh
   CARGO_BAZEL_REPIN=1 bazelisk build //datalib/backend/table:datalib_table
   bazelisk build //datalib/backend/table:datalib_table   # again, WITHOUT the env var
   git status --porcelain MODULE.bazel.lock
   ```

   The second build is not redundant. The lock records the *value* of
   `CARGO_BAZEL_REPIN` as one of its facts, so a lock written by the
   repin run says `1` and every ordinary build afterwards rewrites it to
   `\0` — leaving a dirty file in every developer's tree and tripping
   `lint_repo`'s check 3. Commit the state a plain build produces, which
   is the one almost every build will produce.

   A lock left in the `1` state is worse than a dirty file: CI runs
   `--lockfile_mode=error`, so it aborts during module resolution before
   a single test, with *"environment variable CARGO_BAZEL_REPIN changed:
   '1' -> <unset>"*. That reds `main` and every open PR with it, since a
   PR is tested as its branch merged into `main`.

   To repair one already pushed, run the plain build above — it rewrites
   the one line. **Not** bazel's suggested
   `bazel mod deps --lockfile_mode=update`: here that aborts on an
   unrelated transitive module (*"crate_universe extension call `crates`
   is in a non-root module but has no lockfile"*) after part-writing the
   file. Confirm the way CI will:

   ```sh
   bazelisk build --lockfile_mode=error //datalib/backend/table:datalib_table
   ```

   Don't be alarmed by its size: it is a **3-line** diff that prints as
   ~360 KB, because one of those lines is a 17 KB single-line generated
   blob. That is also why it falls straight through a targeted `git add`.
   A miss is not silent — CI runs `--lockfile_mode=error` and
   `scripts/lint_repo.py`'s check 3 fails locally — but neither of those
   is the version test you just ran, so stage it whenever that command
   prints anything.
7. Commit as `Release vX.Y.Z` with a short summary of what the
   release carries (see commit `eeacde63a` for the shape, under its old
   title). The tag sits on this PR's merge commit, so its title is the
   line GitHub shows beside the release and `git log --first-parent`
   shows for it; `tools/release_notes.py` leaves it out of the PR list
   by that title. Expected files: `Cargo.toml`,
   `Cargo.lock`, the three `BUILD.bazel`, a new
   `raw_shapes/X.Y.Z.json` when step 3 made one, a new
   `tests/fixtures/curated/shapes/X.Y.Z/` when step 3 kept it, and
   `MODULE.bazel.lock` (per step 6 — expect it, don't treat it as a
   surprise), plus possibly `datalib/tauri/Cargo.lock`.
   Sanity-check before pushing: re-run step 6's *second* (env-var-free)
   build and confirm `git status --porcelain MODULE.bazel.lock` is now
   empty. If it still isn't, the lock didn't converge and the next
   person to build inherits the dirty file.
8. Land the bump on main through a PR. `main` carries a ruleset ("CI
   green before merge") that requires CI's checks (`bazel test //...`,
   `bazel test //datalib/ui:e2e_test` and `bazel build :dist (musl
   static)` among them), so a direct
   `git push origin release-vX.Y.Z:main` is rejected with `GH013`:

   ```sh
   git push -u origin release-vX.Y.Z
   gh pr create --base main --head release-vX.Y.Z \
     --title "Release vX.Y.Z"
   gh pr checks <n> --watch --fail-fast
   gh pr merge <n> --merge
   ```

   The PR lands as a merge commit (that is how every PR here lands),
   so the commit to tag is that merge on `main`, not the bump commit
   you pushed.
9. Tag the merge commit on main and push the tag:
   `git fetch origin && git tag vX.Y.Z origin/main && git push origin vX.Y.Z`.
   Check first that `origin/main` is that commit and nothing landed on
   top of it (`git log --oneline -3 origin/main`); tag it by sha if
   something did.
10. Watch the workflow to completion:
    `gh run list --workflow=release.yml --limit 1`, then
    `gh run watch <run-id> --exit-status`. It's slow (multi-platform
    matrix + notarization). `fail-fast` is off, so one broken leg
    doesn't cancel the others. No release exists until every job has
    succeeded, and a re-run of just the failed jobs finishes it.
    Once published it is immutable: its assets can never change
    (`docs/dev/release_steps.md` §"Attest, then draft, then publish").

    The tag also starts `reader-wheels.yml`, which publishes
    `imbue-datalib-reader` to PyPI: `gh run list --workflow=reader-wheels.yml
    --limit 1`. It is separate, so a failure there holds nothing back; re-run
    its failed jobs, and if it still fails, say so when you report the release.
11. Confirm the artifacts landed: `gh release view vX.Y.Z` should list
    the per-triple tarballs and the macOS dmg, and not say `draft: true`.
    The last job has already checked that it is immutable, holds what the
    run made, and is `releases/latest`; if that job failed after publishing,
    its log says what is wrong, and a person should look before going on.
    The release notes can point readers at `docs/user/first_time_user.md`
    §"Checking who built what you downloaded".

    Then give the release its notes. The workflow creates it with an
    empty body, and apps that read the raw stores learn of a change
    there and nowhere else:

    ```sh
    tools/release_notes.py v<previous> vX.Y.Z > /tmp/notes.md
    ```

    It lists each raw store's migrations and its tables and columns
    added, gone or retyped, then the PRs. Read every "Migrated on first
    open" line: when a rung changes what a stored value means (an id's
    spelling, a unit, what a NULL says), write a **Breaking for readers**
    paragraph at the top in plain words: which column, what it held,
    what it holds now (v0.46.0's notes are the example). Then
    `gh release edit vX.Y.Z --notes-file /tmp/notes.md`.
12. Pin the release, so that `install.sh`, the Docker page and CI's
    devcontainer image move to it. They follow no `latest`, so until this
    lands people keep getting the previous release. Wait for this tag's
    `devcontainer.yml` to finish first:

    ```sh
    git fetch origin && git checkout -b pin-vX.Y.Z origin/main
    uv run python scripts/release/pin_release.py vX.Y.Z
    ```

    It checks each tarball's attestation before writing its hash
    (`docs/dev/release_steps.md` §"Pinning what people get by default").
    If it refuses the release, say so rather than editing the pins by
    hand. Open a PR with what it changed, and land it like any other.

    If the tag's `devcontainer.yml` failed and a re-run fails the same
    way, there is no image for this version and never will be. Fix the
    Dockerfile on `main`, run `gh workflow run devcontainer.yml --ref main`,
    and pass the tag it prints: `--devcontainer-tag sha-<commit>`.

    It needs to read the image on ghcr.io. If the image check fails with
    "the provided token was denied access", it is a credentials problem,
    not a missing attestation. `gh attestation verify oci://…` signs in to
    the registry with Docker's stored login, not with `gh`'s token, so a
    stale `ghcr.io` login in the keychain is refused even when `gh` has
    `read:packages` (`gh auth refresh -h github.com -s read:packages` if
    it doesn't). Run the script with a throwaway Docker config made from
    `gh`'s token, and delete the config afterwards:

    ```sh
    D=$(mktemp -d) && chmod 700 "$D"
    printf '{"auths":{"ghcr.io":{"auth":"%s"}}}' \
      "$(printf 'x:%s' "$(gh auth token)" | base64)" > "$D/config.json"
    DOCKER_CONFIG="$D" uv run python scripts/release/pin_release.py vX.Y.Z
    rm -rf "$D"
    ```
    In the same PR, pin the release's sample library for the upgrade
    test (`docs/dev/plans/sample_library.md`), once its attestation
    checks out:

    ```sh
    gh release download vX.Y.Z -p 'star_trek_tng_demo_library.zip*' -D /tmp/sample-vX.Y.Z
    gh attestation verify /tmp/sample-vX.Y.Z/star_trek_tng_demo_library.zip \
      --repo imbue-ai/datalib \
      --signer-workflow imbue-ai/datalib/.github/workflows/release.yml \
      --source-ref refs/tags/vX.Y.Z
    cat /tmp/sample-vX.Y.Z/star_trek_tng_demo_library.zip.sha256
    ```

    Add `("X.Y.Z", "<that sha256>")` to `SAMPLE_LIBRARIES` in
    `MODULE.bazel`, and `"X.Y.Z=$(rlocationpath
    @sample_library_X_Y_Z//file)"` to `SAMPLES`, with the label in
    `data`, on `//datalib/backend/dag:sample_upgrade_test`. Run that test
    before you push.
13. Bump the pin in DWT, `imbue-ai/default-workspace-template`
    (§"Updating DWT"). Only after step 11 — every pin there is a
    tag-relative URL that has to resolve when a workspace first uses
    Datalib. This step is the one that gets dropped, so start by checking
    what DWT actually pins rather than assuming it is one behind.

## Updating DWT

`imbue-ai/default-workspace-template` is the template every Minds
workspace starts from. Nothing of Datalib is installed at boot: on first
use its `datalib` skill runs `scripts/install_datalib.sh`, which
downloads the pinned release's musl build into
`~/.local/share/datalib/<version>/` and saves that tag's
`docs/agent_user.md` beside it, so the tools an agent has and the guide
it reads cannot drift apart.

1. Get a current clone. Don't assume one is already on the machine:

   ```sh
   gh repo clone imbue-ai/default-workspace-template   # or, in an existing clone:
   git fetch origin && git checkout -b bump-datalib-vX.Y.Z origin/main
   ```
2. Replace the `v<old>` Datalib pin with `vX.Y.Z` in exactly two files:
   `.agents/skills/datalib/scripts/install_datalib.sh` (`PINNED_VERSION`,
   the one place the binaries and the guide are fetched from) and
   `.agents/skills/datalib/SKILL.md` (the "pinned to datalib v..." prose,
   the local guide's path and the docs link).
   `system/apps/datalib/test_datalib_pin.py` checks that the skill names
   no version but the one the script installs. Find the pins by grepping
   for the literal old version:

   ```sh
   git grep -n v<old> -- ':!*changelog/*' ':!*CHANGELOG.md'
   ```

   Anything it prints outside those two files is either a new pin (bump
   it, and add the file to this list) or history. The notes under any
   `changelog/` directory and the root `CHANGELOG.md` and
   `UNABRIDGED_CHANGELOG.md` are history: a `v<old>` there records what
   that change did.
3. Read the release's commits against the skill's prose and fix what
   went stale — the pin is not the whole contract. The skill describes
   real behaviour (which sources work and how one is spelled in the
   config, where the store lives), so a change to any of that lands here
   even when nothing about the install moved.
4. Add a changelog note for **every project the branch touches**, not
   just the skill. DWT's `check-changelog` CI job fails the PR for each
   one missing, and this step has failed that way more than once. The
   check (`system/scripts/workspace_scripts/check_changelog_entries.py`)
   maps each changed path to a project, and each project wants
   `<its changelog dir>/<branch>.md`:

   | changed path | project | note goes in |
   |---|---|---|
   | `.agents/…` (the skill) | `agents` | `.agents/changelog/<branch>.md` |
   | a `system/apps/<app>/` that has a `pyproject.toml` | that app | `system/apps/<app>/changelog/<branch>.md` |
   | anything else, including `system/apps/datalib/` (no `pyproject.toml`), `system/scripts/`, `.github/`, top-level docs | `dev` | `system/changelog/<branch>.md` |

   A bare pin bump touches only `.agents/` and needs one note. Step 3
   often reaches `system/apps/datalib/` too (its README, the launcher),
   and then `system/changelog/<branch>.md` is owed as well. A changelog
   directory may be missing because a consolidation emptied it; create it.

   Each note is one paragraph about that project's change: for the
   skill, which Datalib version it now installs and what that brings an
   agent or a person; for `dev`, what changed in the files it covers.
   Don't add a note for a project the branch doesn't touch.
5. Run the pin test and the changelog check before pushing, then commit
   as `datalib: bump the pinned version to vX.Y.Z`, push the branch and
   open the PR against `main`:

   ```sh
   uv run pytest system/apps/datalib .agents/skills/datalib
   CHANGELOG_BASE_REF=main uv run --no-sync \
     system/scripts/workspace_scripts/check_changelog_entries.py
   ```

   The second command is the CI job. It prints "changelog gate: ok" or
   names each file still missing.

   ```sh
   git push -u origin bump-datalib-vX.Y.Z
   gh pr create --repo imbue-ai/default-workspace-template --base main \
     --head bump-datalib-vX.Y.Z
   ```

   Check that the previous bump's PR was merged before assuming the pin
   moved, and close a superseded one when you open its successor.
