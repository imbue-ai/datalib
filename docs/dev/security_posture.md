# Security posture

Who we are guarding against, what they would want, how they could get
it, what stops them and what does not. A guard makes sense only next to
the attack it answers, and the code shows the guard but not the attack.

Each threat says what is still open. An open item with a reason is
useful here; a threat written as if it were solved is not. Say whether a
claim was measured, read from source, or only reasoned about. A dated
review of the tree goes in [`audits/`](audits/), not here.

## What is worth taking

Datalib holds a person's email, messages, documents and health data, and
the sign-ins that fetch more of it. So there are two prizes:

- **One person's library**, reached through something that person
  received or a page they visited.
- **Everyone's library**, reached through what we ship. A release runs on
  each person's machine with access to all of the above, and a signed Mac
  app is trusted by macOS as coming from us. This is why the build gets
  more attention below than its size suggests.

## Who we guard against

| who | what they can already do |
|---|---|
| A stranger | Send email or a message with any content and any attachment, which a sync then mirrors. |
| A website | Run script in a browser that is also open on the app's local port. |
| Whoever controls a third-party package | Publish a new version. Compromised maintainer accounts are the usual route. |
| Someone holding a write-access account | Push branches and run workflows here, and merge a PR whose CI is green. Reviews are deliberately not required, and about 30 accounts have write access. |
| Another program running as you | Read any file you can, see your other programs' environment and arguments, and connect to any local port. |

Not written up yet, and not yet decided whether we defend against them:
a stolen laptop, and code a person chose to install as a package or applet.

## Bad code reaches a release through the build

This is the threat behind the job split in `release.yml`
([`release_steps.md`](release_steps.md) §"Who holds what") and behind a
release reading no cache ([`ci.md`](ci.md) §"Two caches").

Two facts make it possible:

- **Compiling runs other people's code.** A crate's `build.rs` is a
  program that runs while the crate compiles, as the same user as the
  build, and so do proc macros and any tool a Bazel rule runs. Nothing
  there is a security boundary. In a `bazel test`, every sandboxed
  action, a build script's included, reaches loopback and nothing else
  ([`testing.md`](testing.md) §"Tests run with no network"), and
  `test.yml`'s test jobs run `--privileged` so that `linux-sandbox`
  can enforce it. A `bazel build` keeps the network: on the musl
  build and the release's Linux jobs, actions run under
  `processwrapper-sandbox`, which in Bazel's source is a symlink tree
  with no mounts and no network isolation, and on a Mac a Bazel action
  under `darwin-sandbox` read a stand-in `.bazelrc.user` and got an
  answer from BuildBuddy's host (measured). `cargo`, which builds the
  desktop app, has no sandbox at all.
- **Bazel trusts a cache.** The action cache maps a hash of an action's
  command and inputs to its recorded outputs, and on a hit Bazel uses
  those outputs without running anything and without checking them. The
  repository cache behaves the same way for source trees: with a file
  under its `contents/` directory edited and the download's server shut
  down, a Bazel 9.3.1 build succeeded with the edited bytes in its output
  (measured, on a one-file repository). So whoever can write a cache
  chooses what a later build that reads it gets.

### How the code gets there

```
crates.io                a new version of a crate someone took over
    │  7-day wait        only for the backend's weekly lockfile PR
    ▼
PR run                   build script runs, holding the contributor key
    │  CI green          no review required
    ▼
push to main             build script runs, holding main's BuildBuddy write key
    │
    ▼
tag → release build      compiles the crate itself, reads no cache:
                         signed Mac app, tarballs, Docker image
```

The second way in skips the first two boxes. Someone holding a
write-access account needs no crate: a test in their own PR runs with the
write key once it reaches `main`.

### What a build script can do with that position

From smallest reach to largest:

1. **Change what this build produces.** It needs neither a cache nor a
   key. The crate's own output is the obvious target, and because nothing
   isolates one action from another, anything else the same job builds is
   in reach too (reasoned from the sandbox's design, not tried). It ends
   when the crate is gone and the job is rebuilt. A release that compiles
   from scratch is exposed to this, and `macos-app-sign` would sign the
   result.
2. **Write a cache entry for some other action.** A dependency only tests
   use can replace the output of a crate `main` builds, and the entry
   outlives the crate: revert the bump and it stays, because the victim
   action's hash has not changed. This reaches `main`'s CI, not a
   release: it can make a failing test look green on `main`, or run code
   in those jobs by replacing a tool the build runs. Those jobs hold the
   write key and a read-only token. No workflow takes what they produce,
   though one artifact is a built tarball a person could download by hand.
3. **Take the key.** Send it elsewhere, then write entries from anywhere
   at any time until someone mints a new one. The repository shows no
   trace, and removing the bad crate changes nothing. The reach is the
   same as item 2. The gate on a PR uses the contributor org, so this key
   cannot fake a required check.

The first comes with using a dependency at all, and a release reading no
cache does nothing about it. What it removes is the reach of the other
two: a crate no release builds, or one already reverted, has no way left
into a release's output.

**The `v*` tag ruleset limits who starts a release, not what runs in
one.** Only the `datalib-release` team, two people, can create a tag.
That does nothing about the build scripts that run once one starts.

### What guards it

| guard | what it stops | what it does not stop |
|---|---|---|
| Lockfiles; `cargo deny` allows only the crates.io registry and fails on a known advisory; `pnpm audit` fails on a known high or critical advisory against any package, devDependencies included, in every npm tree with a `pnpm-lock.yaml`; both required to merge | An unpinned version, an unknown source, a bad version once it has an advisory | A bad version nobody has reported yet. An npm advisory rated moderate or low |
| 7-day burn-in: `cargo-update.yml` for the backend's crates, Dependabot's `cooldown` for everything else it bumps, and the same rule by hand for doltlite | A bad release noticed within the week | One nobody notices. A security update from Dependabot does not wait |
| A release reads no cache: no BuildBuddy key, no restored repository cache, no Docker layer cache (check 21; the mechanism is [`ci.md`](ci.md) §"Two caches") | An entry written on `main`, or with a stolen key, reaching what a release ships. The repository cache counts too: v0.49.0's mac legs restored one that `latchkey-auth.yml`'s daily run saved on `main` | Bad code a release compiles itself (item 1) |
| Two BuildBuddy orgs | A laptop or a PR run writing what `main`'s CI replays | Anything that runs on `main` |
| The write key is a secret of the `main-ci` environment, which only `main` may use (a setting below). `test.yml`'s jobs ask for the environment on a push and for none otherwise, and check 21 refuses a job that names the key without it | A PR's code, or a workflow edited on a branch, getting the key before it merges | Anything that runs on `main` |
| BuildKit pinned by digest, and each image built on its own architecture, so no emulator image runs (check 21) | Whoever controls a tag on Docker Hub running code in a job that can push the image, or changing what assembles it | A bad version someone pins deliberately, and the runner image itself |
| Publish, sign and attest jobs build nothing (`release_steps.md`; check 21) | A build taking the signing key or a write token, signing an attestation as `release.yml`, or rewriting a published release | Bad code in what it builds |
| What a build made reaches those jobs outside the checkout, and the sign job's archive passes `unpack_compiled_app.py` (check 21) | A build replacing a script or the Tauri CLI that the sign job then runs with the key in reach, by an archive entry or a planted artifact | A bad binary inside the allowed paths, which gets signed. Nothing in the sign job runs it (`sign-staged.sh`), and `macos-app-verify` runs it with no key |
| The `v*` tag ruleset | Anyone outside the team starting or moving a release | What a release does once started |

### What is still open

- **Bad code a release compiles itself** (item 1 above). The burn-in and
  `cargo deny` are all that stand in front of it.
- **The write key sits where crates compile.** `test.yml`'s jobs
  that run on a push to `main` (the five test shards, the three e2e
  parts and the musl build) compile with it in `.bazelrc.user`, where
  any build script on those runners can read it. Its reach is `main`'s
  CI.
- **Nothing can tell a bad entry from a good one.** If a compromise is
  found, mint a new write key; that leaves any planted entries in place
  for `main`'s CI, and no release reads them.

### What has not been shown

Nobody has run these attacks. These are the links that rest on reading
rather than on a run:

- Reading the real key from an action in `test.yml`'s job, suspected in
  the 2026-11-03 audit. The evidence is Bazel's source, the job's log
  naming `processwrapper-sandbox`, and the Mac measurement above.
- A build script editing the repository cache in `latchkey-auth.yml`'s
  job before `setup-bazel` saves it, and a tag then building from that.
  Measured separately: a tag's mac legs restore an entry saved on `main`,
  and Bazel uses an edited tree unchecked. Nobody has opened a saved entry
  to see `contents/` in it; that it is saved follows from `setup-bazel`
  saving the whole directory.
- Working out the hash of a real action and planting an entry that a
  later `main` build replays.

## A release is swapped after it is built

Someone holding a write-access account could replace a published tarball and
the `.sha256` beside it, or publish a release of their own and mark it latest.
Anyone following `releases/latest` would then install what they chose. The `v*`
tag ruleset says nothing about this: no tag moves.

| guard | what it stops | what it does not stop |
|---|---|---|
| `install.sh` pins a version and each tarball's hash, written by `pin_release.py` after a release publishes | All of the below for `curl \| sh`: it follows no `latest`, and a hash cannot be swapped from outside the repository | A merge to `main`, which is where the script is read from. A tag someone names with `DATALIB_VERSION`, checked only against the checksum beside it |
| `pin_release.py` pins only a release whose tag's commit has a successful `release.yml` run on a tag push | A writer's own release, on a new tag or an old one, being written into `install.sh` and the Docker page. A branch named like the tag does not pass: its run is on another commit. None of the 28 `v*` tags with no release has a successful run (measured) | Anyone reading the release page or naming the tag themselves |
| `pin_release.py` downloads each tarball it pins and refuses it, and the image, unless `gh attestation verify` passes for `release.yml` at that tag and commit (`pin_release_test`) | An asset nobody attested reaching `curl \| sh` or the Docker page, so those install only bytes `release.yml` built, with no `gh` on the person's machine. v0.54.1, which has no attestations, was refused (measured) | Whoever pins skipping the script, and a merge to `main` that changes it. The runtime assets are checked only through the hashes in an attested tarball's `runtime.manifest` |
| `docs/user/docker.md` names the image by digest, and a release carries that digest as an asset | A moved image tag reaching someone following the page | Someone who names a tag themselves |
| `test.yml` and `cargo-update.yml` name the devcontainer image by digest, moved by `pin_release.py` (`pin_release_test`) | A moved `datalib_devcontainer` tag running in `main`'s CI, which holds the write key | Reading `:X.Y.Z`, or the `sha-` tag given to `--devcontainer-tag`, when pinning, so a tag moved between the build and the pin is pinned; that PR's CI runs in the image first, which holds no write key. `--config=remote`, which names `:latest` and only a dispatch of `test.yml` uses, with no write key |
| Immutable releases (a setting below), from v0.51.0 on | Replacing or removing an asset of a published release, or moving its tag | Any release published before the setting went on, which is all 49 through v0.50.0 (`gh api` reports `immutable: false` on each) |
| One job creates, uploads, reads back and publishes (`release_steps.md` §"Attest, then draft, then publish") | An asset swapped or added while a draft stands open, and a build's artifact carrying another job's file | A swap in the seconds between the read and the publish: the read after it reports that, but the release is locked by then. Releases before v0.52.0, which `publish_release.py` did not publish |
| The tag ruleset covers every tag, not only `v*` (a setting below) | Publishing under a new tag name | A release on a tag that already exists, and marking an older release latest, which GitHub allows even on an immutable one |
| The Mac app's signature and notarization | A swapped dmg passing Gatekeeper, for someone who clicks through `releases/latest` | Bad code we signed ourselves |
| The Mac app's own update check follows `releases/latest`, and opens a dmg only if Imbue's Team ID signed it and the notarized app in it has the version the release claims (`updates_test`, `tauri/src/updates.rs`) | A writer's own dmg, and an older signed release marked latest or published under a new version | Bad code we signed ourselves. A writer who marks an old release latest can keep an app from hearing of a newer one |
| Build provenance: `release.yml`'s `attest` job signs that this workflow, at this tag and commit, made each asset but the `.sha256` sidecars, and the image by digest. `publish-release` uploads only the bytes `attest` signed, and `attest` runs a person's check on them before anything publishes | A writer's own release, or an image pushed by another workflow or from a branch, passing `gh attestation verify --signer-workflow imbue-ai/datalib/.github/workflows/release.yml --source-ref refs/tags/<tag>`. Those flags refused another workflow, tag and commit, measured on a `latchkey-curl-shims` release the same action signed; on v0.55.0 the check passed for every asset and both images in the job, and for the mac tarball from a laptop (measured) | Anyone who does not run the check, and `install.sh` does not (below). A workflow changed on `main` and then tagged, which signs as `release.yml`. Releases up to v0.54.1, which carry none |

### What is still open

- **`releases/latest` can still be moved by anyone with write access.** This
  does not reach `curl | sh` or the Docker page, which pin a version. It reaches a person following
  the README's link to the dmg, where the signature is the guard. Two ways remain
  to move it: mark an older release latest, or publish a new release on one of the
  28 old `v*` tags that have none. The second comes from GitHub's docs, which do
  not rule it out, and has not been tried.
- **A writer can take a new tag while its release builds.** No release exists
  during the run, about 50 minutes, so a writer could publish an immutable one of
  their own on the tag. `publish_release.py` finds it and fails the run, and
  `pin_release.py` then refuses that tag, but the version number is lost: cut the
  next one. Reasoned from the code and GitHub's docs, not tried.
- **Old releases stay replaceable.** GitHub's docs say immutability "will only
  apply to future releases". They do not say whether publishing a release again
  locks it, and nobody has tried. Doing so would lock whatever bytes are there
  now, not show that they are ours.
- **Deleting old releases would not help, and would break things.** Their tags
  remain, so a writer could publish a new release on one, and an installed build
  fetches its Node runtime from its own release on first use. Keep them.
- **A moved image tag: an accepted risk.** A workflow on any branch can ask for
  `packages: write`, so it can probably move any tag of `ghcr.io/imbue-ai/datalib`,
  which reaches someone who pulls `:latest` or a version by name. This has not
  been tried, and the packages' Actions access settings cannot be read through
  the API. The fix is a push token in an environment only `v*` tags may use, with
  the repository's access to the packages cut to Read and inheritance turned off.
  We decided against it (#1642): it needs a machine account and hand-kept package
  settings no test can see, for people who chose to leave the digest our page
  gives them. Revisit it if the image gets real use by tag.
- **`install.sh` is read from `main`, so it is as trusted as a merge,** and
  merging takes a green CI and no review. A PR's run uses that PR's own workflow
  files, so a writer can edit a required check to pass. Binding the checks to
  GitHub Actions stops a status posted by hand and nothing more. An unreviewed
  merge is the easiest way into a signed release, and immutability then locks that
  release in.
- **A build attestation is GitHub's word, logged in public.** It is signed
  with a certificate Sigstore issues for the job's GitHub OIDC token, so it
  says what GitHub says ran, and it is entered in Sigstore's public
  transparency log, `rekor.sigstore.dev`, which GitHub cannot quietly edit
  (measured on a `latchkey-curl-shims` attestation, and on v0.55.0's,
  Datalib's first). GitHub also attests each immutable release
  (`gh release verify v0.51.0` passes). As we read it, that says what a release
  held when it locked, not who built it, so a writer's own release on an old
  tag would likely get one too (not tried); the build attestation is the one
  that names the workflow and commit.
- **`curl | sh` does not check the attestation, on purpose.** `install.sh`
  checks each tarball against a hash pinned in the script, which names exact
  bytes and is as trusted as the script: whoever can change the script can also
  remove a check from it. `gh attestation verify` needs `gh` signed in, so a
  check run "when `gh` is present" would run on few machines and pass by not
  running on the rest. The check runs before the pin instead: `pin_release.py`
  writes no hash it has not verified (the row on it above). A tarball named with
  `DATALIB_VERSION` is checked only against its sidecar, unless the person
  runs the check in [`first_time_user.md`](../user/first_time_user.md)
  §"Checking who built what you downloaded" by hand.

## A bad wheel reaches PyPI

`imbue-datalib-reader` runs inside the programs that read a person's library, and
anyone can install it by name, so it is worth the same care as a tarball.

| guard | what it stops | what it does not stop |
|---|---|---|
| Trusted publishing: no PyPI token exists, and PyPI takes an upload only from `reader-wheels.yml` in the `pypi` environment | A leaked token, or a workflow on a branch uploading | A merge to `main` that changes the workflow, which a later tag then runs |
| The `pypi` environment takes only `v*` tags (a setting below), and only `datalib-release` may create one | Anyone else starting an upload | What a tag's run does once started |
| The wheels build in a workflow of their own, with no cache, and the Linux ones in images named by digest, compiling with no network | Anything `release.yml` compiles planting a wheel, and whoever controls an image's tag choosing the compiler | A bad image someone pins deliberately, and the mac leg, which compiles on GitHub's runner image |
| PyPI never lets a file be replaced, and the upload carries attestations of the workflow that built it | Swapping a published version | A new version from a compromised run, and a person who does not check attestations |

Still open: who owns the project on PyPI. An owner's account can add a publisher
or a maintainer, and nothing in this repository can see that. A person's own
lockfile pins a wheel's hash; a bare `pip install` follows whatever is latest.

## The settings this rests on

Each of these lives in GitHub, not in the tree, so no test or lint can see it.
Each line is a command that shows it.

| setting | check |
|---|---|
| Immutable releases on | `gh api repos/imbue-ai/datalib/immutable-releases` says `"enabled":true` |
| `main` takes changes only through a PR | `gh api repos/imbue-ai/datalib/rulesets/22904358 --jq '.rules[].type'` includes `pull_request` |
| `main`'s required checks can come only from GitHub Actions | `gh api repos/imbue-ai/datalib/rulesets/22904358 --jq '.rules[] \| select(.type=="required_status_checks") \| .parameters.required_status_checks[].integration_id'` says `15368` for each |
| A workflow that names no permissions gets a read-only token | `gh api repos/imbue-ai/datalib/actions/permissions/workflow --jq .default_workflow_permissions` says `read`. `can_approve_pull_request_reviews` stays `true` because `cargo-update.yml` opens its PR with the workflow's token, and the one setting covers both |
| A workflow can run an action only by its full commit hash, so whoever controls an action's tag cannot change what runs. This covers actions nested in other actions; local ones are exempt | `gh api repos/imbue-ai/datalib/actions/permissions --jq .sha_pinning_required` says `true` |
| Private vulnerability reporting on, which `SECURITY.md` sends people to | `gh api repos/imbue-ai/datalib/private-vulnerability-reporting` says `"enabled":true` |
| Only `datalib-release` may create, move or delete any tag | `gh api repos/imbue-ai/datalib/rulesets/26439103 --jq .conditions` includes `~ALL` |
| `main-ci` may deploy only from `main` | `gh api repos/imbue-ai/datalib/environments/main-ci/deployment-branch-policies --jq '.branch_policies[] \| [.name, .type]'` says `main`, `branch`, and nothing else |
| `pypi` may deploy only from a `v*` tag | `gh api repos/imbue-ai/datalib/environments/pypi/deployment-branch-policies --jq '.branch_policies[] \| [.name, .type]'` says `v*`, `tag`, and nothing else |
| The release org's key is only in `main-ci` | `gh secret list --repo imbue-ai/datalib` does not name `BUILD_BUDDY_RELEASE_API_KEY`; `gh secret list --env main-ci --repo imbue-ai/datalib` does |

## Another program running as you

An AI agent's shell, a tool that agent installed, a script you ran. It has
your user id, so it can do whatever you can unless macOS itself says no:

- **Read any file you can.** A file's mode does not separate it from you:
  0600 means "only this user", and it is this user.
- **See your other programs' environment and arguments** with `ps eww`.
  Measured on macOS 26 with a program of our own, both plain and with the
  hardened runtime under an ad-hoc signature. An Apple binary (`/bin/sleep`)
  did not show its environment, so test with your own.
- **Connect to any port on 127.0.0.1**, the app's, and to every applet's
  unix socket.

### A library is a program, not a document

**Anything that can write to a library's folder can run code as you the
next time Datalib opens it**, outside the folder: its `config.toml` names
programs, and the server starts every `[[applets]]` entry as it opens.
A command can name a file inside the library by a relative path, run it
from `system/bin/`, or hand it to an interpreter, so no list of what a
library runs is complete. Who can write to a folder that seems to hold
only data:

1. Whoever made a library you downloaded or were sent. The desktop app
   opens only a library the person has said they trust, after showing
   what its config would run (`datalib/tauri/src/trust.rs`); the command
   line and Studio ask nothing.
2. Anyone else who can write to a folder it is synced or shared through.
3. An agent or a tool given the library's folder and nothing else.
4. One of the library's own steps, even one held to `network = "none"`:
   it can add an `[[applets]]` entry, which the server starts with the
   network.

Give write access to a library only where you would give it to your
shell's startup files.

### What we defend

**An ordinary library: nothing.** It is files in your home folder, and any
such program can read them directly. A guard on the server would not change
that.

**A library in the protected folder**, on macOS 15 or later
([`tauri/README.md`](../../datalib/tauri/README.md) §"A protected library").
macOS keeps other programs out of the folder until you say yes, and that is
the only guard there is. It is meant to stop an agent running shell commands
as you from reading the library or using its sign-ins, not a program set on
stealing from you.

### The rule for a secret

**A secret that opens a library may be in a file only inside that library,
and never in an environment variable, an argument or a log.**

A file inside is acceptable because of where it is. A program that can read
`system/api-token` or `system/applet-secret` is already in the library, and
can read the data and the sign-ins without them, so the secret gives it
nothing new. The same file anywhere else is a way around the folder: a program
that macOS keeps out of the library could read it and ask the server instead.
That is what the backend's log in `$TMPDIR` was, and what `DATALIB_APPLET_SECRET`
was in `ps`.

We looked at handing the applet secret over a pipe, so that it was in no file.
That would add little. A copy of a running library would hold no working
secret, but the copy already holds the data. The API token stays in a file
either way, because scripts and Imbue Studio read it, and every published
applet would have to read a pipe instead of a file. Studio sets `DATALIB_TOKEN`
in the environment, where `ps` shows it; that is fine in its workspace, which
is not what this section defends, and the desktop app does not use it.

### What guards each way in

| way in | what guards it | what it does not stop | how we know |
|---|---|---|---|
| The library's files | macOS's guard on a group container, from macOS 15. Before that the app does not offer the folder | A program you said Allow to, and one with Full Disk Access | Full Disk Access measured on macOS 26.7.2. The version comes from Apple's documentation |
| The sign-ins | Only the folder. The keychain item lets in the app's Node, which any program can run | The same, and `ps` while a pasted credential is stored (below) | Read from source; `tauri/README.md` has the detail |
| The server, with the API token | The token is in `system/api-token`. The launch URL reaches the desktop app over a pipe and is printed only to a terminal | A path a script gives `--url-file`, which is that script's choice | Measured on a scratch library: the token was in no other file and not in `ps`. `launch_url_test` |
| Any store, read with SQL the caller writes (`POST /applet/unified_grid_and_search_index/sql`) | The API token, as every route. The store opens read-only and pinned to one commit; `datalib_sql_guard`'s authorizer lets a statement read tables and call the functions on its allowlist by name (`ALLOWED_FUNCTIONS` in `datalib_sql_guard`: SQLite's that only compute an answer, and doltlite's that only answer), and nothing else, and the statement it checked is the one that runs, refused again if SQLite does not call it read-only; under `system/`, only the stores it names | Reading: the token's holder reads every store a step wrote, the raw stores and the log among them. A program that can read the token could read those files anyway | `sql::tests::nothing_a_caller_sends_writes` and `a_guarded_connection_refuses_attach_and_writes_at_prepare`, both seen failing with the authorizer off; `detached_readers_running_guarded_sql_never_make_the_writers_commit_fail`; `every_registered_function_is_allowed_or_refused_by_name` fails on any function the linked engine registers that is on neither the allowlist nor the test's refused list, seen failing with both lists empty. Measured with the doltlite shell: a read-only open, detached or not, still let `dolt_creds_new()` write a key under `~/.doltlite`, and doltlite's `dolt_dump('--file-name', …)` writes a file at any path |
| Temp files, which hold web responses, decrypted databases, unpacked archives and a sign-in browser's state | `TMPDIR` names `<library>/system/tmp` for the server and everything it runs; the server empties it at start | A program that ignores `TMPDIR`, which macOS's own tools do (below). Anything written there by earlier builds, until macOS clears it | `protected_temp_test`, on the real server with a real step. One launch of the real desktop app at the protected path, with a scratch home: the server and its applets had this `TMPDIR`, and what a crash left was gone |
| The web view's disk cache, which would hold documents and search results | The server of a protected library answers everything but `/assets/`, the app's own code, `Cache-Control: no-store` (`keep_off_disk`), and the shell empties `~/Library/Caches/com.imbue.datalib/WebKit/NetworkCache` at launch for anyone with a protected folder, which clears what earlier builds stored | A library's pages in the web view's memory while it runs | The cache's files opened from a shell with no prompt (measured, 2,142 files). `disk_cache` tests, and the header read off a real server. That WKWebView obeys it follows from the standard and has not been measured |
| A `datalib:` link, which any app or web page can hand macOS | The desktop app passes on only `datalib:<kind>/<id>` of letters, digits, dashes and underscores, with a `library` that is a uuid, and only to `/name/` on the open library's server, whose page opens a card and never writes (`cards.md` § "Card source"). It opens or closes a library only after the person clicks Open in a native dialog | A link that opens a card in the open library unasked, as a card link in a browser already can | `deep_link_test` (`only_plain_links_are_handed_on`) |
| A `.datalib` folder from a download, another program or a copy, opened any way the desktop app offers, whose config runs any program | The app opens only a library on its trust list, by canonical path and library id: one made here, or one the person ticked "I trust this library" for in a dialog that lists every command its config names, marks Datalib's own, and shows the config. With a protected folder the list is inside it, where other programs cannot write. A debug build keeps a list of its own in `~/.datalib`, which a release build never reads | A library the person agrees to trust. A trusted library whose config another program changed later: nothing re-asks, and what it runs can read the protected folder. A program that writes a debug build's list, whose libraries can read the protected folder if the person allowed that build in | `trust_test` (`trust_is_for_one_library_at_one_path`, `a_config_that_moves_where_programs_are_found_has_nothing_of_datalibs_own`), each seen failing with the path, the id or the `binary_dir` check removed. The dialog and the wiring in `main.rs` are not run by any test |
| The desktop app's launch environment, which `open --env` or `launchctl setenv` chooses | Once there is a protected folder: the server starts with an empty environment but for language, time zone, `TMPDIR`, the user's name and Rust's logging (`protected::server_inherits`), with `PATH` the system's folders and `HOME` from the account database; the login shell is not run for its `PATH`. A release build ignores `DATALIB_HTTP_BIN` and `DATALIB_DOLTLITE_BIN` | Anything before the protected folder exists. The app itself: macOS's hardened runtime keeps `DYLD_*` out of a signed app, which we have not measured | `protected_test` (`the_server_inherits_only_how_to_write_text_and_the_clock`). Not run on macOS |
| An applet's own socket | Each applet listens on a unix socket in an owner-only directory under `/tmp`, which no web page can reach, and requires the secret in `system/applet-secret` (`datalib_env::secret_file`; `applets/src/gate.rs`) | A published applet that skips the check or hands the secret on | Measured on two real applets: `401` with what `ps` shows, `200` through the gateway. `applet_tests`; `gate_tests::every_applet_refuses_a_request_without_the_gateways_secret` starts every applet `datalib-applet` serves, and failed with the contacts applet's check taken off |

**`TMPDIR` only moves what follows it.** Rust's `temp_dir()` and Node's
`os.tmpdir()` do, and they are what Datalib's code and latchkey use. macOS's own
`mktemp` does not, with or without `-t`, even when it is run outside the app
(measured on macOS 26), so a custom step's shell script that calls it writes
outside the folder. Name the path instead: `mktemp "$TMPDIR/x.XXXXXX"`. A
visible Chromium keeps its `SingletonSocket` in macOS's temp dir at any `TMPDIR`
length (measured up to 94 bytes), which holds no library content.

**One Allow opens every app's data.** macOS's dialog names only the app asking,
not the folder. A freshly opened Terminal asked for Docker's group container and
was allowed. It then listed Datalib's protected container with no second dialog
(macOS 26.7.2). People click Allow for routine reasons (an agent's `docker`
command has brought the dialog up inside Claude), and each time the app asking,
and everything running inside it, can read a protected library until it quits.
An Apple-owned container was refused with no dialog at all. So the guard is only
as good as every Allow a person has given that app since it started.

### What is still open

These all put something from a protected library outside its folder:

- **The web view's other storage.** `~/Library/WebKit/com.imbue.datalib` holds
  what the UI puts in `localStorage`: display settings and which source groups
  are expanded, so some source ids. Not read, only named from the UI's source.
- **The map tiles it drew**, once the person turns OpenStreetMap on, in the store
  every library shares under `~/Library/Caches`. They say which areas were looked
  at, which OpenStreetMap was told already.
- **The names of its files, perhaps, through `mdfind`.** Spotlight's index holds
  nothing from the folder: a machine-wide `mdfind 'kMDItemFSName ==
  "*.doltlite_db"'` listed none of a real container's stores, and all 74 in a real
  `~/Datalib` (macOS 26.7.2). But `mdfind -onlyin <container>`, run from an agent's
  shell, listed 1,438 file names, so a scoped query does not only read the index.
  How it gets them is not known, nor whether it would for a program never let
  into the folder: that shell's app may have been allowed. The same query found
  files in a folder named `*.noindex`, so that name is not expected to stop it. To
  learn what Spotlight holds, query machine-wide, never with `-onlyin`.
- **A credential pasted into the wizard is on `latchkey`'s command line**,
  where `ps` shows it to any program on the machine, for the second `auth
  set` runs. It waits on a change in latchkey
  ([`latchkey.md`](latchkey.md) §"Credentials stay off command lines"). A
  request's credential is not: latchkey hands curl its arguments in a file
  with no name, which `latchkey_pinned_test` checks.
- **The fingerprint cache** is in `~/Library/Caches/datalib` on a Mac, shared by
  every library on the machine. It says which local files a source read. Read
  from source.

### What has not been shown

- All of this on a signed release. The measurements used dev builds, and the
  `ps` one an ad-hoc signature rather than a Developer ID.
- macOS's guard on `system/applet-secret` and `system/api-token` themselves.
  The scratch library was not in the group container, so the measurements above
  show where the secrets are and not that macOS keeps a program from them. The
  checks to run are in `tauri/README.md`, and they do not name these files yet.
- A real sign-in with `TMPDIR` in the folder. A visible Chromium launched by
  hand ran at that path length, but latchkey's Playwright did not run there.
- The Mac before version 15. The launcher page was drawn with stubbed state
  and only the version comparison has a test.

## What leaves the machine for Modal

An `embed` step whose params set `embed_on_modal_from_n_chunks` sends
the text of a source's chunks, and an `embed_images` step whose params
set `embed_on_modal_from_n_pictures` sends its pictures, to the person's
own [Modal](https://modal.com) account to be embedded on rented GPUs
([`embed_on_modal.md`](embed_on_modal.md)). This is the one
place Datalib hands a person's content to a service other than the one
it came from, so it gets its own section.

### What goes, and to whom

- **The text of every chunk the run owes, and nothing else**: the
  prompt for each chunk (its document's title and the chunk's text) and
  the prompt's hash. No file, path, store or credential of the library.
  What comes back is one vector per chunk, which goes into the inference
  cache as a local embed's would. Read from source:
  `embed_on_modal` in `datalib_step/lib/src/search_index.rs` writes
  `modal::request_line(hash, prompt)` and nothing else to the driver.
- **The pixels of every picture the run owes, and their hash.** The step
  decodes the picture here, turns it upright and scales it to what the
  model reads, about 800 by 800 pixels, and sends those pixels as a WebP
  made from them. Nothing else of the file goes, so not its EXIF, which in
  a phone's photo may name when and where it was taken, nor its name, nor
  the message or the album it came from. Read from source:
  `embed_on_modal` in `datalib_step/lib/src/embed_images.rs` writes
  `embed_pictures::request_line(hash, picture)` and nothing else, whose
  `ModelPicture` holds pixels alone; its test
  `nothing_of_a_file_but_its_pixels_is_sent` checks the line.
- **Only for a source that names a threshold, and only on a run that owes
  at least that many chunks or pictures.** Each step has its own, so
  sending a source's text does not send its pictures. Absent, nothing of the source leaves; a
  run under the threshold embeds here. The parameter is per source
  because that is where a person decides what may leave: a work Slack,
  maybe; their health data, never.
- **To Modal, as the person's processor**, under the person's own
  account and sign-in (`~/.modal.toml`, or `MODAL_TOKEN_ID` and
  `MODAL_TOKEN_SECRET`). Datalib never reads the token's value, copies
  it or stores it. The text or picture crosses Modal's TLS connection into a
  Sandbox that runs our own published `-cuda` image and lives for one
  slice of the run.

### What guards it

- **Off by default, per source, in the config the person writes.** Nothing
  in the wizard or the app turns it on; `datalib-pipeline check` refuses a value
  that is not a whole number, so a typo fails the check rather than
  sending everything (a misspelled name is refused too).
- **The driver is handed a named environment**
  (`datalib_env::Child::Modal`): what every child gets plus Modal's own
  variables, and no other secret the step holds. A sync's runner hands
  a step no `MODAL_*` variable, so under a sync the sign-in is
  `~/.modal.toml`, and a custom step or a package's is never handed a
  Modal token; like any program running as the person, it can still read
  that file. The sign-in error names only `modal setup`: naming the
  token's variables in `DATALIB_CHILD_ENV` instead would hand them to
  every child of the sync, applets and latchkey included.
- **The Sandbox has no network.** The driver creates each one with
  `blockNetwork`, so the code that reads the text or pictures can send them
  nowhere: the model is in the image, and they arrive and leave through the SDK's
  calls to Modal. Read from source and asserted against the fake SDK; not
  yet run on Modal.
- **The driver prints no prompt and no picture.** Its stderr, which goes to the step's
  log, says which slice ran where and how long it took. Read from
  source; no test greps the log for prompt text.
- **What is stored of the remote work is how much of it there was**: the
  vectors, the step's log, and the run's counts as metrics (chunks or pictures sent,
  Sandboxes and their seconds by GPU, an estimated cost). The log names
  each Sandbox by its id, so a run can be held against Modal's own list;
  no prompt and no job to resume are kept.
- **The SDK is pinned** by a lockfile with integrity hashes and no
  install scripts (`third-party/modal/runtime/`), like latchkey's.

### What is still open

- **What Modal keeps.** Whether Modal retains a Sandbox's files (the
  slice and its vectors are files in it) or logs after it ends, and for
  how long, has not been read from Modal's
  terms or measured. Until it is, treat anything sent as possibly kept
  by Modal under the person's account.
- **A driver killed outright leaves its Sandboxes running** until their
  15-minute limit; one stopped the ordinary way ends them first. Their
  input was already sent, so this costs GPU time, not privacy.
- **The image is pulled by tag**, `ghcr.io/imbue-ai/datalib:<version>-cuda`,
  not by digest: whoever can push that tag decides what code reads the
  text. The release attests the image, but the driver does not check the
  attestation.

### What has not been shown

- None of this has run against Modal: the tests stand a fake in for the
  SDK whose Sandboxes run locally.

## Other threats, briefly

These have guards in the tree and deserve the same treatment as the one
above. What was open when last checked is in
[`audits/2026-11-03_security.md`](audits/2026-11-03_security.md); read the
code before repeating it as current.

| threat | who | what guards it | start reading at |
|---|---|---|---|
| Something a person received runs script in the app. From there it could rewrite the config, whose step `command` runs any program | a stranger | Every served file but a PDF gets the sandbox policy (below), and keeps its type only if that type is on a short list; message bodies go through a sanitizer | `set_data_headers` in `http/src/embed.rs`, `ui/tests/e2e/document-sandbox.spec.ts`, [`chat-common/README.md`](../../datalib/backend/etl/chat-common/README.md) |
| A visitor to a library served on the web read-only changes what the next visitor sees, or runs a program through the config | anyone with the address | With `datalib-http --read-only` the server answers only the routes `READS` lists, to a caller holding the token too, and starts each applet with `--read-only` and keeps only those that print `DATALIB_APPLET_READY read_only`, whose gate answers only the routes each lists as reads. Both lists name what is allowed, so a route added later is refused until someone lists it. The search applet's `/sql` is left off, since a caller could keep a core busy with it | `http/src/read_only.rs`, `http_tests::read_only`; `applets/src/gate.rs`; `a_read_only_gateway_starts_only_an_applet_that_says_read_only` in `http/src/applets.rs` |
| A website drives the local server, or reads it through a DNS name of its own pointed at 127.0.0.1 | a website | A request without the API token, sent to a name that is not loopback (`localhost`, a name under `.localhost`, a loopback address) or listed in `DATALIB_ALLOWED_HOSTS`, is refused before any route; the one other exception, and why a request with the token may use any name, are in `allowed_hosts.rs`'s header. A per-process API token. A cross-site request is refused unless it is a navigation, and `/api/*`, `/metrics`, `/modules/*` and `/applet/*` refuse those too | `http/src/allowed_hosts.rs`, `http_tests::allowed_hosts`; `fetch_policy` and `only_from_this_site` in `http/src/auth.rs` |
| A link in a message tells its sender where you read it | a stranger | Every response the server sends carries `Referrer-Policy: no-referrer`, and a link the UI opens in a new window asks for `noreferrer` | `send_no_referrer` in `http/src/lib.rs`, `http_tests::referrer_policy` |
| A message's remote image tells its sender you read it | a stranger | Remote media is fetched only by a source's download, only for what an allow row covers (a URL, host, document or source), through the one guarded fetch: public addresses only, media only, each redirect judged again. The page loads a remote image only from the source's own copy, by its key, and never from its host | `remote_fetch/src/lib.rs`, `etl/web/src/remote_media.rs`, `ui/src/cards/sanitize.ts` |
| An address in a pull request's body gets the source's GitHub or GitLab credential | a stranger who writes a comment | An image uploaded to a body is fetched without an allow row, so its address is never fetched as written: GitLab's is turned into the API's route for that upload on gitlab.com, which latchkey signs, and GitHub's is looked up by its uuid in the API's HTML of the same body, where only an image on `private-user-images.githubusercontent.com` counts as its signed copy, fetched through `remote_fetch` with no credential. Any other address is remote media (above) | `upload` and `api_url` in `etl/providers/gitlab/src/ingest/uploads.rs`; `asset` and `signed_copies` in `etl/providers/github/src/ingest/uploads.rs` |
| The places map tells OpenStreetMap where your data is | OpenStreetMap, and anyone who reads its logs | A switch per library (`system/map_tiles.json`), off until a person turns it on, on the map or in *Manage › Settings*. While it is on, the server fetches the tiles of the area shown from tile.openstreetmap.org, which sees that area and the machine's IP address, building each URL from three numbers so that nothing a page writes picks the host, through the one guarded fetch with no cookie and no referrer. It keeps each tile as long as upstream's caching headers say it is current and then asks with its validators, so an area looked at again is not fetched again. The kept tiles are outside the library, in one store that every library and any other map app of ours shares, protected and encrypted libraries included, where any program running as you can read which areas were looked at: a small thing beside having sent them to OpenStreetMap. When upstream cannot be reached it serves the kept copy however old, unless upstream sent `must-revalidate` or `no-cache`, and asks again no sooner than 30 seconds later; it fetches no tile a map did not ask for. While it is off, the route refuses every tile before it reads the disk or the network, and the map draws the outlines the UI bundle carries | `http/src/map_tiles/`, `ui/src/cards/PlacesCard.ce.vue` |
| A crafted file or export breaks a sync or reaches SQL | a stranger | Values are bound and names quoted; where a parser's work is wrapped in `catching_panics`, a panic costs that one record, not the step | AGENTS.md §"Dynamic SQL needs a reason", `etl/src/run_problems.rs` |
| A crafted mail or PDF takes over the parser that reads it, in the docker image | a stranger | Nothing in the image runs as root: everything runs as uid 1000, which owns only the data root, the credential store and the demo, and cannot write the binaries. Reasoned, not measured: no exploit was tried | [`docker.md`](docker.md) § "Permissions and signals" |
| A secret reaches a log, an error or a child process | any of the above, or an accident | A child process gets a named environment, and an error carries only a safe form of a URL. The one exception is the server's runner, `datalib-pipeline serve`, which gets the server's environment but its token, its address and the protected-library flag, as it would from a terminal: it is the runner that hands each step only its named environment and the variables the step's params name, and a source added later may name any variable | `datalib/backend/env/src/lib.rs` (`inherit_for_runner`) |
| A link makes a card run code | a website, or a stranger who sent the link | A card's source is data, and names only a view or a component already in the library's store (below); opening a card never writes, and nothing a query says runs as code: the DACTAL frame has no `eval` and no `'unsafe-eval'` | [`cards.md`](cards.md) § "Card source", [`dactal.md`](dactal.md) caveat 5 |
| Datalib reports on you without saying so | us, or a dependency | Nothing we ship sends telemetry: every `latchkey` we start, or that a person runs from our launcher, has its usage count off. A check of the real package, not a scan for others | `latchkey_counting_test`, `README.md` §"Read this before you point an agent at it" |
| A source's text or pictures go to Modal without the person choosing it | us, by a bug | Only an `embed` step with `embed_on_modal_from_n_chunks` set, or an `embed_images` step with `embed_on_modal_from_n_pictures` set, sends anything, and only what it owes | § "What leaves the machine for Modal" above |
| A downloaded runtime or model is swapped | whoever controls the host | Every Bazel download, the runtime and CUDA module fetches and the embedding models are pinned by sha256; the docker image fetches nothing at run time (`DATALIB_NO_FETCH`) | [`runtime_fetch.md`](runtime_fetch.md) |
| A copy of a library is read: a backup, a cloud folder, a lost drive | whoever holds the copy | Nothing, for an ordinary library. An encrypted one (macOS, experimental) is an AES-256 disk image whose passphrase this Mac's Secure Enclave unseals only after Touch ID or the login password, or the recovery key the person kept. It guards nothing while the library is open | [`datalib/tauri/README.md`](../../datalib/tauri/README.md) §"An encrypted library" |
| A workflow lets an outsider's text or code run with a token or secret in reach: a PR title or branch name expanded into a `run:` line, a `pull_request_target` or `workflow_run` trigger that checks out a PR, a cache a release reads, a token left in a checkout | a stranger who opens a PR or an issue, through a mistake a writer made | `//tools:zizmor_test`, in `//:lint`, runs zizmor offline in its auditor mode, its strictest, over every workflow, local action and `dependabot.yml` and fails on any finding, so no `${{ }}` is written into a `run:` line, whatever its value; a planted `${{ github.event.issue.title }}` in a `run:` line failed it (measured). It stops no writer who means harm, who can add `# zizmor: ignore[...]` or turn an audit off in the same PR, and `--offline` skips the audits that need GitHub's API (a pinned hash not on the action's repository, an action version with a known advisory) | `tools/lint_workflows.py` |
| A step or an applet that should work offline sends a person's data somewhere: our code or a dependency calling home by mistake | us, or a dependency's author who did not set out to get round the hold | A step's or an applet's `network = "none"`, which Datalib writes for each of its own that fetches nothing, and which the runner or the gateway enforces with `sandbox-exec` (macOS, on by default), an AppContainer (Windows, on by default) or a seccomp filter (Linux, only with `DATALIB_STEP_SANDBOX=on`) that allows that process and its children only unix sockets (named pipes on Windows), refuses on Linux the calls that act on another process, and reports the refusals it sees in the step's problems or the server's log (on macOS, not those it drops after a few idle minutes; on Windows, none). It does not hold an entry that says `"any"` or nothing (an ingest, an embed, a package's step), nor the server and the runner themselves, nor, on Linux, a name lookup through a unix socket such as systemd-resolved's. **It does not stop a program set on getting out**, so it is no guard against a package's author or a dependency's that means harm: the held process can connect to any unix socket (the session bus, which can start a process outside the hold), and on macOS have `open` or `launchctl` start one. On Linux it can also write `config.toml` (an `[[applets]]` entry the server starts with the network); on a mac and on Windows it cannot (next row) | [`config_model.md`](config_model.md) §"What a step may reach: `network`", `datalib/backend/step_sandbox/src/lib.rs`, `step_sandbox_unittests` |
| A step or an applet changes what the library runs, or files outside the library: a bug, or a dependency's author | us, or a dependency's author | On a mac, every step and applet runs under a `sandbox-exec` profile that lets it write its library, the temp folder, Datalib's cache folders and Metal's cache of compiled shaders (one that every program outside an app bundle shares), and not `config.toml`, `system/bin`, `system/packages`, the supervisor's store or the server's token and secret; a step may not read the token or the gateway's secret. A refused write fails with "Operation not permitted", and is a `write_refused` problem unless macOS drops the report, as it does for the first 8 refusals by a program not Apple's after a few idle minutes, so a needed path shows up and the list can be widened. On Windows a lowered integrity level or an AppContainer holds the same writes, with nothing reported, and an offline process also reads nothing outside its library, Datalib's folders, Windows and Program Files. Nothing on Linux. Elsewhere reads outside the library are not held | [`config_model.md`](config_model.md) §"What a step may write, on a mac", `datalib/backend/step_sandbox/src/library.rs`, `step_sandbox_unittests` (run on a mac, and on Windows by `windows.yml`), [`windows.md`](windows.md) §"The sandbox" |
| Anything in a library reaches the network or writes outside the library while the person has said it must not | us, or a dependency's author | Lockdown's two switches in the desktop app on a mac start the server, and so everything it runs, under one `sandbox-exec` profile: one switch refuses every connection that leaves the machine, the other every write outside the library but to Metal's cache of compiled shaders and the shared map tiles. A page can ask to change one but only a native dialog changes it. While either is on, no step has its own profile (macOS starts no sandbox inside one), so inside the library a step may write `config.toml`. Nothing on Linux or Windows | [`datalib/tauri/README.md`](../../datalib/tauri/README.md) §"Lockdown", `datalib/tauri/src/lockdown.rs`, `//datalib/tauri:lockdown_test` |
| A person's data lands in this public repo | us, by accident | A rule, not a check | AGENTS.md §"Real data stays out of the repo" |

**A PDF is the one file served without the sandbox.** `set_data_headers`
leaves the policy off `application/pdf`, because the sandbox turns off the
browser's PDF viewer (`a_pdf_is_the_one_shown_type_without_the_sandbox` in
`embed.rs`). A PDF a stranger sent is then opened from the app's origin,
with the session cookie, and the viewer is what stands between it and the
app. The viewer is not a page of that origin: Chromium draws a PDF in an
extension's frame, Firefox in pdf.js with the PDF's own scripts in a
sandbox of their own, and Safari with PDFKit. That is reasoned from how
those browsers are built; no hostile PDF has been tried. What it leaves
open:

- **A hole in the browser's viewer.** We take that on as every site that
  shows a PDF does.
- **A link in the PDF that the person clicks.** Nobody has checked what
  `Sec-Fetch-Site` a browser sends for it. If it is `same-origin`,
  `only_from_this_site` lets it through to a `GET` that does more than
  read, such as `/api/packages`.

**A component is code, and runs in the app's page.** A card's source is
data, but a component it names (`comp.<namespace>.<name>`) is a
JavaScript module the page imports from `/modules/<hash>` and runs in the
app's origin, with the session (`ui/src/cards/frontendRegistry.ts`).
`/modules/` serves only what is in the library's component store,
`system/frontend/`, and three things put a module there:

1. `PUT /api/lib/<name>`, which writes into the `user` namespace and needs
   the API token: a person, or an agent they handed the token to.
2. An applet the config names, which writes its own namespace when the
   gateway starts it with `--frontend-dir`: Datalib's own, or one from a
   package the person added.
3. Any program that can write in the library's folder.

A stranger has none of these. A link can only name a component already in
the store, by its exact name, and opening it writes nothing. Nothing else
the server answers runs as script: the only JavaScript it serves is what is
built into the binary (the app's bundle, the DACTAL page's scripts) and
`/modules/`, and everything a sender, a service or an applet chose goes out
through `set_data_headers`, under which a script's type becomes
`application/octet-stream`. So a component is trusted as much as whoever
wrote it, and the open case is a package's component, which is code a
person chose to install (§ "Who we guard against"). Read from source.

Two guards were considered against script from outside and not built:

- **Letting only the bearer token, and never the page's cookie, change a
  step's `command`.** It limits what the next script bug could do rather
  than preventing one, and it costs the config editor its command
  editing. Revisit it if another such bug turns up.
- **Running a component in a sandboxed frame.** A stranger cannot put
  one in the store (above), so the frame would contain only code a person
  or a package they installed wrote. Revisit it with packages.
