import { refDebounced } from "@vueuse/core";
import type { ClaimResponse } from "~/types/ClaimResponse";
import type { PlayersResponse } from "~/types/PlayersResponse";

type Option = { label: string; value: string };

// The directory endpoints include stations, members and other data the picker
// never displays. Fetch on open, and retain only the current menu's options.
export function useDirectoryOptions(kind: "claims" | "players", search: Ref<string>) {
  const open = ref(false);
  const term = refDebounced(search, 200);
  const { data, status, error, execute } = useFetchMsPack<ClaimResponse | PlayersResponse, Option[]>(
    `/api/bitcraft/${kind}`,
    {
      key: `directory:${kind}:${useId()}`,
      server: false,
      immediate: false,
      watch: false,
      query: computed(() => ({ per_page: 20, search: term.value || undefined })),
      transform(response) {
        return "claims" in response
          ? response.claims.map((c) => ({ value: String(c.entity_id), label: c.name }))
          : response.players.map((p) => ({ value: String(p.entity_id), label: p.username }));
      },
    },
  );
  watch([open, term], ([isOpen]) => {
    if (isOpen) void execute();
  });
  return { open, term, options: computed(() => data.value ?? []), pending: computed(() => status.value === "pending"), error };
}