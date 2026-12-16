// What an annotation is about, drawn as the chip of that thing: a contact,
// a handle, a node (a page, a message, a place, a source or a step), with
// the name it had when the annotation was made until its chip says
// otherwise. Anything else (a photo, another annotation) is its name as
// text.

import { parseContact, parseHandle } from "@/uri";
import { contactCell, contactsById, decorateHandles, handleValue } from "./contacts";
import { entities, entityCell, entryOf } from "./entities";
import { nodeCell, nodeKey, nodes } from "./nodeChip";

export function targetChip(target: string, shown: string | null): HTMLElement {
  const contact = parseContact(target);
  if (contact) return contactCell(contact, shown ?? "a contact", contactsById.get(contact));
  const handle = parseHandle(target);
  if (handle) {
    const a = document.createElement("a");
    a.className = "chip";
    a.dataset.handle = handle;
    a.textContent = shown ?? handleValue(handle);
    return a;
  }
  if (entryOf(target) !== null) {
    return entityCell(target, shown ?? target, entities.lookup(target), null);
  }
  const node = nodeCell(target, shown ?? target);
  if (node) return node;
  const span = document.createElement("span");
  span.className = "annotation-target";
  span.textContent = shown ?? target;
  return span;
}

/** Ask what each chip under `root` is, and draw it so; `root` holds the
 *  one chip of `target`, which is drawn again once `nodes` says what the
 *  node is called, as a group's or a step's when it is one. */
export async function resolveTargets(
  root: HTMLElement,
  target: string,
  shown: string | null,
): Promise<void> {
  const key = nodeKey(target);
  if (key !== null) {
    await Promise.all([nodes.ask([key]), entities.ask([target])]);
    root.replaceChildren(targetChip(target, shown));
  }
  const contact = parseContact(target);
  const contacts = contact ? [contact] : [];
  if (contacts.length) await contactsById.ask(contacts);
  for (const el of root.querySelectorAll<HTMLElement>("a.chip[data-contact]")) {
    const id = el.dataset.contact ?? "";
    const fresh = contactCell(id, el.dataset.shownAs ?? "", contactsById.get(id));
    el.replaceWith(fresh);
  }
  await decorateHandles(root);
}
