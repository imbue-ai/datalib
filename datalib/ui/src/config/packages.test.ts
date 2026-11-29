// What adding, updating and removing a package does to config.toml, and
// the catalog entry a package's source becomes.

import { describe, expect, it } from "vitest";

import type { PackageLookup, PackageManifest } from "@/api";
import {
  addPackage,
  addSourceApplets,
  entriesOfManifest,
  homepageLink,
  packageIdFor,
  removePackage,
  updatePackage,
} from "./packages";
import { setPackageEntries } from "./catalog";
import {
  buildSource,
  insertEntries,
  listPackages,
  listSteps,
  packageDir,
  setTimeSeriesStep,
  type ConfiguredStep,
} from "./sourceSteps";

const SHA = "a".repeat(64);
const SHA2 = "b".repeat(64);
const DIR = packageDir(SHA);
const DIR2 = packageDir(SHA2);

const MANIFEST: PackageManifest = {
  schema: 1,
  name: "Weather",
  version: "1.2.0",
  description: "Hourly observations from a NOAA station.",
  artifacts: { any: { url: "weather.tar.gz", sha256: SHA } },
  sources: [
    {
      type: "weather",
      commands: { ingest: { command: "bin/fetch-weather" } },
      wizard: {
        label: "Weather station",
        fields: [{ kind: "text", target: "station", label: "Station", required: true }],
        sections: [{ heading: "Which station?", fields: ["station"] }],
      },
      applets: [{ id: "view", command: "bin/weather-view" }],
    },
  ],
};

function lookup(sha = SHA, manifest = MANIFEST): PackageLookup {
  return {
    url: "https://github.com/alice/datalib-weather/releases/download/v1.2.0/datalib-package.toml",
    sha256: sha,
    manifest,
    target: "aarch64-apple-darwin",
    artifact: ["any", manifest.artifacts.any],
  };
}

const CONFIG = `log_level = "info"

# ── slack ──
[[groups]]
id = "slack"
type = "slack"

[[steps]]
id = "slack/ingest"
`;

describe("addPackage", () => {
  it("writes the pin above the first table, and no applet", () => {
    const text = addPackage(CONFIG, {
      id: "weather",
      source: "github:alice/datalib-weather",
      lookup: lookup(),
    });
    const [pkg] = listPackages(text);
    expect(pkg).toMatchObject({
      id: "weather",
      source: "github:alice/datalib-weather",
      sha256: SHA,
    });
    expect(text.indexOf("[[packages]]")).toBeLessThan(text.indexOf("# ── slack ──"));
    expect(text.startsWith('log_level = "info"')).toBe(true);
    expect(listSteps(text).some((s) => s.kind === "applet")).toBe(false);
  });

  it("gives a second package of the same name its own id", () => {
    const once = addPackage(CONFIG, { id: "weather", source: "x", lookup: lookup() });
    expect(packageIdFor(once, MANIFEST)).toBe("weather-2");
  });
});

/// `text` with a Weather source `sfo` added the way the wizard adds one:
/// the group, its steps, and the applets the source brings.
function withSource(text: string, manifest = MANIFEST): string {
  const entry = entriesOfManifest("weather", SHA, manifest)[0];
  const src = buildSource({
    entry,
    group: "sfo",
    name: "SFO",
    values: { station: "KSFO" },
    withGroup: true,
  });
  const next = `${text}\n${src.groupBody}\n\n${src.stepsBody}\n`;
  return addSourceApplets(next, "sfo", entry.package!.dir, entry.package!.applets);
}

const appletsOf = (text: string) =>
  listSteps(text)
    .filter((s): s is ConfiguredStep => s.kind === "applet")
    .map((s) => [s.id, s.group, s.package, s.command]);

describe("a source's applets", () => {
  it("come with the source, filed under it, told which source they serve", () => {
    const text = withSource(addPackage(CONFIG, { id: "weather", source: "x", lookup: lookup() }));
    expect(appletsOf(text)).toEqual([["sfo_view", "sfo", "weather", `${DIR}/bin/weather-view`]]);
    expect(text).toContain('[applets.params]\nsource = "sfo"');
  });

  it("get an identifier for an id, and a second source its own", () => {
    const once = addSourceApplets(CONFIG, "my-sfo", DIR, MANIFEST.sources[0].applets);
    const twice = addSourceApplets(once, "my-sfo", DIR, MANIFEST.sources[0].applets);
    expect(appletsOf(twice).map(([id]) => id)).toEqual(["my_sfo_view", "my_sfo_view_2"]);
  });
});

describe("updatePackage and removePackage", () => {
  const added = addPackage(CONFIG, { id: "weather", source: "x", lookup: lookup() });

  it("an update moves only the pin", () => {
    const next = updatePackage(added, "weather", lookup(SHA2));
    expect(listPackages(next)[0].sha256).toBe(SHA2);
    expect(next.replace(SHA2, SHA)).toBe(added);
  });

  it("an update gives each source the applets a new version brings, and drops the lost", () => {
    const v2 = {
      ...MANIFEST,
      sources: [
        { ...MANIFEST.sources[0], applets: [{ id: "chart", command: "bin/weather-chart" }] },
      ],
    };
    const next = updatePackage(withSource(added), "weather", lookup(SHA2, v2));
    expect(appletsOf(next)).toEqual([["sfo_chart", "sfo", "weather", `${DIR2}/bin/weather-chart`]]);
  });

  it("an update runs the new version, and keeps an applet it still has as it is", () => {
    const edited = withSource(added).replace('source = "sfo"', 'source = "sfo"\nzoom = 2');
    const next = updatePackage(edited, "weather", lookup(SHA2));
    expect(listSteps(next).map((s) => s.command)).toEqual([
      null,
      `${DIR2}/bin/fetch-weather`,
      `${DIR2}/bin/weather-view`,
    ]);
    expect(next.replace(SHA2, SHA).replaceAll(DIR2, DIR)).toBe(edited);
  });

  it("an update runs the command the new version has for each function", () => {
    const v2 = {
      ...MANIFEST,
      sources: [
        { ...MANIFEST.sources[0], commands: { ingest: { command: "bin/weather ingest" } } },
      ],
    };
    const next = updatePackage(withSource(added), "weather", lookup(SHA2, v2));
    const ingest = listSteps(next).find((s) => s.id === "sfo/ingest");
    expect(ingest).toMatchObject({ package: "weather", command: `${DIR2}/bin/weather ingest` });
  });

  it("removing takes only the pin", () => {
    const next = removePackage(added, "weather");
    expect(listPackages(next)).toEqual([]);
    expect(listSteps(next).map((s) => s.id)).toEqual(["slack/ingest"]);
  });

  it("is refused while a source runs the package", () => {
    expect(() => removePackage(withSource(added), "weather")).toThrow(/Remove sfo first/);
  });
});

describe("a package source", () => {
  const entry = entriesOfManifest("weather", SHA, MANIFEST)[0];
  const pinned = addPackage("", { id: "weather", source: "x", lookup: lookup() });

  it("is a catalog entry drawn by the package's own form", () => {
    expect(entry).toMatchObject({
      type: "weather",
      label: "Weather station",
      kind: "package",
      wizard: true,
      rendersDocuments: false,
      canProbe: false,
      package: { id: "weather", version: "1.2.0", dir: DIR },
    });
  });

  it("offers Check connection when its manifest names a probe", () => {
    const probing = entriesOfManifest("weather", SHA, {
      ...MANIFEST,
      sources: [{ ...MANIFEST.sources[0], probe: "bin/probe-weather" }],
    })[0];
    expect(probing.canProbe).toBe(true);
  });

  it("writes the reads and locks its manifest gives each command, and the lock's entry", () => {
    const locking = entriesOfManifest("weather", SHA, {
      ...MANIFEST,
      locks: { noaa: 3 },
      sources: [
        {
          ...MANIFEST.sources[0],
          commands: {
            ingest: { command: "bin/fetch-weather", locks: ["noaa"] },
            render_markdown: { command: "bin/render-weather", reads: "files" },
          },
        },
      ],
    })[0];
    setPackageEntries([locking]);
    try {
      const src = buildSource({
        entry: locking,
        group: "sfo",
        name: "SFO",
        values: { station: "KSFO" },
        withGroup: true,
      });
      const text = insertEntries(pinned, `${src.groupBody}\n\n${src.stepsBody}`);
      expect(text).toContain('[[locks]]\nname = "noaa"\nslots = 3');
      const [ingest, render] = text.split("[[steps]]").slice(1);
      expect(ingest).toContain('locks = ["noaa"]');
      expect(ingest).not.toContain("reads =");
      expect(render).toContain('reads = "files"');
      expect(render).not.toContain("locks =");
    } finally {
      setPackageEntries([]);
    }
  });

  it("writes steps that run the package's command from its directory", () => {
    const src = buildSource({
      entry,
      group: "sfo",
      name: "SFO",
      values: { station: "KSFO" },
      withGroup: true,
    });
    expect(src.renderId).toBeNull();
    const [step] = listSteps(`${pinned}\n${src.groupBody}\n\n${src.stepsBody}`);
    expect(step).toMatchObject({ id: "sfo/ingest", package: "weather", type: "weather" });
    expect(src.stepsBody).toContain(`command = "${DIR}/bin/fetch-weather"`);
    expect(src.stepsBody).not.toContain("package =");
    expect(step.params).toEqual({ station: "KSFO" });
  });

  it("gets a time-series step running the package's program, wired into the index", () => {
    const ts = entriesOfManifest("weather", SHA, {
      ...MANIFEST,
      sources: [
        {
          ...MANIFEST.sources[0],
          commands: {
            ...MANIFEST.sources[0].commands,
            render_time_series: { command: "bin/weather-ts" },
          },
        },
      ],
    })[0];
    const text = setTimeSeriesStep(`${pinned}\n${CONFIG}`, "sfo", "weather", ts.package);
    const step = listSteps(text).find((s) => s.id === "sfo/render_time_series");
    expect(step).toMatchObject({ package: "weather", command: `${DIR}/bin/weather-ts` });
    const index = listSteps(text).find(
      (s) => s.id === "unified_time_series_index/time_series_index",
    );
    expect(index?.inputs).toEqual(["sfo/render_time_series"]);
    expect(setTimeSeriesStep(CONFIG, "sfo", "weather", entry.package)).toBe(CONFIG);
  });
});

describe("a package's homepage", () => {
  it("is linked only when it is an https page", () => {
    expect(homepageLink("https://github.com/alice/datalib-weather")).toBe(
      "https://github.com/alice/datalib-weather",
    );
    for (const h of [
      "javascript:alert(1)",
      "JavaScript:alert(1)",
      " javascript:alert(1)",
      "data:text/html,<script>alert(1)</script>",
      "http://github.com/alice/datalib-weather",
      "file:///etc/passwd",
      "datalib:group/weather",
      "//attacker.example/",
      "github.com/alice/datalib-weather",
      "",
      null,
      undefined,
    ]) {
      expect(homepageLink(h), String(h)).toBeNull();
    }
  });
});
