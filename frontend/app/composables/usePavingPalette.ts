import { useStorage } from "@vueuse/core";
import { parsePavingPalette, type PavingPalette } from "~/utils/pavingPalette";

export function usePavingPalette() {
  return useStorage<PavingPalette>("bitcraft-atlas-paving-palette-v1", {}, undefined, {
    initOnMounted: true,
    shallow: true,
    writeDefaults: false,
    serializer: {
      read: (text) => {
        try {
          return parsePavingPalette(text);
        } catch {
          return {};
        }
      },
      write: (palette) => JSON.stringify(palette),
    },
  });
}
