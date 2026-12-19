import { useDebounceFn } from "@vueuse/core";
import { recoveredRegions } from "~/utils/regionStatus";

// An upstream reconnect doesn't reopen the browser socket. Replace any missed
// presence/location deltas with a fresh snapshot, not synthetic sign-in events.
export function useRegionRecovery(refresh: () => void, region?: () => number | undefined) {
  const websocket = useWebsocketStore();
  const reload = useDebounceFn(refresh, 300, { maxWait: 2000 });
  watch(() => websocket.regionStatus, (current, previous) => {
    const recovered = recoveredRegions(previous, current);
    const id = region?.();
    if (recovered.length && (id == null || recovered.includes(id))) void reload();
  });
  onScopeDispose(() => reload.cancel());
}
