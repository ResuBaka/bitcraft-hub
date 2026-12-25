import { decodeMsPack } from "~/composables/useFetchMsPack";
import type { ClaimResponse } from "~/types/ClaimResponse";
import type { ItemsAndCargoResponse } from "~/types/ItemsAndCargoResponse";
import {
  buildingCommands, claimCommands, directories, empireCommands, itemCommands,
  playerCommands, searchEmpires,
  type Command, type CommandQuery, type Directory, type DirectoryResults,
} from "~/utils/commandPalette";

const paths: Record<Directory, string> = {
  "Items & cargo": "itemsAndCargo",
  Players: "players",
  Claims: "claims",
  Empires: "empires",
  Buildings: "desc/buildings",
};

// Each palette instance owns just its current results. The empire directory
// has no server-side search, so project it once per opening.
export function useCommandSearch(query: ComputedRef<CommandQuery>) {
  const baseURL = useRuntimeConfig().public.api.base;
  const config = useConfigStore();
  const results = shallowRef<DirectoryResults>({});
  const pending = ref(0);
  const failed = ref<Directory[]>([]);
  const retry = ref(0);
  let empires: Command[] | undefined;

  async function search(kind: Directory, { term, scope, prefix }: CommandQuery, signal: AbortSignal) {
    const limit = scope === "All" ? 4 : 12;
    const request = async <T>(perPage?: number): Promise<T> => {
      const buffer = await $fetch<ArrayBuffer>(`/api/bitcraft/${paths[kind]}`, {
        baseURL,
        query: perPage ? { search: term, per_page: perPage } : undefined,
        headers: { Accept: "application/vnd.msgpack" },
        responseType: "arrayBuffer",
        retry: 0,
        timeout: 5000,
        signal,
      });
      return decodeMsPack<T>(buffer);
    };
    async function page<T extends { total: bigint }>(project: (data: T) => Command[], count = limit) {
      const data = await request<T>(count);
      return { items: project(data), total: Number(data.total) };
    }

    switch (kind) {
      case "Items & cargo":
        // The API searches both types together. Individual item:/cargo: searches
        // filter a wider page without loading the complete catalog.
        return page<ItemsAndCargoResponse>((data) => itemCommands(data, prefix).slice(0, limit * 2), prefix ? 50 : limit * 2);
      case "Players":
        return page(playerCommands);
      case "Claims":
        return page<ClaimResponse>((data) => claimCommands(data, config.show_region_as_number));
      case "Buildings":
        return page(buildingCommands);
      case "Empires": {
        empires ??= empireCommands(await request());
        const matches = searchEmpires(empires, term);
        return { items: matches.slice(0, limit), total: matches.length };
      }
    }
  }

  watch([query, retry], ([current], _, onCleanup) => {
    results.value = {};
    failed.value = [];
    pending.value = 0;
    if (current.term.length < 2 || current.scope === "Settings") return;
    const kinds = directories.filter((kind) => current.scope === "All" || current.scope === kind);
    const controller = new AbortController();
    const { signal } = controller;
    pending.value = kinds.length;
    const timer = setTimeout(() => {
      for (const kind of kinds) {
        search(kind, current, signal)
          .then((items) => {
            if (!signal.aborted) results.value = { ...results.value, [kind]: items };
          })
          .catch(() => {
            if (!signal.aborted) failed.value.push(kind);
          })
          .finally(() => {
            if (!signal.aborted) pending.value--;
          });
      }
    }, 200);
    onCleanup(() => {
      clearTimeout(timer);
      controller.abort();
    });
  }, { immediate: true });

  return { results, pending, failed, retry: () => retry.value++ };
}
