// A `secret` field: the name it stores a pasted value under, and the
// names a config's steps hold, which is how removing a source finds the
// secrets that go with it.
import { describe, expect, it } from "vitest";
import { listSteps, secretName, secretsNamed } from "../src/config/sourceSteps";

describe("secrets", () => {
  it("names a secret after its group and its key", () => {
    expect(secretName("beeper", "texts.token_secret")).toBe("beeper.token");
    expect(secretName("work", "api_secret")).toBe("work.api");
  });

  it("finds every name under a key ending in _secret, at any depth", () => {
    const steps = listSteps(`
[[steps]]
id = "beeper/ingest"
command = "datalib-step run ingest beeper"
[steps.params.texts]
token_secret = "beeper.token"
media = true

[[steps]]
id = "weather/ingest"
command = "bin/fetch-weather"
[steps.params]
api_secret = "weather.api"
key_env_var = "NOT_A_SECRET_NAME"
`);
    expect([...secretsNamed(steps)].sort()).toEqual(["beeper.token", "weather.api"]);
  });
});
