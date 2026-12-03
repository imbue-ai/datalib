// What an annotation is about, drawn as the chip of that thing: a contact,
// a handle, a document, a place, a source or a step, with the name it had
// when the annotation was made until its chip says otherwise. Anything
// else (a photo, another annotation) is its name as text.

import { parseContact, parseDoc, parseGroup, parseHandle, parseNode, parseStep } from "@/uri";
import { contactCell, contactsById, decorateHandles, handleValue } from "./contacts";
import { documentCell } from "./documentChip";
import { entities, entityCell } from "./entities";
import { nodeCell } from "./nodeChip";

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
  if (parseDoc(target)) {
    const doc = documentCell(target, shown ?? "a document", null, null);
    if (doc) return doc;
  }
  const node = parseNode(target);
  if (node) {
    const place = nodeCell(node, shown ?? "a place", "", null);
    if (place) return place;
  }
  if (parseGroup(target) !== null || parseStep(target) !== null) {
    return entityCell(target, shown ?? target, entities.lookup(target), null);
  }
  const span = document.createElement("span");
  span.className = "annotation-target";
  span.textContent = shown ?? target;
  return span;
}

/** Ask who each contact and handle chip under `root` is, and draw it so. */
export async function resolveTargets(root: HTMLElement, targets: string[]): Promise<void> {
  const contacts = targets.flatMap((t) => {
    const id = parseContact(t);
    return id ? [id] : [];
  });
  if (contacts.length) await contactsById.ask(contacts);
  for (const el of root.querySelectorAll<HTMLElement>("a.chip[data-contact]")) {
    const id = el.dataset.contact ?? "";
    const fresh = contactCell(id, el.dataset.shownAs ?? "", contactsById.get(id));
    el.replaceWith(fresh);
  }
  await decorateHandles(root);
}
