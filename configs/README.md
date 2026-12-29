# Example configs

[`dag_example.toml`](dag_example.toml) is a complete, commented config:
a `[[groups]]` entry per source, `[[steps]]` entries each written as an
`id` (the tree it writes, whose first part is its group) and the
`command` it runs, and edges from each step's declared `inputs`. Its
header comment explains the shape;
[`docs/dev/step_protocol.md`](../docs/dev/step_protocol.md) says what a
step's command is given and must do.

## Running a config

Build the binary directory and point the runner at a config:

```sh
bazelisk build //datalib/backend:bin
bazel-bin/datalib/backend/bin/datalib-pipeline sync configs/dag_example.toml
```

`//datalib/backend:bin` stages every shipped binary under its public
dash-separated name (`datalib-pipeline`, `datalib-step`, `datalib-http`, …)
in one directory — the same layout `scripts/install.sh` produces.
`datalib-pipeline` puts its own directory at the front of every step's
`PATH`, so `datalib-step` is found with no flag. Pass `--binary-dir DIR`
only when the binaries live somewhere else.
