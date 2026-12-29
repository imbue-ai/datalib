// Whether this library runs the `unified_grid_and_search_index` applet,
// which serves the Library tree, search and documents. A config of
// downloads alone (`datalib-step examples --ingest-only`) runs none, and
// the app opens on it all the same: what needs the index leaves itself out
// rather than asking for what nobody answers. `App.vue` sets it from
// `GET /api/config`, and it moves when the config does.
import { ref } from "vue";

export const hasIndex = ref(true);
