import type { ClaimSnapshot, LiveLayer, PlanGrid } from "~/utils/claimLayers";

export function useLiveClaimLayer(
  id: string,
  layers: Ref<LiveLayer[]>,
  grid: Ref<PlanGrid>,
  sync: () => Promise<void>,
  headers: Ref<Record<string, string>>,
) {
  const api = useRuntimeConfig().public.api.base;
  const selected = ref<number | null>(null);
  const snapshot = shallowRef<ClaimSnapshot>();
  const status = ref("");
  let timer: ReturnType<typeof setInterval>;
  let controller: AbortController | undefined;
  let version = 0;

  async function refresh() {
    const layer = selected.value;
    if (layer === null || controller || document.hidden) return;
    const request = new AbortController();
    controller = request;
    try {
      const result = await $fetch<{
        version: number;
        snapshot: ClaimSnapshot | null;
        error: string | null;
      }>(`/api/bitcraft/claim-plans/${id}/live/${layer}`, {
        baseURL: api,
        headers: headers.value,
        query: { version },
        retry: 0,
        cache: "no-store",
        signal: AbortSignal.any([request.signal, AbortSignal.timeout(20000)]),
      });
      if (request.signal.aborted) return;
      if (result.snapshot) {
        const s = result.snapshot;
        const fits = () =>
          s.left >= grid.value.grid_x &&
          s.top >= grid.value.grid_z &&
          s.left + s.cols <= grid.value.grid_x + grid.value.cols &&
          s.top + s.rows <= grid.value.grid_z + grid.value.rows;
        if (!fits()) await sync();
        if (request.signal.aborted || !fits()) return;
        snapshot.value = s;
        version = result.version;
      }
      status.value = result.error
        ? `Last known layout · ${result.error}`
        : "Live · checks every 5 seconds";
    } catch {
      if (!request.signal.aborted)
        status.value = snapshot.value
          ? "Last known layout · reconnecting…"
          : "Waiting for live claim data…";
    } finally {
      if (controller === request) controller = undefined;
    }
  }
  watch(selected, () => {
    controller?.abort();
    controller = undefined;
    snapshot.value = undefined;
    version = 0;
    status.value = "Loading live claim…";
    void refresh();
  });
  // Open the first tracked layer on arrival, but respect a viewer who turns comparison off.
  let initialized = false;
  watch(
    layers,
    (refs) => {
      if (!initialized && refs.length) {
        initialized = true;
        selected.value = refs[0]!.layer;
      } else if (selected.value !== null && !refs.some((r) => r.layer === selected.value))
        selected.value = null;
    },
    { immediate: true },
  );
  onMounted(() => {
    timer = setInterval(refresh, 5000);
    document.addEventListener("visibilitychange", refresh);
  });
  onBeforeUnmount(() => {
    clearInterval(timer);
    controller?.abort();
    document.removeEventListener("visibilitychange", refresh);
  });
  return { selected, snapshot, status };
}
