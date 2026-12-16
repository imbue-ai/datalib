import { describe, expect, it } from "vitest";

import { passStateTone } from "@/pass";
import { renderStatus } from "./cellRenderers";
import { statusTone } from "./dashboard";

describe("statusTone", () => {
  /// A queued or waiting step drew in running's blue, so a long prepare
  /// pass full of waiting steps looked like everything was running.
  it("draws waiting and queued apart from running and from warn", () => {
    expect(statusTone("running")).toBe("run");
    expect(statusTone("waiting")).toBe("wait");
    expect(statusTone("queued")).toBe("wait");
    expect(statusTone("interrupted")).toBe("warn");
    expect(statusTone("failed")).toBe("error");
  });
});

describe("one tone per state on every screen", () => {
  /// The upgrade pass's menu drew a running source in warn amber, apart
  /// from the blue every other screen drew a running step in.
  it("colours a pass's sources as a step's status", () => {
    expect(passStateTone("running")).toBe("run");
    expect(passStateTone("waiting")).toBe("wait");
    expect(passStateTone("failed")).toBe("error");
    expect(passStateTone("done")).toBe("ok");
  });

  /// The grid's status cell kept colour rules of its own per state.
  it("gives the grid's status cell the tone class", () => {
    const cell = renderStatus({ key: "queued", label: "Queued", at: null, detail: null });
    expect(cell.classList.contains("tone-wait")).toBe(true);
  });
});
