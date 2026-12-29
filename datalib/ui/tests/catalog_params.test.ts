// Every key the "Add source" forms can write is one the source's config
// takes. Each is put to `datalib-step run … --check`, which reads a step's
// params as a sync would and is what the app asks before it saves a config.
// Run by `//datalib/ui:catalog_params_test`, which has the program.

import { execFile } from "node:child_process";
import { describe, expect, it } from "vitest";
import { CATALOG, type CatalogEntry, type FieldPhase } from "../src/config/catalog";
import { alsoRendered, fieldsFor, presetsFor, RESOLVE_NAMES } from "../src/config/sourceSteps";

// Declared locally rather than pulling in @types/node.
declare const process: { env: Record<string, string | undefined> };

const DATALIB_STEP = `${process.env.RUNFILES_DIR}/${process.env.DATALIB_TEST_STEP_BIN_RLOC}`;

const FUNCTIONS: Record<FieldPhase, string> = { download: "ingest", render: "render_markdown" };

function targetsOf(entry: CatalogEntry, phase: FieldPhase): string[] {
  return [
    ...fieldsFor(entry, phase).map((f) => f.target),
    ...presetsFor(entry, phase).map((p) => p.target),
    ...(phase === "render" ? alsoRendered(entry).map((f) => f.alsoRender) : []),
    ...(phase === "download" && entry.method ? [entry.method] : []),
  ];
}

/// What the check says is wrong with this key, or null. Only the key is
/// judged: a check that refuses its value, or a setting missing beside
/// it, has recognized the key.
function objection(type: string, phase: FieldPhase, target: string): Promise<string | null> {
  const params = target.split(".").reduceRight<unknown>((value, key) => ({ [key]: value }), null);
  const env = {
    DATALIB_DAG_STEP: `${type}/${FUNCTIONS[phase]}`,
    DATALIB_DAG_DATA_ROOT: "/no-such-root",
    DATALIB_DAG_PARAMS: JSON.stringify(params),
  };
  const args = ["run", FUNCTIONS[phase], type, "--check"];
  return new Promise((resolve, reject) => {
    execFile(DATALIB_STEP, args, { env }, (error, stdout, stderr) => {
      if (error && typeof error.code !== "number") return reject(error);
      const said = /unknown field `[^`]*`|this step's params still use .*/.exec(stderr);
      if (error) return resolve(said ? said[0] : null);
      const outcome = stdout
        .split("\n")
        .filter(Boolean)
        .map((line) => JSON.parse(line))
        .find((event) => event.event === "outcome");
      resolve(outcome.warnings?.[0] ?? null);
    });
  });
}

const steps = (["download", "render"] as const).flatMap((phase) =>
  [...new Set(CATALOG.map((e) => e.type))].map((type) => ({
    type,
    phase,
    targets: [
      ...new Set(CATALOG.filter((e) => e.type === type).flatMap((e) => targetsOf(e, phase))),
    ],
  })),
);

describe("every key a form writes is one the source's config takes", () => {
  it.each(steps.filter((s) => s.targets.length > 0))(
    "$type, $phase",
    async ({ type, phase, targets }) => {
      const refused: Record<string, string> = {};
      for (const target of targets) {
        const said = await objection(type, phase, target);
        if (said) refused[target] = said;
      }
      expect(refused).toEqual({});

      // A table that let any key through would pass the above unread.
      const tables = new Set(targets.map((t) => t.split(".").slice(0, -1).join(".")));
      for (const table of tables) {
        const bogus = [...table.split("."), "no_such_key"].filter(Boolean).join(".");
        expect(await objection(type, phase, bogus), bogus).toBe("unknown field `no_such_key`");
      }
    },
    60_000,
  );
});

/// The one setting a form writes on a step every source shares. Its values
/// are a closed set, so here the value is judged as well as the key.
describe("the names a form offers search", () => {
  const refusal = (resolve_names: string) =>
    new Promise<string | null>((resolve, reject) => {
      const fn = "unified_grid_and_search_index";
      const env = {
        DATALIB_DAG_STEP: `${fn}/${fn}`,
        DATALIB_DAG_DATA_ROOT: "/no-such-root",
        DATALIB_DAG_PARAMS: JSON.stringify({ resolve_names }),
      };
      execFile(DATALIB_STEP, ["run", fn, "--check"], { env }, (error, _stdout, stderr) => {
        if (error && typeof error.code !== "number") return reject(error);
        resolve(error ? stderr : null);
      });
    });

  it.each([...RESOLVE_NAMES])("%s is one the index step takes", async (names) => {
    expect(await refusal(names)).toBeNull();
  });

  it("and the check refuses any other", async () => {
    expect(await refusal("no_such_answer")).toContain("no_such_answer");
  });
});
