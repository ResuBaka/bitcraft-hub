<script setup lang="ts">
import { useEventListener } from "@vueuse/core";
import { navigationItems } from "~/utils/navigation";

const items = navigationItems.map(({ label, to, children }) => ({
  label,
  to,
  children: children?.map(({ label, to }) => ({ label, to })),
}));

const websocketStore = useWebsocketStore();
const configStore = useConfigStore();
const menuOpen = ref(false);
const settingsOpen = ref(false);
const paletteOpen = ref(false);

function openPalette() {
  menuOpen.value = false;
  settingsOpen.value = false;
  paletteOpen.value = true;
}

useEventListener("keydown", (event) => {
  if (event.defaultPrevented || event.isComposing || event.altKey || event.shiftKey) return;
  if (!(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "k") return;
  event.preventDefault();
  if (event.repeat) return;
  if (paletteOpen.value) paletteOpen.value = false;
  else openPalette();
});

function openSettings() {
  menuOpen.value = false;
  paletteOpen.value = false;
  settingsOpen.value = true;
}

const route = useRoute();
watch(() => route.path, () => { paletteOpen.value = false; });
</script>

<template>
  <UHeader
    v-model:open="menuOpen"
    :ui="{
      container: 'max-w-full gap-2',
      left: 'shrink-0 lg:flex-none',
      right: 'gap-1',
    }"
  >
    <template #left>
      <NuxtLink to="/" class="whitespace-nowrap">BitCraft Hub</NuxtLink>
    </template>

    <template #right>
      <UNavigationMenu :items="items" variant="link" content-orientation="vertical" class="hidden lg:block" />

      <button
        type="button"
        aria-label="Search and commands"
        aria-haspopup="dialog"
        aria-keyshortcuts="Control+k Meta+k"
        title="Search and commands (Ctrl/⌘ K)"
        class="inline-flex h-9 shrink-0 items-center justify-center gap-2 rounded-lg px-2 text-sm text-muted hover:bg-elevated hover:text-highlighted focus-visible:outline-2 sm:border sm:border-default sm:bg-muted/50 lg:mx-1"
        @click="openPalette"
      >
        <UIcon name="i-lucide-search" class="size-4.5" />
        <span class="hidden sm:inline lg:hidden xl:inline">Search</span>
        <span class="hidden items-center gap-0.5 sm:flex lg:hidden xl:flex">
          <UKbd value="meta" size="sm" /><UKbd value="K" size="sm" />
        </span>
      </button>

      <div class="hidden items-center gap-2 lg:flex">
        <div
          class="hidden items-center gap-2 rounded-full border border-gray-200 px-3 py-1 text-xs text-gray-600 shadow-sm xl:flex dark:border-gray-800 dark:text-gray-300"
        >
          <span class="hidden uppercase tracking-[0.2em] 2xl:inline">Websocket</span>
          <UBadge :color="websocketStore.isConnected ? 'success' : 'neutral'" variant="soft">
            {{ websocketStore.isConnected ? "Connected" : "Disconnected" }}
          </UBadge>
        </div>
        <USwitch
          v-model="configStore.websocket.enabled_default"
          aria-label="Enable live updates"
          :title="`Live updates: ${websocketStore.isConnected ? 'Connected' : 'Disconnected'}`"
        />
      </div>
      <UColorModeSelect class="hidden min-[420px]:inline-flex" />
      <UButton
        icon="i-lucide-settings"
        color="neutral"
        variant="ghost"
        aria-label="Open settings"
        aria-haspopup="dialog"
        title="Settings"
        @click="openSettings"
      />
    </template>

    <!-- The header repeats its right slot inside the mobile menu. Mount each dialog once. -->
    <template #bottom>
      <AppSettings v-model:open="settingsOpen" />
      <LazyAppCommandPalette
        v-if="paletteOpen"
        @close="paletteOpen = false"
        @settings="openSettings"
      />
    </template>

    <template #body>
      <UNavigationMenu :items="items" orientation="vertical" class="-mx-2.5" />
      <div
        class="mt-4 flex items-center justify-between gap-2 rounded-lg border border-gray-200 px-3 py-2 text-sm text-gray-600 dark:border-gray-800 dark:text-gray-300"
      >
        <div>
          <p class="text-xs uppercase tracking-[0.2em]">Websocket</p>
          <p class="text-sm font-medium">
            {{ websocketStore.isConnected ? "Connected" : "Disconnected" }}
          </p>
        </div>
        <USwitch v-model="configStore.websocket.enabled_default" aria-label="Enable live updates" />
      </div>
      <UButton class="mt-4" label="Download App" variant="subtle" block />
    </template>
  </UHeader>
</template>
