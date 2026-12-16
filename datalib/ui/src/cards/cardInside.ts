// A card drawn inside another (a photo in its document, a section of the
// Dashboard, what a map's popup shows): the ctx it is given. What it
// opens goes where its holder's would; its title, help and state are its
// own and go nowhere, and it cannot replace or close its holder.
import type { CardCtx } from "./types";

export function ctxInside(ctx: CardCtx, name: string, cardType: string): CardCtx {
  const nothing = () => {};
  return {
    cardId: `${ctx.cardId}:${name}`,
    cardType,
    initialState: "",
    setTitle: nothing,
    setHelp: nothing,
    bus: ctx.bus,
    host: { ...ctx.host, setState: nothing, setSource: nothing, close: nothing },
  };
}
