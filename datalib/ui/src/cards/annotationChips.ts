// What an annotation is about, drawn as the chip of that thing: a contact,
// a handle, a node (a page, a message, a place) as a document chip, a
// source or a step, with the name it had when the annotation was made
// until its chip says otherwise. Anything else (a photo, another
// annotation) is its name as text.

import { parseContact, parseHandle, parseNode } from "@/uri";
import { contactCell, contactsById, decorateHandles, handleValue } from "./contacts";
import { documentCell } from "./documentChip";
import { entities, entityCell, entryOf } from "./entities";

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
  const node = documentCell(target, shown ?? target, null, null);
  if (node) return node;
  const span = document.createElement("span");
  span.className = "annotation-target";
  span.textContent = shown ?? target;
  return span;
}

/** Ask who each contact and handle chip under `root` is, and draw it so;
 *  `root` holds the one chip of `target`, which is drawn again as a
 *  group's or a step's once `entities` says the node is one. */
export async function resolveTargets(
  root: HTMLElement,
  target: string,
  shown: string | null,
): Promise<void> {
  if (parseNode(target) !== null) {
    await entities.ask([target]);
    if (entryOf(target) !== null) root.replaceChildren(targetChip(target, shown));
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
