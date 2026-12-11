"""lint_repo.py's checks on what can be misspelled: checks 11, 19, 20, 23, 24, 25, 26, 27 and 28."""

from __future__ import annotations

import unittest

from lint_repo import (
    cargo_crate_problems,
    checkout_token_settings,
    duplicate_sql_names,
    floating_images,
    floating_npx,
    interned_outside_kinds_rs,
    reader_grant_problems,
    release_grant_problems,
    release_key_problems,
    server_step_program_problems,
    sqlite_bypasses,
    step_program_mentions,
    ui_code_sinks,
    unliteral_opens,
    wrong_for_doltlite,
)


class ReaderWheelGrantsTest(unittest.TestCase):
    """The workflow that publishes to PyPI answers to the release's rules."""

    GOOD = """\
jobs:
  wheels:
    steps:
      - uses: bazel-contrib/setup-bazel@abc # 0.19.1
        with:
          bazelisk-cache: false
          disk-cache: false
          repository-cache: false
          external-cache: false
      - run: scripts/release/stage_reader_wheels.sh out
  publish:
    permissions:
      id-token: write
    steps:
      - uses: actions/download-artifact@abc # v8
        with:
          path: ${{ runner.temp }}/wheels
      - uses: pypa/gh-action-pypi-publish@abc # v1
"""

    def test_the_real_shape_passes(self) -> None:
        self.assertEqual(reader_grant_problems(self.GOOD), [])

    def test_a_build_cannot_hold_the_publish_grant(self) -> None:
        text = self.GOOD.replace(
            "  wheels:\n", "  wheels:\n    permissions:\n      id-token: write\n"
        )
        self.assertEqual(
            reader_grant_problems(text), ["job wheels grants id-token: write"]
        )

    def test_the_publish_job_cannot_build(self) -> None:
        text = self.GOOD.replace(
            "      - uses: pypa/", "      - run: bazel build //x\n      - uses: pypa/"
        )
        problems = reader_grant_problems(text)
        self.assertEqual(len(problems), 1)
        self.assertIn("runs a build", problems[0])

    def test_it_reads_no_cache(self) -> None:
        text = self.GOOD.replace("disk-cache: false", "disk-cache: true")
        self.assertEqual(
            reader_grant_problems(text),
            ["a release reads no cache: setup-bazel needs disk-cache: false"],
        )

    def test_uv_keeps_no_cache_either(self) -> None:
        """setup-uv turns its cache on for a PR by default."""
        step = "      - uses: astral-sh/setup-uv@abc # v10\n"
        text = self.GOOD.replace("      - run: scripts", step + "      - run: scripts")
        self.assertEqual(
            reader_grant_problems(text),
            ["a release reads no cache: setup-uv needs enable-cache: false"],
        )


class FloatingNpxTest(unittest.TestCase):
    def test_every_runner_and_spelling_without_an_exact_version_is_refused(
        self,
    ) -> None:
        """Each of these got past the check's first pattern."""
        for line in [
            "npx --yes latchkey auth set slack",
            "npx -y latchkey@latest auth browser slack",
            "npx -y latchkey@3 auth list",
            "pnpm dlx latchkey auth list",
            "bunx latchkey auth list",
            "bun x latchkey auth list",
            "npm exec latchkey -- auth list",
            "npm exec -- latchkey auth list",
            "yarn dlx latchkey auth list",
            "npx -y -p latchkey latchkey auth list",
            "npx --package=latchkey@next latchkey curl https://slack.test",
            "npx -y latchkey",
            "run: npx -y latchkey auth list",
        ]:
            with self.subTest(line=line):
                self.assertTrue(floating_npx(line))

    def test_an_exact_version_or_the_pin_as_a_placeholder_passes(self) -> None:
        for line in [
            "npx -y latchkey@3.21.0 auth list",
            "npx -y latchkey@<LATCHKEY_VERSION> auth clear -y",
            'cmd = f"npx -y latchkey@{LATCHKEY_VERSION} auth list"',
            'npx -y "latchkey@${LATCHKEY_VERSION}" auth list',
            "npx -y -p latchkey@3.21.0 latchkey auth list",
            "yarn dlx latchkey@3.21.0 auth list",
            "latchkey auth browser slack",
            "npx -y vite build",
            "pnpm exec vue-tsc",
        ]:
            with self.subTest(line=line):
                self.assertFalse(floating_npx(line))

    def test_a_mention_in_a_backtick_span_is_prose(self) -> None:
        self.assertFalse(
            floating_npx("Docs said to run bare `npx -y latchkey` (no version).")
        )
        self.assertTrue(floating_npx("Run `npx -y latchkey auth list` to see them."))


class WorkflowTokenTest(unittest.TestCase):
    def test_a_checkout_says_what_it_does_with_the_token(self) -> None:
        text = """
steps:
  - uses: actions/checkout@abc # bare
  - run: echo persist-credentials: false
  - uses: actions/checkout@abc
    with:
      fetch-depth: 0
      persist-credentials: false
  - uses: actions/checkout@abc
    with:
      persist-credentials: true
"""
        self.assertEqual(
            [setting for _, setting in checkout_token_settings(text)],
            [None, "false", "true"],
        )

    GOOD = """
permissions:
  contents: read

jobs:
  runtime:
    runs-on: x
    steps:
      - run: bazel build //...
  publish-release:
    permissions:
      contents: write  # upload
  macos-app-sign:
    permissions:
      contents: read
      id-token: write
    steps:
      # no bazel here
      - uses: actions/download-artifact@abc # v8
        with:
          name: macos-app-compiled
          path: ${{ runner.temp }}/macos-app-compiled
      - run: python3 -I scripts/release/unpack_compiled_app.py x datalib/tauri
      - run: ./datalib/tauri/build-signed-app.sh sign
  docker-image:
    permissions:
      contents: read
      packages: write
  docker-image-cuda:
    permissions:
      contents: read
      packages: write
  docker-publish:
    permissions:
      contents: read
      packages: write
  docker-publish-cuda:
    permissions:
      contents: read
      packages: write
  attest:
    permissions:
      contents: read
      id-token: write
      attestations: write
      packages: write
"""

    def test_the_table_passes(self) -> None:
        self.assertEqual(release_grant_problems(self.GOOD), [])

    def test_a_write_default_is_refused(self) -> None:
        """The shape #1602 and earlier shipped: every build job inherited it."""
        text = self.GOOD.replace("contents: read\n\njobs", "contents: write\n\njobs")
        self.assertEqual(
            release_grant_problems(text),
            ["the workflow's default grants contents: write"],
        )

    def test_write_on_a_build_job_is_refused(self) -> None:
        text = self.GOOD.replace(
            "    runs-on: x\n",
            "    permissions:\n      contents: write\n    runs-on: x\n",
        )
        self.assertEqual(
            release_grant_problems(text), ["job runtime grants contents: write"]
        )

    def test_the_signing_grant_on_the_compile_job_is_refused(self) -> None:
        """id-token reaches every step's environment, so a build script could mint the Vault token."""
        text = self.GOOD.replace(
            "  runtime:\n",
            "  macos-app-compile:\n    permissions:\n      id-token: write\n",
        )
        self.assertEqual(
            release_grant_problems(text),
            ["job macos-app-compile grants id-token: write"],
        )

    def test_attesting_from_a_build_job_is_refused(self) -> None:
        """A build script there could sign bytes of its own as this workflow."""
        text = self.GOOD.replace(
            "    runs-on: x\n",
            "    permissions:\n      id-token: write\n      attestations: write\n    runs-on: x\n",
        )
        self.assertEqual(
            release_grant_problems(text),
            [
                "job runtime grants attestations: write",
                "job runtime grants id-token: write",
            ],
        )

    def test_a_build_in_a_job_holding_a_grant_is_refused(self) -> None:
        for command in [
            "bazel build //x",
            "cargo build --release",
            "pnpm exec tauri build",
            "./b/build-signed-app.sh compile",
        ]:
            with self.subTest(command=command):
                text = self.GOOD.replace("build-signed-app.sh sign", command)
                self.assertEqual(len(release_grant_problems(text)), 1)
                self.assertIn("runs a build", release_grant_problems(text)[0])

    def test_a_publish_job_that_lost_its_grant_is_refused(self) -> None:
        """A tag is the first thing that would run it, and it would cost the release."""
        text = self.GOOD.replace(
            "  publish-release:\n    permissions:\n      contents: write  # upload\n",
            "  publish-release:\n    runs-on: x\n",
        )
        self.assertEqual(
            release_grant_problems(text),
            ["job publish-release needs contents: write to do its work"],
        )

    def test_a_job_that_used_to_publish_may_not_write_to_a_release(self) -> None:
        """One job writes, so an upload cannot race the check before publishing."""
        text = self.GOOD.replace(
            "  runtime:\n",
            "  publish-tarballs:\n    permissions:\n      contents: write\n  runtime:\n",
        )
        self.assertEqual(
            release_grant_problems(text),
            ["job publish-tarballs grants contents: write"],
        )

    def test_an_artifact_downloaded_over_the_checkout_is_refused(self) -> None:
        """It would replace the script a later step runs, with no tar involved."""
        for path in [
            "",
            "          path: datalib/tauri\n",
            "          path: ${{ github.workspace }}/x\n",
        ]:
            with self.subTest(path=path):
                text = self.GOOD.replace(
                    "          path: ${{ runner.temp }}/macos-app-compiled\n", path
                )
                problems = release_grant_problems(text)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("not under runner.temp", problems[0])

    def test_the_signing_job_never_unpacks_with_tar(self) -> None:
        """An unfiltered tar replaced build-signed-app.sh and the Tauri CLI, measured on bsdtar."""
        for command in [
            "tar -C datalib/tauri -xzf x.tar.gz",
            "tar xzf x.tar.gz",
            "tar --extract -xf x.tar",
        ]:
            with self.subTest(command=command):
                text = self.GOOD.replace(
                    "      - run: ./datalib/tauri/build-signed-app.sh sign\n",
                    f"      - run: {command}\n      - run: ./datalib/tauri/build-signed-app.sh sign\n",
                )
                problems = release_grant_problems(text)
                self.assertTrue(
                    any("unpacks with tar" in p for p in problems), problems
                )

    def test_the_signing_job_must_use_the_checked_unpack(self) -> None:
        text = self.GOOD.replace(
            "      - run: python3 -I scripts/release/unpack_compiled_app.py x datalib/tauri\n",
            "",
        )
        self.assertEqual(
            release_grant_problems(text),
            [
                "job macos-app-sign must unpack through scripts/release/unpack_compiled_app.py"
            ],
        )

    def test_a_release_names_no_remote_cache(self) -> None:
        """Bazel verifies no hit, so a cache `main` can write would decide what a release ships."""
        for line in [
            "      - run: bazel build --config=buildbuddy-release //x",
            "      - run: bazel build --remote_cache=grpcs://x //x",
            "      - run: cat > .bazelrc.user",
            "      - uses: actions/cache@abc",
            "      - run: docker buildx build --cache-from type=gha,scope=x ctx",
            "        env:\n          K: ${{ secrets.BUILD_BUDDY_RELEASE_API_KEY }}",
        ]:
            with self.subTest(line=line):
                text = self.GOOD.replace("      - run: bazel build //...", line)
                problems = release_grant_problems(text)
                self.assertEqual(len(problems), 1, problems)
                self.assertIn("a release reads no cache", problems[0])

    def test_the_release_orgs_key_stays_in_the_environment_main_alone_may_use(
        self,
    ) -> None:
        """As a plain repository secret, a workflow on any branch could name it."""
        key = "      - run: x\n        env:\n          K: ${{ secrets.BUILD_BUDDY_RELEASE_API_KEY }}\n"
        outside = "jobs:\n  test:\n    runs-on: x\n    steps:\n" + key
        self.assertEqual(
            release_key_problems(outside),
            [
                "job test names BUILD_BUDDY_RELEASE_API_KEY outside the main-ci environment"
            ],
        )
        inside = (
            "jobs:\n  test:\n    runs-on: x\n"
            "    environment: ${{ github.event_name == 'push' && 'main-ci' || '' }}\n"
            "    steps:\n" + key
        )
        self.assertEqual(release_key_problems(inside), [])
        self.assertEqual(release_key_problems("jobs:\n  test:\n    runs-on: x\n"), [])

    def test_a_third_party_image_is_pinned_by_digest(self) -> None:
        """Whoever controls a moved tag runs code in a job that can push the image."""
        text = """
# image=mirror.gcr.io/moby/buildkit:latest in a comment is fine
driver-opts: image=mirror.gcr.io/moby/buildkit:v1@sha256:abc
image: mirror.gcr.io/tonistiigi/binfmt:latest
driver-opts: image=mirror.gcr.io/moby/buildkit:v1
image: ghcr.io/imbue-ai/datalib_devcontainer:latest
"""
        self.assertEqual(
            floating_images(text),
            [
                "mirror.gcr.io/tonistiigi/binfmt:latest",
                "mirror.gcr.io/moby/buildkit:v1",
            ],
        )

    def test_a_comment_may_say_why_there_is_no_cache(self) -> None:
        text = self.GOOD.replace("# no bazel here", "# no BuildBuddy, no .bazelrc.user")
        self.assertEqual(release_grant_problems(text), [])

    def test_an_action_that_caches_says_it_does_not(self) -> None:
        """A tag's mac legs restored what `main`'s daily latchkey-auth saved; bazel checks no tree in it."""
        clean = self.GOOD.replace(
            "      - run: bazel build //...",
            "      - uses: bazel-contrib/setup-bazel@abc\n"
            "        with:\n"
            "          bazelisk-cache: false\n"
            "          disk-cache: false\n"
            "          repository-cache: false\n"
            "          external-cache: false\n"
            "      - uses: docker/setup-qemu-action@abc\n"
            "        with:\n"
            "          cache-image: false\n"
            "      - uses: docker/setup-buildx-action@abc\n"
            "        with:\n"
            "          cache-binary: false",
        )
        self.assertEqual(release_grant_problems(clean), [])
        for setting, action in [
            ("repository-cache", "setup-bazel"),
            ("cache-image", "setup-qemu-action"),
            ("cache-binary", "setup-buildx-action"),
        ]:
            expected = [f"a release reads no cache: {action} needs {setting}: false"]
            with self.subTest(setting=setting):
                turned_on = clean.replace(f"{setting}: false", f"{setting}: true")
                self.assertEqual(release_grant_problems(turned_on), expected)
                left_out = clean.replace(f"          {setting}: false\n", "")
                self.assertEqual(release_grant_problems(left_out), expected)


class LiteralOpenTest(unittest.TestCase):
    def test_a_url_or_a_bare_filename_is_refused(self) -> None:
        for source in [
            'SqliteConnectOptions::from_str(&format!("sqlite://{}", p.display()))',
            'pool.connect(&format!("sqlite://{}?mode=ro", p.display()))',
            'from_str(&format!(\n    "sqlite://{}",\n    p.display()))',
            'pool.connect(&format!("sqlite:{}", p.display()))',
            "SqliteConnectOptions::new().filename(path)",
            "SqliteConnectOptions::new()\n    .filename(&db)",
        ]:
            with self.subTest(source=source):
                self.assertTrue(unliteral_opens(source))

    def test_the_helper_the_plain_uri_and_memory_pass(self) -> None:
        for source in [
            "datalib_sqlite_open::file(path).read_only(true)",
            'datalib_sqlite_open::revision(path, "main")',
            'SqliteConnectOptions::from_str("sqlite::memory:")',
            ".filename(plain_sqlite::uri(path))",
            ".filename(datalib_runtime::plain_sqlite::uri(path))",
            ".filename(\n    crate::plain_sqlite::uri(path))",
        ]:
            with self.subTest(source=source):
                self.assertEqual(unliteral_opens(source), [])


class StepProgramMentionTest(unittest.TestCase):
    def test_a_mention_outside_a_test_module_is_found_at_its_line(self) -> None:
        source = (
            "//! Runs `datalib-step`.\n"
            "fn f() {}\n"
            "#[cfg(test)]\n"
            "mod tests {\n"
            '    const P: &str = "datalib-step";\n'
            "}\n"
            'const Q: &str = "datalib-step run";\n'
            "#[cfg(test)]\n"
            "mod more_tests {\n"
            "    // datalib-step\n"
            "}\n"
        )
        self.assertEqual(step_program_mentions(source), [1, 7])

    def test_a_cfg_test_on_one_item_hides_nothing_after_it(self) -> None:
        source = '#[cfg(test)]\nfn helper() {}\nconst P: &str = "datalib-step";\n'
        self.assertEqual(step_program_mentions(source), [3])


class ServerStepProgramTest(unittest.TestCase):
    def test_a_file_off_the_list_and_a_listed_file_that_stopped_are_both_refused(
        self,
    ) -> None:
        listed = "datalib/backend/http/src/probe.rs"
        found = server_step_program_problems(
            {
                "datalib/backend/http/src/new.rs": [4],
                listed: [],
                "datalib/backend/http/src/binaries.rs": [2],
                "datalib/backend/http/src/starter.rs": [22],
                "datalib/backend/http/src/step_program.rs": [1],
            }
        )
        self.assertEqual(len(found), 2, found)
        self.assertIn("new.rs:4", found[0])
        self.assertIn(listed, found[1])


class SqlNamesTest(unittest.TestCase):
    """Check 25: a statement's name is written in one place."""

    def test_a_name_written_twice_is_found_with_both_places(self):
        files = {
            "a.rs": 'let a = sql!("runs.count_tables", "SELECT 1");\n',
            "b.rs": 'fn f() {\n    Sql::dynamic(\n        sql_id!("runs.count_tables"),\n        t,\n    );\n}\n',
        }
        self.assertEqual(
            duplicate_sql_names(files), {"runs.count_tables": ["a.rs:1", "b.rs:3"]}
        )

    def test_a_name_on_the_line_after_the_macro_is_read(self):
        files = {
            "a.rs": 'sql!(\n    "runs.count_tables",\n    "SELECT 1"\n)\n',
            "b.rs": 'sql!("runs.count_tables", "SELECT 2")\n',
        }
        self.assertEqual(
            duplicate_sql_names(files), {"runs.count_tables": ["a.rs:2", "b.rs:1"]}
        )

    def test_examples_in_comments_and_tests_places_are_not_names(self):
        files = {
            "a.rs": '//! sql!("runs.count_tables", "…")\nlet a = sql!("runs.count_tables", "SELECT 1");\n',
            "b.rs": 'test_sql!("SELECT 1"); test_sql!("SELECT 1");\n',
        }
        self.assertEqual(duplicate_sql_names(files), {})


class UiCodeSinkTest(unittest.TestCase):
    UI = "datalib/ui/src/cards/x.ts"
    CHAT_BODY = "datalib/ui/src/cards/ChatBody.ce.vue"

    def test_every_spelling_of_a_sink_is_refused(self) -> None:
        for line in [
            "el.innerHTML = body;",
            'el["innerHTML"] = body;',
            "el['outerHTML'] = body;",
            "el[`innerHTML`] += body;",
            'Reflect.set(el, "innerHTML", body);',
            'Object.defineProperty(el, "innerHTML", { value: body });',
            'document.execCommand("insertHTML", false, body);',
            "new Function(body);",
            "Function(body)();",
            "globalThis.Function(body)();",
            "window.Function(body)();",
            'self["Function"](body)();',
            "eval(body);",
            'setTimeout("run()", 1);',
        ]:
            with self.subTest(line=line):
                hits, _ = ui_code_sinks(self.UI, f"  {line}\n")
                self.assertEqual(hits, [f"  {self.UI}:1: {line}"])

    def test_what_only_names_one_passes(self) -> None:
        for line in [
            "el.textContent = body;",
            "const f: Function = g;",
            "if (el.innerHTML === before) return;",
            "// el.innerHTML = body;",
        ]:
            with self.subTest(line=line):
                self.assertEqual(ui_code_sinks(self.UI, line), ([], set()))

    def test_an_allowed_line_passes_and_no_other_line_of_its_file(self) -> None:
        text = "    el.innerHTML = s.html;\n    el.innerHTML = other;\n"
        hits, seen = ui_code_sinks(self.CHAT_BODY, text)
        self.assertEqual(hits, [f"  {self.CHAT_BODY}:2: el.innerHTML = other;"])
        self.assertEqual(seen, {(self.CHAT_BODY, "el.innerHTML = s.html;")})

    def test_an_allowed_line_is_allowed_in_its_own_file_alone(self) -> None:
        hits, _ = ui_code_sinks(self.UI, "el.innerHTML = s.html;\n")
        self.assertEqual(len(hits), 1, hits)


class InternedKindTest(unittest.TestCase):
    """Check 26: a kind is composed only in a crate's `kinds.rs`."""

    def test_a_call_outside_kinds_rs_is_refused_and_one_inside_is_not(self):
        call = 'let k = Kind::interned(format!("{n} Chat"));\n'
        files = {
            "datalib/backend/etl/providers/x_render/src/kinds.rs": call,
            "datalib/backend/etl/providers/x_render/src/render.rs": "fn f() {\n    "
            + call,
            "datalib/backend/applets/src/y_tests.rs": "datalib_schema::kinds::Kind::interned (s);\n",
        }
        self.assertEqual(
            interned_outside_kinds_rs(files),
            [
                "datalib/backend/applets/src/y_tests.rs:1",
                "datalib/backend/etl/providers/x_render/src/render.rs:2",
            ],
        )

    def test_a_comment_naming_it_is_not_a_call(self):
        files = {"a.rs": "/// Only a crate's kinds.rs calls `Kind::interned(..)`.\n"}
        self.assertEqual(interned_outside_kinds_rs(files), [])


class SqliteBindingsTest(unittest.TestCase):
    """Check 27: SQLite's C API comes from the checked bindings."""

    def test_a_hand_written_declaration_or_number_is_refused(self):
        files = {
            "datalib/backend/a/src/lib.rs": (
                'extern "C" {\n'
                "    fn sqlite3_db_config(db: *mut c_void, op: c_int, ...) -> c_int;\n"
                "    pub fn sqlite3_create_function_v2(\n"
                "        db: *mut c_void,\n"
                "    ) -> c_int;\n"
                "    static mut sqlite3_temp_directory: *mut c_char;\n"
                "}\n"
                "fn f() {\n    const SQLITE_BUSY: i32 = 5;\n}\n"
            ),
        }
        self.assertEqual(
            sqlite_bypasses(files, []),
            [
                "datalib/backend/a/src/lib.rs:2: declares sqlite3_db_config",
                "datalib/backend/a/src/lib.rs:3: declares sqlite3_create_function_v2",
                "datalib/backend/a/src/lib.rs:6: declares sqlite3_temp_directory",
                "datalib/backend/a/src/lib.rs:9: copies the number of SQLITE_BUSY",
            ],
        )

    def test_the_bindings_a_definition_and_a_comment_are_not(self):
        files = {
            "datalib/backend/a/src/lib.rs": (
                "// fn sqlite3_free(p: *mut c_void);\n"
                "use libsqlite3_sys::{sqlite3_db_config, SQLITE_BUSY};\n"
                "unsafe { ffi::sqlite3_free(p.cast()); }\n"
                "pub const SQLITE_MAX_VARIABLES: usize = datalib_sql::values::MAX_VARIABLES;\n"
                "fn sqlite3_like(x: i32) -> i32 { x }\n"
            ),
            "datalib/backend/header_check/src/lib.rs": 'r"fn sqlite3_free(p: *mut c_void);"\n',
        }
        self.assertEqual(sqlite_bypasses(files, []), [])

    def test_a_constant_the_bindings_have_wrong_is_refused(self):
        build = (
            "BINDINGS_WRONG_FOR_DOLTLITE = {\n"
            '    "SQLITE_DBCONFIG_MAX": "the largest op number",\n'
            '    "SQLITE_VERSION_NUMBER": "the bindings\' version",\n'
            "}\n"
        )
        wrong = wrong_for_doltlite(build)
        self.assertEqual(wrong, ["SQLITE_DBCONFIG_MAX", "SQLITE_VERSION_NUMBER"])
        files = {"a.rs": "let v = libsqlite3_sys::SQLITE_VERSION_NUMBER;\n"}
        self.assertEqual(
            sqlite_bypasses(files, wrong),
            ["a.rs:1: names SQLITE_VERSION_NUMBER, which the bindings have wrong"],
        )


class CargoCrateTest(unittest.TestCase):
    """The Cargo.toml a step outside the repo builds a crate with says what Bazel builds."""

    BUILD = """\
rust_library(
    name = "datalib_step_protocol",
    crate_name = "datalib_step_protocol",
    edition = "2021",
    deps = [
        "@datalib_crates//:serde",
        # a comment
        "@datalib_crates//:serde_json",
    ],
)

rust_test(
    name = "t",
    deps = ["@datalib_crates//:tempfile"],
)
"""
    BACKEND = """\
[package]
name = "datalib-crates"
version = "0.62.0"
rust-version = "1.83"

[dependencies]
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
"""
    MANIFEST = """\
[package]
name = "datalib_step_protocol"
version = "0.62.0"
edition = "2021"
rust-version = "1.83"

[workspace]

[dependencies]
serde = { version = "1.0", features = ["derive"] }
serde_json = "1.0"
"""

    def problems(self, manifest=MANIFEST, build=BUILD, backend=BACKEND):
        return cargo_crate_problems(manifest, build, backend)

    def test_a_manifest_that_agrees_passes(self):
        self.assertEqual(self.problems(), [])

    def test_a_crate_bazel_links_and_cargo_lacks_is_refused(self):
        build = self.BUILD.replace(
            '"@datalib_crates//:serde_json",',
            '"@datalib_crates//:serde_json",\n        "@datalib_crates//:strum",',
        )
        self.assertEqual(
            self.problems(build=build),
            ["BUILD.bazel's deps name strum; [dependencies] does not"],
        )

    def test_a_first_party_crate_is_refused(self):
        build = self.BUILD.replace(
            "# a comment", '"//datalib/backend/sql:datalib_sql",'
        )
        self.assertEqual(
            self.problems(build=build),
            [
                (
                    "BUILD.bazel's deps name //datalib/backend/sql:datalib_sql, which cargo "
                    "cannot fetch: the crate takes no first-party dependency"
                )
            ],
        )

    def test_a_version_the_backend_has_moved_past_is_refused(self):
        backend = self.BACKEND.replace('serde_json = "1.0"', 'serde_json = "2.0"')
        self.assertEqual(
            self.problems(backend=backend),
            [
                (
                    "[dependencies] asks for serde_json '1.0'; "
                    "datalib/backend/Cargo.toml asks for '2.0'"
                )
            ],
        )

    def test_a_crate_with_no_deps_needs_no_dependencies_table(self):
        build = """\
rust_library(
    name = "datalib_parent_watch",
    srcs = ["src/lib.rs"],
    crate_name = "datalib_parent_watch",
    edition = "2021",
)
"""
        manifest = self.MANIFEST.replace(
            "datalib_step_protocol", "datalib_parent_watch"
        )
        manifest = manifest[: manifest.index("[dependencies]")]
        self.assertEqual(self.problems(manifest=manifest, build=build), [])

    def test_a_manifest_without_its_own_workspace_is_refused(self):
        manifest = self.MANIFEST.replace("[workspace]\n", "")
        self.assertEqual(len(self.problems(manifest=manifest)), 1)
        self.assertIn("[workspace]", self.problems(manifest=manifest)[0])


if __name__ == "__main__":
    unittest.main()
