# Running Datalib in Docker

The container is the cautious way to try Datalib. It sees only the
folders you mount into it, so the binaries never touch your host, and
neither do the credentials you give them. The image is
`ghcr.io/imbue-ai/datalib`, built for Linux on x86_64 and arm64, and it
runs on macOS and Linux under Docker Desktop, Docker Engine, or Colima.

It ships with a small demo data library already synced — two dozen
sources of Star Trek: TNG-themed fixture data — so you can see the app
before you hand it anything of yours.

## The short version

Generate a token, start the demo, open it — on macOS, in one go:

```sh
export DATALIB_TOKEN=$(openssl rand -hex 16)
docker run -d --rm --name datalib-demo \
  -p 127.0.0.1:8731:8731 -e DATALIB_TOKEN \
  ghcr.io/imbue-ai/datalib@sha256:d8c0c70fc4924f2d1ebf45dd17bf94e3efd34c2309d30e7d92035d4b0485c4d9 datalib-http /opt/datalib/demo &&
  sleep 3 && open "http://127.0.0.1:8731/?token=$DATALIB_TOKEN"
```

`docker rm -f datalib-demo` when you're done. On Linux, swap `open` for
`xdg-open`.

Four details are worth carrying into anything you write yourself:

- **`-e DATALIB_TOKEN` deliberately has no `=value`.** That is Docker's
  passthrough form — it takes the value from your environment. The
  token never reaches a command line, so it stays out of your shell
  history and out of anyone else's `ps` output. Writing
  `-e DATALIB_TOKEN=hunter2` puts it in both.
- **The URL is in double quotes.** `?` is a glob character in zsh, so
  an unquoted URL dies with `no matches found` before the browser
  opens — and the container is already running by then, which makes it
  look like the server failed when it didn't.
- **`-p 127.0.0.1:8731:8731`, not `-p 8731:8731`.** The host-side
  address is the whole reason nobody else on your network can read the
  data; without it Docker publishes on every interface. And a bare
  `-p 8731` is different again — it picks a random host port, so the
  URL above would point at nothing.
- **`@sha256:…`, not `:latest`.** A digest names one exact build, the
  one this page was checked against. A tag such as `:latest` or a version
  is only a label, which someone with access to the registry could point
  at something else. This page moves to the new digest after each release.

Everything below is that same command unpacked, plus how to point
Datalib at data of your own. Every shell block in sections 1 and 2 is
run against each release image as written; the one above (its `open`
is macOS-only) and section 3 are not.

Set a few variables once, in the shell you'll use for the rest of this
page:

<!-- doc-test: setup -->
```sh
IMG=ghcr.io/imbue-ai/datalib@sha256:d8c0c70fc4924f2d1ebf45dd17bf94e3efd34c2309d30e7d92035d4b0485c4d9
PORT=8731                        # host port the web UI will be on
TOKEN="$(openssl rand -hex 16)"  # the API token; the URL below carries it
DATA_ROOT="$HOME/datalib-docker" # where your own data will go (step 2)
MBOX="$HOME/backups/Takeout/Mail/All mail Including Spam and Trash.mbox"
```

<!-- doc-test: run pull -->
```sh
docker pull "$IMG"
```

## 1. Try the demo

The demo library lives inside the image at `/opt/datalib/demo`. Serve
it:

<!-- doc-test: run demo-serve -->
```sh
docker run -d --name datalib-demo \
  -p "127.0.0.1:$PORT:8731" \
  -e DATALIB_TOKEN="$TOKEN" \
  "$IMG" datalib-http --no-open /opt/datalib/demo
echo "http://127.0.0.1:$PORT/?token=$TOKEN"
```

Open the URL it prints. The token in it is the app's API key, the same
way a Jupyter server's URL carries one; your browser trades it for a
cookie on the first load. The port is published on loopback only, so
nothing else on your network can reach it.

You are looking at the crew of the Enterprise's mail, chats, texts,
calls, notes, calendars, contacts, PDFs and more, from two dozen
sources, all in one grid. The sources that read files on disk read
them again when you sync. The ones that stand in for a web service
(Slack, Notion, GitHub and the like) cannot reach it, so their
downloads are turned off and they keep what they already hold, as a
source of yours does once its export is gone. The contacts app
already knows a few of the crew, with Picard marked as you, so
`from:me` and the person chips work; most of the people in the grid are
linked to nobody yet, for you to try linking. The Annotations app holds
Picard's labels, stars and comments. Search by words and by
meaning both work right away: the image was built with every step run,
the embeddings included. To sync from the command line, the same as
**Sync everything** on the Manage tab:

<!-- doc-test: run demo-index -->
```sh
docker exec datalib-demo datalib-pipeline sync /opt/datalib/demo/config.toml
```

Every store in the library is a database you can query, from inside
the container or from any other one with the folder mounted:

<!-- doc-test: run demo-sql -->
```sh
docker exec datalib-demo datalib-doltlite -readonly \
  /opt/datalib/demo/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite \
  "SELECT provider, count(*) FROM datalib_nodes GROUP BY 1;"
```

When you're done:

<!-- doc-test: run demo-stop -->
```sh
docker rm -f datalib-demo
```

## 2. Your own data, from a file on disk

The first real source to try is one that needs no credentials: an
export you already have. This walkthrough uses a Gmail `.mbox` from
[Google Takeout](getting_your_data.md#google-takeout), at the `MBOX`
path you set above; any of the file-backed sources in
[`all_sources.toml`](config_examples/all_sources.toml) works the same
way.

The container gets exactly two folders: your data root, read-write,
and the folder holding the export, read-only at `/import`. Write the
config first:

<!-- doc-test: run own-config -->
```sh
mkdir -p "$DATA_ROOT"
cat > "$DATA_ROOT/config.toml" <<EOF
[[programs]]
command = "datalib-step"
verbs = ["reset", "prepare", "compact", "collect", "check"]

[[locks]]
name = "index"
slots = 2

[[locks]]
name = "embedder"
slots = 1

[[groups]]
id = "gmail"
name = "Gmail (Takeout)"
type = "email"

[[steps]]
id = "gmail/ingest"
command = "datalib-step run ingest email"
network = "any"
[steps.params.mbox]
path = "/import/$(basename "$MBOX")"
account_id = "you@gmail.com"
display_name = "You"
email_address = "you@gmail.com"
is_personal = true

[[steps]]
id = "gmail/render_markdown"
command = "datalib-step run render_markdown email"
network = "none"
inputs = ["gmail/ingest"]
reads = "pinned"
[steps.params]
outlink_format = "gmail"

[[groups]]
id = "unified_grid_and_search_index"

[[steps]]
id = "unified_grid_and_search_index/unified_grid_and_search_index"
command = "datalib-step run unified_grid_and_search_index"
network = "none"
inputs = ["*/render_markdown"]
reads = "pinned"
locks = ["index"]

[[steps]]
id = "gmail/embed"
command = "datalib-step run embed email"
network = "any"
inputs = ["unified_grid_and_search_index/unified_grid_and_search_index"]
reads = "files"
locks = ["embedder"]

[[applets]]
group = "unified_grid_and_search_index"
id = "unified_grid_and_search_index"
command = "datalib-applet unified_grid_and_search_index"
network = "any"
EOF
if [ "$(uname)" = Linux ] && [ "$(id -u)" != 1000 ]; then
  docker run --rm --user 0 --entrypoint chown -v "$DATA_ROOT:/data" "$IMG" -R 1000:1000 /data
fi
```

The container runs as uid 1000, not as root, so the folder has to be
writable by uid 1000. On macOS, Docker Desktop takes care of that, and
so does being the first user on a Linux machine, which is uid 1000.
Anywhere else the last three lines hand the folder over, using the image
itself, so no `sudo` is needed.

There is no `data_root` line: it defaults to the folder the config is
in, which inside the container is `/data`. Ingest, render and index:

<!-- doc-test: run own-ingest -->
```sh
docker run --rm \
  -v "$DATA_ROOT:/data" \
  -v "$(dirname "$MBOX"):/import:ro" \
  "$IMG" datalib-pipeline sync /data/config.toml
```

The `embed` step embeds every message for semantic search, which on a
laptop CPU takes roughly five to ten minutes per thousand messages. It
is resumable: Ctrl-C, run the same command again, and it picks up where
it stopped. Then serve it, mounting the export again so **Sync
everything** in the app can re-read it:

<!-- doc-test: run own-serve -->
```sh
docker run -d --name datalib \
  -p "127.0.0.1:$PORT:8731" \
  -e DATALIB_TOKEN="$TOKEN" \
  -v "$DATA_ROOT:/data" \
  -v "$(dirname "$MBOX"):/import:ro" \
  "$IMG" datalib-http --no-open /data
echo "http://127.0.0.1:$PORT/?token=$TOKEN"
```

Everything the pipeline wrote is in `$DATA_ROOT` on your machine, in
the layout the [first-time guide](first_time_user.md#4-run-the-sync)
describes. Query it without the server running at all:

<!-- doc-test: run own-sql -->
```sh
docker run --rm -v "$DATA_ROOT:/data" "$IMG" datalib-doltlite -readonly \
  /data/unified_grid_and_search_index/unified_grid_and_search_index/db.sqlite \
  "SELECT provider, count(*) FROM datalib_nodes GROUP BY 1;"
```

<!-- doc-test: run own-stop -->
```sh
docker rm -f datalib
```

On a Linux host the files the container writes are owned by uid 1000,
which is you if you are the machine's first user; otherwise edit
`config.toml` with `sudo`. Docker Desktop on macOS maps them to your
user. A data root an earlier image wrote as root works again after the
same `chown` as above, and the container says so when it starts.

## 3. Live sources: credentials inside the container (no one's tested this)

A web source such as Slack, Claude.ai or Gmail authenticates through
[latchkey](https://github.com/imbue-ai/latchkey), which the image
includes. Its credential store is one more folder you mount, and the
container generates the key that encrypts it on first use and keeps
that key in the same folder. So the folder is worth exactly what the
credentials in it are worth: keep it mode 700, and treat it like a
file of passwords, because that is what it is.

```sh
LATCHKEY_DIR="$HOME/.datalib-docker/latchkey"
mkdir -p "$LATCHKEY_DIR" && chmod 700 "$LATCHKEY_DIR"
if [ "$(uname)" = Linux ] && [ "$(id -u)" != 1000 ]; then
  docker run --rm --user 0 --entrypoint chown -v "$LATCHKEY_DIR:/root/.latchkey" "$IMG" -R 1000:1000 /root/.latchkey
fi
```

On Linux, unless you are uid 1000, the key the container writes there
is then readable only with `sudo`, which the `re-encrypt` below needs.

Credentials you paste go in directly. For Claude.ai, copy the
`sessionKey` cookie as described in
[getting your data](getting_your_data.md#claude), then:

```sh
docker run --rm -v "$LATCHKEY_DIR:/root/.latchkey" "$IMG" \
  latchkey services register claude-ai --base-api-url=https://claude.ai/
pbpaste | docker run --rm -i -v "$LATCHKEY_DIR:/root/.latchkey" "$IMG" \
  sh -c 'latchkey auth set claude-ai -H "Cookie: sessionKey=$(cat)"'
```

The browser login flows (`latchkey auth browser slack`, `google-gmail`,
`github`, `fastmail`, `chatgpt`) cannot run inside the container, which has no
browser. Run them on your host with the `latchkey` a Datalib install
puts on your `PATH` ([the first-time guide](first_time_user.md#1-install-the-tools-and-make-a-data-root-here-its-datalib)),
then re-encrypt the result into the container's store. The first
container run against the folder creates its key; the re-encrypt reads
that key from standard input:

```sh
docker run --rm -v "$LATCHKEY_DIR:/root/.latchkey" "$IMG" latchkey auth list
latchkey auth browser slack
latchkey auth re-encrypt "$LATCHKEY_DIR" --services slack \
  < "$LATCHKEY_DIR/encryption_key"
docker run --rm -v "$LATCHKEY_DIR:/root/.latchkey" "$IMG" latchkey auth list
```

The last line should show `slack` as valid. Add the source to
`$DATA_ROOT/config.toml` (the
[first-time guide](first_time_user.md#3-configuration) and
[`all_sources.toml`](config_examples/all_sources.toml) have every
source's entry), then sync with the credential store mounted read-only:

```sh
docker run --rm \
  -v "$LATCHKEY_DIR:/root/.latchkey:ro" \
  -v "$DATA_ROOT:/data" \
  "$IMG" datalib-pipeline sync /data/config.toml
```

Add the same `-v "$LATCHKEY_DIR:/root/.latchkey:ro"` to the
`datalib-http` command in step 2 and **Sync everything** in the app
works too.

## With an NVIDIA GPU

Search by meaning embeds every chunk of your data once, which takes
hours on a CPU. On a Linux machine with an NVIDIA GPU, run the `-cuda`
variant of the image instead: the same image plus NVIDIA's cuBLAS and
Datalib's CUDA module, x86_64 only. It needs NVIDIA's driver and the
NVIDIA Container Toolkit on the host, and `--gpus all` on every `docker
run`. Each release publishes its digest beside the plain image's:

```sh
IMG=ghcr.io/imbue-ai/datalib@$(curl -fsSL https://github.com/imbue-ai/datalib/releases/latest/download/docker-image-cuda.digest)
echo '{"hash": "h", "prompt": "hello"}' \
  | docker run --rm -i --gpus all "$IMG" datalib-step embed-prompts > /dev/null
```

The second command embeds one line and says on stderr what it ran on:
`embedding on CUDA0` on a GPU. Without one it says why the module did
not load and runs on the CPU, as the plain image does. Everything else
on this page works the same with this `$IMG` and `--gpus all` added.
No release machine has a GPU, so unlike sections 1 and 2 this is not
run against each release. Releases after v0.54.1 publish the variant.

The CUDA pieces are NVIDIA's, and their use is governed by NVIDIA's CUDA
Toolkit license rather than Datalib's MIT license; the image carries the
notice beside them (`/opt/datalib/licenses/CUDA-NOTICE.md`), with
NVIDIA's own license text for each.

Both images carry the embedding model search by meaning uses, Google's
EmbeddingGemma. It is governed by the [Gemma Terms of
Use](https://gemma.ai/resources/terms/), not Datalib's MIT license, and
its use is subject to the restrictions in those terms, which include
the [Gemma Prohibited Use Policy](https://gemma.ai/resources/prohibited-use/).
The notice is beside the model, at `/root/.cache/qmd/models/NOTICE`.

## Checking who built the image

The digest says which image you run, and this page names the one the
release made. To see for yourself that an image was built by Datalib's
release workflow from a release's own commit, ask for its *build
provenance attestation*, a statement that workflow signed when it
pushed the image. You need GitHub's CLI, `gh`, signed in to any
account, and the release tag (its version):

```sh
tag=v0.55.0
gh attestation verify "oci://$IMG" -R imbue-ai/datalib \
  --signer-workflow imbue-ai/datalib/.github/workflows/release.yml \
  --source-ref "refs/tags/$tag"
```

The attestation is also stored next to the image on ghcr.io, so adding
`--bundle-from-oci` reads it from there rather than from GitHub. Check
the digest you run, as `$IMG` does: given a tag, `gh` checks whatever
image the tag points at when you ask. Images up to v0.54.1 carry no
attestation. The check says where the image came from, not that the
code in it is good.

## What the container can see

| Host path | In the container | Mode | Holds |
|---|---|---|---|
| `$DATA_ROOT` | `/data` | read-write | `config.toml`, one folder per source, the indexes, the server's own state |
| an export's folder | `/import` | read-only | whatever a file-backed source reads; the name is a convention, not a requirement |
| `$LATCHKEY_DIR` | `/root/.latchkey` | read-write to add a credential, read-only to sync | latchkey's encrypted store and the key that opens it |

Nothing else. In particular, don't mount your home directory, and don't
run the container with `--privileged`; the point of the container is
that the blast radius of a bad day is the folders in this table.

The image bundles the search model and the Node runtime latchkey runs
on, so it fetches nothing at run time. Building the image yourself is
covered in `docs/dev/docker.md` in the repo.
