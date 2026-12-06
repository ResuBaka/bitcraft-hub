import type { PlanGrid } from "~/utils/claimLayers";
import {
  boardTerrain,
  boardPaving,
  type ClaimSurroundings,
  type ClaimTerrain,
} from "~/utils/claimTerrain";

interface Background {
  sources: { id: string; name: string }[];
  claim: string | null;
  grid_version: number;
  margin?: number;
  claim_stone?: [number, number] | null;
  board_origin: [number, number] | null;
  terrain: ClaimTerrain | null;
  paving: Record<string, number[]> | null;
  notice: string | null;
}

export function useClaimTerrain(
  path: string,
  ready: Ref<boolean>,
  grid: Ref<PlanGrid>,
  layerCount: Ref<number>,
  headers: Ref<Record<string, string>>,
  {
    needsAlignment,
    enabled,
    showPaving,
    choice,
  }: {
    needsAlignment: Ref<boolean>;
    enabled: Ref<boolean>;
    showPaving: Ref<boolean>;
    choice: Ref<string>;
  },
) {
  const baseURL = useRuntimeConfig().public.api.base;
  const result = shallowRef<Background>();
  const message = ref("");
  const loading = ref(false);
  const refresh = ref(0);
  watch(
    [
      enabled,
      () => enabled.value || needsAlignment.value,
      ready,
      () => grid.value.grid_version,
      layerCount,
      headers,
      choice,
      refresh,
    ],
    async (_, __, onCleanup) => {
      result.value = undefined;
      message.value = "";
      loading.value = false;
      if ((!enabled.value && !needsAlignment.value) || !ready.value) return;
      const controller = new AbortController();
      onCleanup(() => controller.abort());
      loading.value = true;
      try {
        const data = await $fetch<Background>(path + "/terrain", {
          baseURL,
          headers: headers.value,
          query: {
            claim: choice.value,
            alignment_only: !enabled.value,
            surroundings: enabled.value,
          },
          signal: controller.signal,
          retry: 0,
          cache: "no-store",
        });
        if (controller.signal.aborted) return;
        result.value = data;
        if (data.grid_version !== grid.value.grid_version)
          message.value = "Waiting for the updated grid…";
        else if (enabled.value) {
          const notices = [];
          if (data.notice) notices.push(data.notice);
          else if (!data.terrain?.palette.length) notices.push("No atlas coverage in this area.");
          if (data.claim && data.paving == null && data.terrain)
            notices.push("Surrounding paving is unavailable.");
          message.value = notices.join(" ");
        }
      } catch {
        if (!controller.signal.aborted)
          message.value = enabled.value
            ? "Could not load natural terrain."
            : "Could not load the big-hex alignment.";
      } finally {
        if (!controller.signal.aborted) loading.value = false;
      }
    },
  );
  const background = computed(() =>
    enabled.value && result.value?.grid_version === grid.value.grid_version
      ? result.value
      : undefined,
  );
  const materials = computed(() => {
    if (!showPaving.value || !background.value?.paving) return;
    const map = new Map<number, string>();
    for (const [material, cells] of Object.entries(background.value.paving))
      for (const i of cells) map.set(i, material);
    return map;
  });
  const surroundings = computed<ClaimSurroundings | undefined>(() => {
    const data = background.value;
    if (!data?.margin || !(data.terrain || materials.value?.size)) return;
    return { margin: data.margin, terrain: data.terrain ?? undefined, paving: materials.value };
  });
  const terrain = computed(() => {
    const data = background.value;
    return data?.terrain
      ? boardTerrain(data.terrain, grid.value.cols, grid.value.rows, data.margin ?? 0)
      : undefined;
  });
  const paving = computed(
    () =>
      materials.value &&
      boardPaving(materials.value, grid.value.cols, grid.value.rows, background.value?.margin ?? 0),
  );
  return {
    result,
    surroundings,
    terrain,
    paving,
    message,
    loading,
    retry: () => refresh.value++,
  };
}
