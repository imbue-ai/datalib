// The errors a failed api.ts request throws. Its own module because every
// function api.ts exports is taken to be a request (tests/card_api.test.ts).
import type { Failure } from "./api";

// A request the server answered with an error status. `detail` is what
// it said: the `error` of a `{"error": …}` body, else the body as text.
export class ApiError extends Error {
  constructor(
    readonly url: string,
    readonly status: number,
    readonly detail: string,
  ) {
    super(detail ? `${url} → ${status}: ${detail}` : `${url} → ${status}`);
  }
}

/// A 503 is the server saying "not now": an applet answers one while an
/// upgrade rebuilds the store it reads (AGENTS.md §"While an upgrade runs,
/// the app may show less"). Shown as any failure is, but logged at `info`.
export function isNotNow(err: unknown): boolean {
  return err instanceof ApiError && err.status === 503;
}

export function errorDetail(body: string): string {
  const text = body.trim();
  try {
    const parsed: unknown = JSON.parse(text);
    if (parsed && typeof parsed === "object" && "error" in parsed) {
      const error = (parsed as { error: unknown }).error;
      if (typeof error === "string") return error;
    }
  } catch {
    // Not JSON; the text is the detail.
  }
  return text;
}

/// A request that failed with a classified failure (`Failure` in
/// api.ts), for the caller to show in its own words.
export class FailureError extends Error {
  constructor(public failure: Failure) {
    super(failure.detail);
  }
}
