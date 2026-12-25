<script setup lang="ts">
import { commandGroups, commandQuery, directories, sectionCommands, type Command, type Scope } from "~/utils/commandPalette";
import { useCommandSearch } from "~/composables/useCommandSearch";
import InventoryImg from "~/components/Bitcraft/InventoryImg.vue";

const emit = defineEmits<{ close: []; settings: [] }>();
const config = useConfigStore();
const colorMode = useColorMode();
const router = useRouter();
const input = useTemplateRef("input");
const list = useTemplateRef("list");
const listId = useId();
const scopes: Scope[] = ["All", ...directories, "Settings"];
const filter = ref<Scope>("All");
const search = ref("");
const query = computed(() => commandQuery(search.value, filter.value));
const placeholder = computed(() => query.value.scope === "All"
  ? "Search BitCraft Hub…"
  : `Search ${query.value.scope.toLowerCase()}…`);
const { results, pending, failed, retry } = useCommandSearch(query);
const sections = sectionCommands(useRoute().path);
const groups = computed(() => commandGroups(
  query.value, config.highlighted_players, config.highlighted_claims, results.value, sections,
));
const rows = computed(() => groups.value.flatMap((group) => group.items));
const key = (item: Command) => item.to ?? item.action;
// Keep the user's choice stable when another directory returns results.
const cursor = ref<string>();
const active = computed(() => rows.value.find((row) => key(row) === cursor.value) ?? rows.value[0]);
const optionId = (row: Command) => `${listId}-${key(row)}`;
const announcement = ref("");

watch(query, () => {
  cursor.value = undefined;
  announcement.value = "";
  list.value?.scrollTo(0, 0);
});

// Later results can move a keyboard selection below the visible list.
watch(rows, () => {
  if (cursor.value && active.value) {
    document.getElementById(optionId(active.value))?.scrollIntoView({ block: "nearest" });
  }
}, { flush: "post" });

function chooseScope(scope: Scope) {
  search.value = query.value.term;
  filter.value = scope;
  input.value?.focus();
}

function enabled(item: Command) {
  if (item.action === "live") return config.websocket.enabled_default;
  if (item.action === "regions") return config.show_region_as_number;
  if (item.action === "grain") return config.background_grain;
  return colorMode.preference === item.action;
}

function run(item: Command) {
  if (item.to !== undefined) {
    emit("close");
    void router.push(item.to);
    return;
  }
  switch (item.action) {
    case "settings":
      emit("settings");
      return;
    case "live":
      config.websocket.enabled_default = !config.websocket.enabled_default;
      break;
    case "regions":
      config.show_region_as_number = !config.show_region_as_number;
      break;
    case "grain":
      config.background_grain = !config.background_grain;
      break;
    default:
      colorMode.preference = item.action;
  }
  announcement.value = `${item.label}: ${enabled(item) ? "on" : "off"}`;
  input.value?.focus();
  input.value?.select();
}

function onKeydown(event: KeyboardEvent) {
  if (event.isComposing || !active.value) return;
  if (event.key === "Enter") {
    event.preventDefault();
    if (!event.repeat) run(active.value);
    return;
  }
  if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
  event.preventDefault();
  const delta = event.key === "ArrowDown" ? 1 : -1;
  const count = rows.value.length;
  const index = (rows.value.indexOf(active.value) + delta + count) % count;
  cursor.value = key(rows.value[index]!);
  document.getElementById(optionId(rows.value[index]!))?.scrollIntoView({ block: "nearest" });
}
</script>

<template>
  <UModal
    default-open
    title="Search and commands"
    description="Search BitCraft Hub or change a setting. Use the arrow keys to navigate and Enter to select."
    :transition="false"
    :ui="{
      overlay: 'bg-black/40 backdrop-blur-xs',
      content: 'grain-surface top-3 -translate-y-0 sm:top-[12dvh] w-[calc(100vw-1.5rem)] max-w-2xl max-h-[calc(100dvh-1.5rem)] sm:max-h-[76dvh] rounded-2xl shadow-2xl',
    }"
    @update:open="!$event && emit('close')"
  >
    <template #content>
      <div class="shrink-0">
        <div class="flex items-center gap-3 px-4 py-3 sm:px-5 sm:py-4">
          <UIcon
            :name="pending ? 'i-lucide-loader-circle' : 'i-lucide-search'"
            class="size-5 shrink-0 text-muted"
            :class="{ 'animate-spin': pending }"
          />
          <input
            ref="input"
            v-model="search"
            role="combobox"
            aria-label="Search BitCraft Hub"
            aria-autocomplete="list"
            aria-expanded="true"
            :aria-controls="listId"
            :aria-activedescendant="active && optionId(active)"
            autocomplete="off"
            spellcheck="false"
            :placeholder="placeholder"
            class="h-8 min-w-0 flex-1 bg-transparent text-base text-highlighted outline-none placeholder:text-dimmed"
            @keydown="onKeydown"
          />
          <button
            type="button"
            class="rounded-md p-1 text-muted hover:bg-elevated hover:text-highlighted"
            aria-label="Close search"
            @click="emit('close')"
          >
            <UIcon name="i-lucide-x" class="block size-5 sm:hidden" />
            <UKbd class="hidden sm:inline-flex" value="esc" />
          </button>
        </div>
        <div class="flex flex-wrap gap-1 px-3 pb-3 sm:px-4" role="group" aria-label="Search in">
          <button
            v-for="scope in scopes"
            :key="scope"
            type="button"
            :aria-pressed="scope === query.scope"
            class="rounded-full px-2.5 py-2 text-xs font-medium text-muted hover:bg-elevated aria-pressed:bg-inverted aria-pressed:text-inverted sm:px-3 sm:py-1.5"
            @click="chooseScope(scope)"
          >
            {{ scope }}
          </button>
        </div>
      </div>

      <div ref="list" class="min-h-0 overflow-y-auto overscroll-contain px-2 py-2 sm:max-h-[28rem]">
        <div :id="listId" role="listbox" aria-label="Results" :aria-busy="pending > 0">
          <div
            v-for="group in groups"
            :key="group.label"
            role="group"
            :aria-label="group.label"
            class="pb-1"
          >
            <p class="flex items-center gap-1.5 px-3 py-2 text-[11px] font-semibold tracking-widest text-muted uppercase">
              <UIcon v-if="group.label === 'Highlights'" name="i-lucide-star" class="size-3.5 text-amber-500" />
              {{ group.label }}
            </p>
            <component
              :is="item.to ? 'a' : 'div'"
              v-for="item in group.items"
              :id="optionId(item)"
              :key="key(item)"
              :href="item.to ? router.resolve(item.to).href : undefined"
              role="option"
              tabindex="-1"
              :aria-selected="active === item"
              class="flex min-h-11 cursor-pointer items-center gap-3 rounded-lg px-3 py-2 text-sm text-default aria-selected:bg-elevated aria-selected:text-highlighted"
              @pointermove="cursor = key(item)"
              @mousedown.left.prevent
              @click.left.exact.prevent="run(item)"
            >
              <span aria-hidden="true" class="flex size-7 shrink-0 items-center justify-center">
                <InventoryImg v-if="item.image" :item="item.image" :width="28" :height="28" skip-error-text />
                <UIcon v-else :name="item.icon" class="size-4.5 text-muted" />
              </span>
              <span class="min-w-0 flex-1 truncate font-medium" :title="item.label">{{ item.label }}</span>
              <span v-if="item.detail" class="max-w-[45%] truncate text-xs text-muted">{{ item.detail }}</span>
              <template v-if="item.action === 'live' || item.action === 'regions' || item.action === 'grain'">
                <span class="text-xs text-muted">{{ enabled(item) ? "On" : "Off" }}</span>
                <span class="flex h-5 w-9 shrink-0 items-center rounded-full p-0.5" :class="enabled(item) ? 'bg-inverted' : 'bg-accented'">
                  <span class="size-4 rounded-full bg-default shadow-sm transition-transform" :class="{ 'translate-x-4': enabled(item) }" />
                </span>
              </template>
              <span v-else-if="item.action && enabled(item)" class="flex items-center gap-2 text-xs text-muted">
                Current <UIcon name="i-lucide-check" class="size-4" />
              </span>
              <UIcon v-else name="i-lucide-corner-down-left" class="hidden size-4 shrink-0 text-muted sm:block" :class="{ invisible: active !== item }" />
            </component>
          </div>
        </div>
        <div v-if="!rows.length && (pending || !failed.length)" class="flex flex-col items-center gap-2 px-4 py-10 text-center text-sm text-muted">
          <template v-if="pending">Searching…</template>
          <template v-else-if="query.term.length < 2 && query.scope !== 'Settings'">
            Type at least two characters to search {{ query.scope === "All" ? "the directories" : query.scope.toLowerCase() }}.
            <p v-if="query.scope === 'Items & cargo'">Use <strong>item:</strong> or <strong>cargo:</strong> to narrow your search.</p>
          </template>
          <template v-else>
            <UIcon name="i-lucide-search-x" class="size-6" />
            <p class="max-w-full truncate">No results for “{{ query.term }}”</p>
            <button v-if="query.scope !== 'All'" type="button" class="font-medium text-highlighted underline" @click="chooseScope('All')">
              Search everywhere
            </button>
          </template>
        </div>
        <div v-if="failed.length" class="flex items-center justify-between gap-2 px-3 py-2 text-xs text-muted" role="alert">
          <span>Couldn’t search {{ failed.join(", ") }}.</span>
          <UButton size="xs" color="neutral" variant="outline" @click="retry">Retry</UButton>
        </div>
      </div>

      <div class="flex shrink-0 items-center justify-between gap-2 bg-muted/40 px-4 py-2.5 text-xs text-muted">
        <span role="status" class="truncate">
          {{ announcement || (pending ? "Searching…" : `${rows.length} ${rows.length === 1 ? "result" : "results"}`) }}
        </span>
        <span class="hidden items-center gap-1 sm:flex">
          <UKbd value="arrowup" /><UKbd value="arrowdown" /> Navigate
          <UKbd value="enter" class="ml-3" /> Select
        </span>
      </div>
    </template>
  </UModal>
</template>
