// `annotationsView()` in card source: the Annotations app, its labels,
// what agents suggested and the newest annotations; `annotationsView({
// label })`, what is filed under one label, as the Library tree shows a
// label; `annotationsView({ target, name })`, everything said about one
// thing, as a chip's *Annotate…* opens it. See cards/AnnotationsCard.ce.vue.
import AnnotationsCard from "../AnnotationsCard.ce.vue";
import NameDialog from "../NameDialog.ce.vue";
import chipCss from "../chip.css?inline";
import { vueCard } from "../vueCard";
import type { CardRender } from "../types";

export function annotationsView(
  opts: { label?: unknown; target?: unknown; name?: unknown } = {},
): CardRender {
  const text = (v: unknown, what: string): string | null => {
    if (v === undefined || v === null) return null;
    if (typeof v !== "string") {
      throw new Error(`annotationsView takes ${what} as text`);
    }
    return v;
  };
  return vueCard(
    AnnotationsCard,
    {
      label: text(opts?.label, "a label's uuid"),
      target: text(opts?.target, "a target's name"),
      name: text(opts?.name, "a name"),
    },
    { styleSources: [chipCss, NameDialog] },
  );
}
