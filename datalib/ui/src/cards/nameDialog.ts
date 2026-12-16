// Asking a person for a name, in a card: the question the card's template
// draws with `NameDialog.ce.vue`. `window.prompt` is no way to ask: the
// desktop app's webview does not implement it.
import { onBeforeUnmount, shallowRef } from "vue";

export type Asking = { title: string; initial: string; answer: (name: string | null) => void };

export function useNameDialog() {
  const asking = shallowRef<Asking | null>(null);
  function askName(title: string, initial = ""): Promise<string | null> {
    asking.value?.answer(null);
    return new Promise((resolve) => {
      asking.value = {
        title,
        initial,
        answer: (name) => {
          asking.value = null;
          resolve(name?.trim() || null);
        },
      };
    });
  }
  onBeforeUnmount(() => asking.value?.answer(null));
  return { asking, askName };
}
