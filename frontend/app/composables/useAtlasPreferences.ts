import { toRefs, useStorage } from "@vueuse/core";
import { ATLAS_PREFERENCES_KEY, readAtlasPreferences } from "~/utils/atlasPreferences";

export function useAtlasPreferences() {
  const saved = useStorage(ATLAS_PREFERENCES_KEY, () => readAtlasPreferences(null), undefined, {
    writeDefaults: false,
    serializer: { read: readAtlasPreferences, write: JSON.stringify },
  });
  // Keep bindings attached when a storage event replaces the saved object.
  return reactive(toRefs(saved, { replaceRef: false }));
}
