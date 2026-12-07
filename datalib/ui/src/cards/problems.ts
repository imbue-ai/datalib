// The words the document view puts on a problem: the reason in a
// sentence a person would use, with the field where there is one. The
// vocabulary is `datalib_problems`'s; a word this build does not know
// is shown as itself rather than hidden.
import type { DocProblem } from "@/api";

export function problemLabel(p: Pick<DocProblem, "field" | "reason" | "rule">): string {
  const what = p.field ? `\`${p.field}\`` : "this record";
  switch (p.reason) {
    case "undeserializable":
      return `${what} could not be read`;
    case "no_identity":
      return `${what} has no identity, so the record was dropped`;
    case "coercion_failed":
      return `${what} was not in the form expected and was left empty`;
    case "uncovered_type":
      return `${what} has a type the renderer does not handle and was left empty`;
    case "unsupported_json":
      return `${what} is a kind of content the renderer does not draw; it is shown as the source's JSON`;
    case "deliberate_loss":
      return `${what} was trimmed by the rule ${p.rule ?? "?"}`;
    case "render_failed":
      return `${what} could not be rendered`;
    case "fetch_failed":
      return `${what} could not be fetched from the source`;
    case "blob_missing":
      return `${what} was fetched once, but its bytes are not in the blob store`;
    case "not_found":
      return `${what} is not there upstream`;
    case "forbidden":
      return `${what} cannot be read with this credential`;
    case "ignored":
      return `${what} is set, but another setting takes its place, so it does nothing`;
    case "no_document":
      return "this document did not render again, though its rows are still upstream; this is the last rendering";
    case "network_refused":
      return `a program of this step tried to reach the network, which the step may not, and was refused${p.field ? `: ${p.field}` : ""}`;
    case "no_picture":
      return `${what} has no picture to read, so search by meaning cannot see it`;
    case "not_decoded":
      return `${what} is a picture in a format the search model does not read`;
    case "noted":
      return `${what}: a finding, nothing lost`;
    default:
      return `${what}: ${p.reason as string}`;
  }
}

/** How a severity reads on its chip, as the problems table writes it:
 *  short and loud, as a log level does. */
export function severityWord(severity: string): string {
  switch (severity) {
    case "error":
      return "ERROR";
    case "warning":
      return "WARN";
    case "info":
      return "INFO";
    default:
      return severity;
  }
}

/** How many lines the banner shows before it folds the rest away. */
export const PROBLEMS_SHOWN = 3;

/** The lines the banner shows: all of them when opened, else the first
 *  `PROBLEMS_SHOWN`, errors first. */
export function shownProblems<E, P>(
  errors: E[],
  problems: P[],
  open: boolean,
): { errors: E[]; problems: P[]; hidden: number } {
  if (open) return { errors, problems, hidden: 0 };
  const shownErrors = errors.slice(0, PROBLEMS_SHOWN);
  const shown = problems.slice(0, PROBLEMS_SHOWN - shownErrors.length);
  return {
    errors: shownErrors,
    problems: shown,
    hidden: errors.length + problems.length - shownErrors.length - shown.length,
  };
}
