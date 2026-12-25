import { deepMerge } from "@antfu/utils";
import { onMounted } from "vue";

const IN_BROWSER = typeof window !== "undefined";

export type ConfigState = {
  version: 1;
  theme: string;
  background_grain: boolean;
  websocket: {
    enabled_default: boolean;
  };
  show_region_as_number: boolean;
  highlighted_players: HighlightedEntity[];
  highlighted_claims: HighlightedEntity[];
  favorite_player_sections: string[];
};

export type HighlightedEntity = { id: string; name: string };

export const DEFAULT_CONFIG: ConfigState = {
  version: 1,
  theme: "system",
  background_grain: false,
  websocket: {
    enabled_default: false,
  },
  show_region_as_number: true,
  highlighted_players: [],
  highlighted_claims: [],
  favorite_player_sections: [],
};

export const useConfigStore = defineStore("config", () => {
  const state = reactive(deepMerge({}, DEFAULT_CONFIG));
  const highlightedPlayerIds = computed(() => new Set(state.highlighted_players.map((player) => player.id)));
  let watchInitialized = false;

  function isPlayerHighlighted(id: string | number | bigint | null | undefined) {
    return id != null && highlightedPlayerIds.value.has(String(id));
  }

  function initWatch() {
    if (watchInitialized) return;

    watchInitialized = true;
    watch(state, () => {
      save();
    });
  }

  function load() {
    if (import.meta.server) {
      return;
    }

    if (import.meta.client) {
      const stored = localStorage.getItem("b-tool@config");
      const data = stored ? JSON.parse(stored) : {};
      const needsRefresh = data.version !== state.version;

      data.version = state.version;
      const newState = deepMerge(state, data);
      Object.assign(state, newState);
      initWatch();
      if (needsRefresh) {
        save();
      }
    }
  }

  function save() {
    if (!IN_BROWSER) return;

    localStorage.setItem("b-tool@config", JSON.stringify(state));
  }

  function reset() {
    if (!IN_BROWSER) return;

    Object.assign(state, deepMerge({}, DEFAULT_CONFIG));

    save();
  }

  onMounted(() => {
    load();
  });

  return {
    ...toRefs(state),
    load,
    save,
    reset,
    isPlayerHighlighted,
  };
});
