<script setup lang="ts">
import { iconAssetUrlNameRandom } from "~/composables/iconAssetName";
import { registerWebsocketMessageHandler } from "~/composables/websocket";
import type { FindPlayerByIdResponse } from "~/types/FindPlayerByIdResponse";
import type { HouseResponse } from "~/types/HouseResponse";
import type { HouseInventoriesResponse } from "~/types/HouseInventoriesResponse";
import type { PlayerLocationUpdate } from "~/types/PlayerLocationUpdate";
import type { InventorysResponse } from "~/types/InventorysResponse";
import type { ItemsAndCargollResponse } from "~/types/ItemsAndCargollResponse";
import type { NpcDesc } from "~/types/NpcDesc";
import type { PlayerLeaderboardResponse } from "~/types/PlayerLeaderboardResponse";
import type { RankType } from "~/types/RankType";
import type { TravelerTaskDesc } from "~/types/TravelerTaskDesc";
import { useDelayedPending } from "~/utils";
import { gameCoordinates } from "~/utils/gameCoordinates";
import { inventoryMatchesSearch } from "~/utils/inventorySearch";
import { groupProfessionEquipment } from "~/utils/playerEquipment";
import { compareSkillNames } from "~/utils/skillOrder";
import { getPlayerSection } from "~/utils/playerSections";
import { socialUrls } from "~/utils/socialMetadata";

const Inventory = defineAsyncComponent(() => import("~/components/Bitcraft/Inventory.vue"));
const HouseDetails = defineAsyncComponent(() => import("~/components/Bitcraft/HouseDetails.vue"));
const ClaimTabCrafting = defineAsyncComponent(
  () => import("~/components/Bitcraft/Claim/ClaimTabCrafting.vue"),
);

definePageMeta({
  path: "/players/:id/:section?",
  key: (route) => String(route.params.id),
  validate: (route) => Boolean(getPlayerSection(route.params.section)),
});

const toast = useToast();

const page = ref(1);
const route = useRoute();
const selectedSection = computed(() => getPlayerSection(route.params.section)?.value ?? "overview");
const sectionKey = (name: string) => `player:${route.params.id}:${name}`;
const skillsActive = () => selectedSection.value === "skills";
const equipmentActive = () => skillsActive() || selectedSection.value === "equipment";
const travelerTasksActive = () => selectedSection.value === "traveler_tasks";
const storageActive = () =>
  selectedSection.value === "inventories" || selectedSection.value === "houses";
const sectionsOpen = ref(false);
const desktopSidebarOpen = ref(true);
const numberFormat = new Intl.NumberFormat(undefined);
const nDate = Intl.DateTimeFormat(undefined, {
  year: "numeric",
  month: "2-digit",
  day: "2-digit",
  hour: "2-digit",
  minute: "2-digit",
  second: "2-digit",
  hour12: false,
});

const tmpPage = (route.query.page as string) ?? null;

const topics = computed(() => skillsActive() ? [`experience.${route.params.id}`] : []);
const topics_total_experience = computed(() =>
  skillsActive() ? [`total_experience.${route.params.id}`] : [],
);

const playerLocationTopics = computed(() => {
  return [`player_location.${route.params.id}`];
});

let locationRevision = 0;
registerWebsocketMessageHandler("PlayerLocation", playerLocationTopics, (message) => {
  locationRevision++;
  if (playerData.value && String(message.entity_id) === String(route.params.id)) {
    playerData.value.player_location = message.location;
    playerData.value.current_claim = message.current_claim;
  }
});

const playerActionStateTopics = computed(() => {
  return [`player_action_state_change_name.${route.params.id}`];
});

registerWebsocketMessageHandler(
  "PlayerActionStateChangeName",
  playerActionStateTopics,
  (message) => {
    if (playerData.value) {
      playerData.value.player_action_state = message[0];
    }
  },
);

registerWebsocketMessageHandler("Experience", topics, (message) => {
  if (experienceData.value && experienceData.value[message.skill_name]) {
    const currentLevel = experienceData.value[message.skill_name].level;

    experienceData.value[message.skill_name].experience = message.experience;
    experienceData.value[message.skill_name].level = message.level;

    if (currentLevel < message.level && experienceData.value["Level"]) {
      experienceData.value["Level"].level += Number(message.level) - Number(currentLevel);
    }
  }
});

registerWebsocketMessageHandler("Level", () => [`level.${route.params.id}`], (message) => {
  if (String(message.user_id) === String(route.params.id)) {
    toast.add({ title: `Level ${message.level} reached for Skill ${message.skill_name}` });
  }
});

registerWebsocketMessageHandler("TotalExperience", topics_total_experience, (message) => {
  if (experienceData.value && experienceData.value["Experience"]) {
    experienceData.value["Experience"].experience = message.experience;
    experienceData.value["Experience"].rank = message.rank;
  }
});

const topics_profession_experience = computed(() =>
  skillsActive() ? [`total_profession_experience.${route.params.id}`] : [],
);
registerWebsocketMessageHandler(
  "TotalProfessionExperience",
  topics_profession_experience,
  (message) => {
    if (experienceData.value && experienceData.value["Professions"]) {
      experienceData.value["Professions"].experience = message.experience;
      experienceData.value["Professions"].rank = message.rank;
    }
  },
);

const topics_adventure_experience = computed(() =>
  skillsActive() ? [`total_adventure_experience.${route.params.id}`] : [],
);
registerWebsocketMessageHandler(
  "TotalAdventureExperience",
  topics_adventure_experience,
  (message) => {
    if (experienceData.value && experienceData.value["Skills"]) {
      experienceData.value["Skills"].experience = message.experience;
      experienceData.value["Skills"].rank = message.rank;
    }
  },
);

const topicsPlayer = computed(() => [`player_presence.${route.params.id}`]);

registerWebsocketMessageHandler("PlayerPresenceChanged", topicsPlayer, (message) => {
  const player = playerData.value;
  if (
    !player ||
    message.player_id !== String(route.params.id) ||
    player.signed_in === message.signed_in
  ) return;

  toast.add({ title: `${player.username} signed ${message.signed_in ? "in" : "out"}` });
  playerData.value = { ...player, signed_in: message.signed_in };
});

if (tmpPage) {
  page.value = parseInt(tmpPage);
}

const { data: playerData, pending: playerPending, refresh: refreshPlayer } = useFetchMsPack<FindPlayerByIdResponse>(() => {
  return `/api/bitcraft/players/${route.params.id}`;
});

const {
  equipment: { data: equipment, status: equipmentStatus, refresh: refreshEquipment },
  toolPowers: skillToolPowers,
} = usePlayerEquipment(() => String(route.params.id), equipmentActive, skillsActive);
useRegionRecovery(() => {
  void refreshPlayer();
  if (equipmentActive()) void refreshEquipment();
}, () => playerData.value?.player_location?.region);
const professionEquipment = computed(() => groupProfessionEquipment(equipment.value?.slots ?? []));

// Refresh claim resolution after subscriptions warm up and when claims change
// without a movement event. Never let an older HTTP response undo a WS update.
let locationRequestRevision = 0;
const { data: polledLocation, refresh: refreshLocation } = useLazyFetchMsPack<PlayerLocationUpdate>(
  () => `/api/bitcraft/players/${route.params.id}/location`,
  { immediate: false, watch: false, onRequest: () => { locationRequestRevision = locationRevision; } },
);
watch(polledLocation, (location) => {
  if (location && playerData.value && locationRequestRevision === locationRevision &&
      String(location.entity_id) === String(route.params.id)) {
    playerData.value.player_location = location.location;
    playerData.value.current_claim = location.current_claim;
  }
});
watch(() => route.params.id, () => { locationRevision++; refreshLocation(); });
let locationRefreshTimer: ReturnType<typeof setInterval> | undefined;
onMounted(() => {
  refreshLocation();
  locationRefreshTimer = setInterval(() => {
    if (document.visibilityState === "visible") refreshLocation();
  }, 30_000);
});
onUnmounted(() => { if (locationRefreshTimer) clearInterval(locationRefreshTimer); });

type RankSnapshot = {
  board: string;
  label: string;
  previous_rank: number | bigint;
  current_rank: number | bigint | null;
  captured_at: string;
};
const { data: rankSnapshots, refresh: refreshRankSnapshots } = useActiveFetchMsPack<RankSnapshot[]>(
  sectionKey("rank-snapshot"),
  skillsActive,
  () => `/api/bitcraft/experience/${route.params.id}/rank-snapshot`,
);
if (import.meta.client) {
  watch(skillsActive, (active, _, cleanup) => {
    if (!active) return;
    const timer = setInterval(() => {
      if (document.visibilityState === "visible") void refreshRankSnapshots();
    }, 60_000);
    cleanup(() => clearInterval(timer));
  }, { immediate: true });
}
const rankSnapshotsByLabel = computed(() => new Map(
  (rankSnapshots.value ?? []).map((snapshot) => [snapshot.label, snapshot]),
));
const snapshotFormat = new Intl.DateTimeFormat(undefined, {
  dateStyle: "medium", timeStyle: "short", timeZone: "UTC",
});
const rankSnapshotTime = (capturedAt: string) => {
  const date = new Date(capturedAt);
  return Number.isNaN(date.getTime()) ? "unknown time" : snapshotFormat.format(date) + " UTC";
};
const extraRankSnapshots = computed(() => (rankSnapshots.value ?? []).filter((snapshot) =>
  ["xp_per_hour", "time_played", "time_signed_in"].includes(snapshot.board),
));

const { data: houses, status: housesStatus } = useActiveFetchMsPack<HouseResponse[]>(
  sectionKey("houses"),
  storageActive,
  () => `/api/bitcraft/houses/by_player/${route.params.id}`,
);

const { data: houseInventories, status: houseInventoriesStatus } = useActiveFetchMsPack<HouseInventoriesResponse[]>(
  sectionKey("house-inventories"),
  storageActive,
  () => `/api/bitcraft/houses/by_player/${route.params.id}/inventories`,
  { deep: true },
);

const houseInventoryById = computed(() => new Map(
  (houseInventories.value ?? []).map((house) => [String(house.house_entity_id), house]),
));

const { data: inventoryData, refresh: refreshInventory } = useFetchMsPack<InventorysResponse>(
  () => {
    return `/api/bitcraft/inventorys/owner_entity_id/${route.params.id}`;
  },
  { deep: true },
);

const houseSelection = ref<Record<string, boolean>>({});
const houseSelectionKey = () => `b-tool@house-storage:${route.params.id}`;

const loadHouseSelection = () => {
  houseSelection.value = {};
  if (import.meta.server) return;
  try {
    const stored = JSON.parse(localStorage.getItem(houseSelectionKey()) ?? "{}");
    if (stored && typeof stored === "object" && !Array.isArray(stored)) {
      houseSelection.value = Object.fromEntries(
        Object.entries(stored).filter(([, value]) => typeof value === "boolean"),
      ) as Record<string, boolean>;
    }
  } catch {
    // Keep the default selection if browser storage is unavailable or invalid.
  }
};

onMounted(loadHouseSelection);
watch(() => route.params.id, loadHouseSelection);

const storageHouses = computed(() => {
  const storageIds = new Set((houseInventories.value ?? []).map((house) => String(house.house_entity_id)));
  return (houses.value ?? [])
    .filter((house) => storageIds.has(String(house.entity_id)))
    .sort((a, b) =>
      Number(String(b.owner_entity_id) === String(route.params.id)) -
      Number(String(a.owner_entity_id) === String(route.params.id)),
    );
});

const isHouseSelected = (house: HouseResponse) =>
  houseSelection.value[String(house.entity_id)] ??
  String(house.owner_entity_id) === String(route.params.id);

const setHouseSelected = (house: HouseResponse, selected: boolean | "indeterminate") => {
  houseSelection.value[String(house.entity_id)] = selected === true;
  try {
    localStorage.setItem(houseSelectionKey(), JSON.stringify(houseSelection.value));
  } catch {
    // The selection still works for this visit if storage is unavailable.
  }
};

const inventorySources = computed(() => [
  ...(inventoryData.value?.inventorys ?? []),
  ...(houseInventories.value ?? []).flatMap((house) => house.inventories),
]);
const inventoriesById = computed(() => {
  const result = new Map<string, typeof inventorySources.value>();
  for (const inventory of inventorySources.value) {
    const id = String(inventory.entity_id);
    const entries = result.get(id);
    if (entries) entries.push(inventory);
    else result.set(id, [inventory]);
  }
  return result;
});

const allInventories = computed(() => {
  const storageByInventory = new Map<string, string>();
  for (const storage of houseInventories.value ?? []) {
    for (const inventory of storage.inventories) {
      storageByInventory.set(String(inventory.entity_id), String(storage.house_entity_id));
    }
  }
  const selected = new Set(storageHouses.value.filter(isHouseSelected).map((house) => String(house.entity_id)));
  return Array.from(new Map(inventorySources.value
    .filter((inventory) => {
      const houseId = storageByInventory.get(String(inventory.entity_id));
      return !houseId || selected.has(houseId);
    })
    .map((inventory) => [String(inventory.entity_id), inventory])).values());
});

const houseByInventory = computed(() => {
  const result = new Map<string, HouseResponse>();
  const byId = new Map(houses.value?.map((house) => [String(house.entity_id), house]));
  for (const storage of houseInventories.value ?? []) {
    const house = byId.get(String(storage.house_entity_id));
    if (house) {
      for (const inventory of storage.inventories) result.set(String(inventory.entity_id), house);
    }
  }
  return result;
});

const inventoryUpdateTopics = computed(() => {
  return [...inventoriesById.value.keys()].map((id) => `inventory_update.${id}`);
});

registerWebsocketMessageHandler("InventoryUpdate", inventoryUpdateTopics, (message) => {
  for (const inventory of inventoriesById.value.get(String(message.resolved_inventory.entity_id)) ?? []) {
    inventory.pockets = message.resolved_inventory.pockets;
    inventory.region = message.resolved_inventory.region;
  }
});

const inventoryRemoveTopics = computed(() => {
  return [...inventoriesById.value.keys()].map((id) => `inventory_remove.${id}`);
});

registerWebsocketMessageHandler("InventoryRemove", inventoryRemoveTopics, (message) => {
  for (const list of [inventoryData.value?.inventorys, ...(houseInventories.value ?? []).map((house) => house.inventories)]) {
    if (!list) continue;
    const removed = message.resolved_inventory;
    const index = list.findIndex((value) =>
      String(value.entity_id) === String(removed.entity_id) && value.region === removed.region,
    );
    if (index !== -1) list.splice(index, 1);
  }
});

registerWebsocketMessageHandler(
  "InventoryInsert",
  [`inventory_insert_player_owner.${route.params.id}`],
  (message) => {
    const inventories = inventoryData.value?.inventorys;
    if (!inventories || String(message.resolved_inventory.player_owner_entity_id) !== String(route.params.id)) return;
    const index = inventories.findIndex(
      (value) => String(message.resolved_inventory.entity_id) === String(value.entity_id),
    );

    if (index !== -1) {
      inventories[index].pockets = message.resolved_inventory.pockets;
      inventories[index].region = message.resolved_inventory.region;
    } else {
      inventories.push(message.resolved_inventory);
    }
  },
);

const { data: npcData, status: npcStatus } = useActiveFetchMsPack<Record<number, NpcDesc>>(
  sectionKey("npc"), travelerTasksActive, () => "/npc",
);
const { data: trevelerTasksData, status: travelerTasksStatus } = useActiveFetchMsPack<Record<number, TravelerTaskDesc>>(
  sectionKey("traveler-tasks"), travelerTasksActive, () => "/traveler_tasks",
);

const showTravelerTasks = ref(false);
const { data: itemsAndCargoAllData } = useActiveFetchMsPack<ItemsAndCargollResponse>(
  sectionKey("traveler-items"),
  () => travelerTasksActive() && showTravelerTasks.value,
  () => "/api/bitcraft/itemsAndCargo/all",
);

const { data: experienceData, status: experienceStatus } = useActiveFetchMsPack<PlayerLeaderboardResponse>(
  sectionKey("experience"),
  skillsActive,
  () => {
    return `/api/bitcraft/experience/${route.params.id}`;
  },
  { deep: true },
);

const expeirence = computed(() => {
  if (!experienceData.value) {
    return undefined;
  }

  const newExperience: Record<
    string,
    RankType & {
      classes: Record<string, string>;
    }
  > = {
    Experience: {},
    Professions: {},
    Skills: {},
    Level: {},
  };

  for (const [skill, xp_info] of Object.entries(experienceData.value).sort(([a], [b]) => compareSkillNames(a, b))) {
    let shouldAddClass = true;

    if (
      skill === "Experience" ||
      skill === "Level" ||
      skill === "Skills" ||
      skill === "Professions"
    ) {
      shouldAddClass = false;
    }

    newExperience[skill] = {
      // Live Protobuf counters are bigint; the XP animation and level math use numbers.
      experience: Number(xp_info.experience ?? 0),
      level: Number(xp_info.level ?? 0),
      rank: xp_info.rank,
      classes: {
        list: shouldAddClass ? `background-tier-${levelToTier(xp_info.level)}` : "",
        container: shouldAddClass ? "container" : "",
        content: shouldAddClass ? "content" : "",
      },
    };
  }

  return newExperience;
});

const inventorySearch = ref("");
const inventorySearchQuery = computed(() => inventorySearch.value.trim());

const mainInventory = computed(() =>
  inventoryData.value?.inventorys.find(
    (inventory) =>
      String(inventory.owner_entity_id) === String(route.params.id) &&
      inventory.inventory_index === 0,
  ),
);

const orderedInventories = computed(() =>
  [...allInventories.value].sort(
    (a, b) => Number(String(b.entity_id) === String(mainInventory.value?.entity_id)) - Number(String(a.entity_id) === String(mainInventory.value?.entity_id)),
  ),
);

const inventoryList = computed(() => {
  return orderedInventories.value.filter((inventory) => {
    const nickname = inventory.nickname;
    const isWalletOrTool = nickname === "Wallet" || nickname === "Tool belt";
    const hasContents = !!inventory.pockets.find((pocket) => pocket.contents?.quantity);

    return !isWalletOrTool && hasContents;
  });
});

const filteredInventoryList = computed(() => {
  if (!inventorySearchQuery.value) return inventoryList.value;
  return orderedInventories.value.filter((inventory) =>
    inventoryMatchesSearch(inventory, inventorySearchQuery.value),
  );
});

const inventoryPageSize = 8;
const visibleInventoryCount = ref(inventoryPageSize);
watch([inventorySearchQuery, houseSelection, () => route.params.id], () => {
  visibleInventoryCount.value = inventoryPageSize;
}, { deep: true });
const visibleInventories = computed(() => filteredInventoryList.value.slice(0, visibleInventoryCount.value));

const tools = computed(() => {
  return (
    inventoryData.value?.inventorys.find((inventory) => inventory.nickname === "Tool belt") ??
    undefined
  );
});

const wallet = computed(() => {
  return (
    inventoryData.value?.inventorys.find((inventory) => inventory.nickname === "Wallet") ??
    undefined
  );
});

const deployables = computed(() => {
  return [...(playerData.value?.deployables ?? [])].sort((a, b) =>
    a.collectible_desc.tag.localeCompare(b.collectible_desc.tag) ||
    a.collectible_desc.name.localeCompare(b.collectible_desc.name, undefined, { numeric: true }),
  );
});

const secondsToDaysMinutesSecondsFormat = (seconds: number) => {
  const days = Math.floor(seconds / (60 * 60 * 24));
  const hours = Math.floor((seconds % (60 * 60 * 24)) / (60 * 60));
  const minutes = Math.floor((seconds % (60 * 60)) / 60);
  const secondsLeft = seconds % 60;

  let result = "";

  if (days > 0) {
    result += `${days}d `;
  }

  if (hours > 0) {
    result += `${hours}h `;
  }

  if (minutes > 0) {
    result += `${minutes}m `;
  }

  if (secondsLeft > 0) {
    result += `${secondsLeft}s`;
  }

  return result;
};

const getRankName = (rank: number) => {
  switch (rank) {
    case 7:
      return "Owner";
    case 6:
      return "Admin";
    case 5:
      return "Resident";
    case 1:
      return "Guest";
    default:
      return `Rank ${rank}`;
  }
};

const playerTitle = computed(() => `Player ${playerData.value?.username || route.params.id}`);
const playerCoordinates = computed(() => {
  const location = playerData.value?.player_location;
  return location && gameCoordinates(location.location_x, location.location_z);
});
const playerDescription = computed(() => `View ${playerTitle.value} on BitCraft Hub, including skills, claims, crafting projects and inventories.`);
const requestUrl = useRequestURL();
const socialConfig = useRuntimeConfig();
const playerSocial = computed(() => socialUrls(requestUrl.origin, socialConfig.public.siteUrl, route.path, socialConfig.public.socialImage));
useSeoMeta({
  title: () => playerTitle.value,
  description: () => playerDescription.value,
  ogTitle: () => playerTitle.value,
  ogDescription: () => playerDescription.value,
  ogType: "website",
  ogSiteName: "BitCraft Hub",
  ogUrl: () => playerSocial.value.url,
  ogImage: () => playerSocial.value.image,
  twitterCard: "summary",
  twitterTitle: () => playerTitle.value,
  twitterDescription: () => playerDescription.value,
  twitterImage: () => playerSocial.value.image,
});

const showPlayerPending = useDelayedPending(playerPending, 150);

const claims = computed(() => playerData.value?.claims ?? []);

const travelerTaskGroups = computed(() => {
  if (!playerData.value?.traveler_tasks || !npcData.value || !trevelerTasksData.value) {
    return [];
  }

  return Object.entries(playerData.value.traveler_tasks).map(([npcIndex, tasks]) => {
    const index = Number(npcIndex);
    const npc = npcData.value?.[index];
    const items = tasks.flatMap((task) =>
      (trevelerTasksData.value?.[task.task_id]?.required_items || []).map((item) => ({
        task,
        item,
      })),
    );

    return {
      npcName: npc?.name ?? `Traveler ${index + 1}`,
      items,
      completedCount: tasks.filter((task) => task.completed).length,
      totalCount: tasks.length,
    };
  });
});

const travelerTaskSummary = computed(() => {
  const completed = travelerTaskGroups.value.reduce(
    (total, group) => total + group.completedCount,
    0,
  );
  const total = travelerTaskGroups.value.reduce((sum, group) => sum + group.totalCount, 0);

  return {
    completed,
    total,
  };
});

const loginAt = computed(() => {
  const timestamp = playerData.value?.sign_in_timestamp;
  if (!timestamp) return null;
  const date = new Date(timestamp * 1000);
  if (date.getFullYear() === 1970) return null;
  return nDate.format(date);
});

const formatQuantity = (value: number | bigint | null | undefined) => {
  if (value === null || value === undefined) return "0";
  return typeof value === "bigint"
    ? numberFormat.format(Number(value))
    : numberFormat.format(value);
};
</script>

<template>
  <UContainer class="w-full max-w-none py-4">
    <template v-if="showPlayerPending">
      <div class="flex items-center justify-center py-8">
        <UProgress color="neutral" />
      </div>
    </template>
    <template v-else-if="playerData">
      <div class="flex flex-col gap-3">
        <div
          class="flex flex-col gap-2 rounded-2xl border border-gray-200 bg-white/70 p-6 shadow-sm dark:border-gray-800 dark:bg-gray-900/40"
        >
          <div class="flex flex-wrap items-center justify-between gap-2">
            <div>
              <p class="text-xs uppercase tracking-[0.2em] text-gray-500 dark:text-gray-400">
                Player
              </p>
              <h1
                class="flex items-center gap-2 text-2xl font-semibold tracking-tight"
                :class="
                  playerData.signed_in ? 'text-green-600' : 'text-gray-900 dark:text-gray-100'
                "
              >
                <BitcraftPlayerName :player-id="String(route.params.id)">{{ playerData.username }}</BitcraftPlayerName>
              </h1>
              <div
                v-if="playerData.player_location"
                class="text-sm text-gray-600 dark:text-gray-300"
              >
                N: {{ playerCoordinates?.north }} E: {{ playerCoordinates?.east }}
                <span class="mx-1">•</span>
                <bitcraft-region
                  v-if="playerData.player_location.region"
                  :region="playerData.player_location.region"
                />
              </div>
              <div class="text-sm text-gray-600 dark:text-gray-300">
                <span>Last observed claim: </span>
                <NuxtLink
                  v-if="playerData.current_claim?.status === 'claim'"
                  class="text-primary-500 hover:underline"
                  :to="{ name: 'claims-id', params: { id: String(playerData.current_claim.claim_id) } }"
                >{{ playerData.current_claim.name || 'Claim' }}</NuxtLink>
                <span v-else-if="playerData.current_claim?.status === 'unclaimed'">Unclaimed</span>
                <span v-else>Unknown</span>
              </div>
            </div>
            <div class="flex flex-wrap items-center gap-2">
              <UBadge :color="playerData.signed_in ? 'success' : 'neutral'" variant="soft">
                {{ playerData.signed_in ? "Online" : "Offline" }}
              </UBadge>
              <UBadge color="warning" variant="soft">
                Hex Coins: {{ formatQuantity(wallet?.pockets[0]?.contents?.quantity) }}
              </UBadge>
            </div>
          </div>
          <div class="flex flex-wrap gap-2 text-xs text-gray-500 dark:text-gray-400">
            <div class="rounded-full border border-gray-200 px-3 py-1 dark:border-gray-800">
              Played: {{ secondsToDaysMinutesSecondsFormat(playerData.time_played) || "0s" }}
            </div>
            <div class="rounded-full border border-gray-200 px-3 py-1 dark:border-gray-800">
              Signed in: {{ secondsToDaysMinutesSecondsFormat(playerData.time_signed_in) || "0s" }}
            </div>
            <div
              v-if="loginAt"
              class="rounded-full border border-gray-200 px-3 py-1 dark:border-gray-800"
            >
              Login at: {{ loginAt }}
            </div>
          </div>
        </div>

        <div class="flex flex-col gap-4">
          <div class="lg:hidden">
              <USlideover v-model:open="sectionsOpen" side="left" title="Player information" description="Choose a section or pin favorites for quick access.">
                <UButton icon="i-lucide-panel-left-open" color="neutral" variant="soft" label="Player information" />
                <template #body>
                   <BitcraftPlayerSectionsMenu :player-id="String(route.params.id)" :selected="selectedSection" @select="sectionsOpen = false" />
                </template>
              </USlideover>
          </div>
          <div class="flex items-start gap-4">
          <aside id="desktop-player-menu"
            class="sticky top-4 hidden shrink-0 rounded-xl border border-gray-200 bg-white/70 p-3 shadow-sm dark:border-gray-800 dark:bg-gray-900/40 lg:block"
            :class="desktopSidebarOpen ? 'w-64' : 'w-16'">
            <div class="flex items-center gap-2 py-1" :class="desktopSidebarOpen ? 'justify-between px-2' : 'justify-center'">
              <p v-if="desktopSidebarOpen" class="text-sm font-semibold">Player information</p>
              <UButton :icon="desktopSidebarOpen ? 'i-lucide-panel-left-close' : 'i-lucide-panel-left-open'" color="neutral" variant="ghost" size="sm"
                :aria-label="desktopSidebarOpen ? 'Collapse player menu' : 'Expand player menu'" :aria-expanded="desktopSidebarOpen" aria-controls="desktop-player-menu"
                @click="desktopSidebarOpen = !desktopSidebarOpen" />
            </div>
            <BitcraftPlayerSectionsMenu :player-id="String(route.params.id)" :selected="selectedSection" :collapsed="!desktopSidebarOpen" />
          </aside>
          <div class="min-w-0 flex-1">
        <UCard v-if="selectedSection === 'overview'" :ui="{ body: 'p-4' }">
          <div class="flex flex-col gap-3">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">Overview</h2>
              <UBadge v-if="playerData.player_action_state" color="info" variant="soft">
                {{ playerData.player_action_state }}
              </UBadge>
            </div>
            <div v-if="claims.length" class="flex flex-wrap gap-2">
              <NuxtLink
                v-for="claim in claims"
                :key="claim.entity_id.toString()"
                :to="{ name: 'claims-id', params: { id: claim.entity_id.toString() } }"
              >
                <UBadge color="neutral" variant="soft"> Claim: {{ claim.name }} </UBadge>
              </NuxtLink>
            </div>
            <UEmpty
              v-else
              icon="i-lucide-flag"
              title="No claims"
              description="This player does not own any claims yet."
            />
          </div>
        </UCard>

        <LazyBitcraftPlayerStats
          v-if="selectedSection === 'stats'"
          :key="String(route.params.id)"
          :player-id="String(route.params.id)"
          :toolbelt="tools"
          @resync-toolbelt="refreshInventory({ dedupe: 'defer' })"
        />

        <LazyBitcraftPlayerEquipment
          v-if="selectedSection === 'equipment'"
          :key="String(route.params.id)"
          :equipment="equipment"
          :status="equipmentStatus"
          @refresh="refreshEquipment({ dedupe: 'defer' })"
        />

        <div v-if="selectedSection === 'deployables'">
        <UCard v-if="deployables && deployables.length" :ui="{ body: 'p-4' }">
          <div class="flex flex-col gap-2">
            <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">Deployables</h2>
            <div class="flex flex-col gap-2 sm:flex-row sm:flex-wrap sm:items-start">
              <div
                v-for="deployable in deployables"
                :key="deployable.id"
                class="flex max-w-full items-center gap-3 rounded-lg border border-gray-200 p-3 dark:border-gray-800 sm:w-fit"
              >
                <bitcraft-inventory-img
                  :item="deployable.collectible_desc"
                  :width="48"
                  :height="48"
                  class="size-12 shrink-0"
                />
                <div class="min-w-0">
                  <p
                    class="text-sm font-semibold"
                    :class="deployable.activated ? 'text-green-600 dark:text-green-400' : 'text-gray-900 dark:text-gray-100'"
                  >
                    {{ deployable.collectible_desc.name }}
                  </p>
                  <p class="text-xs text-gray-500 dark:text-gray-400">
                    Amount: {{ numberFormat.format(deployable.count) }}
                  </p>
                </div>
              </div>
            </div>
          </div>
        </UCard>
        <UEmpty v-else icon="i-lucide-package" title="No deployables" />
        </div>

        <LazyBitcraftPlayerPlaceables
          v-if="selectedSection === 'placeables' || selectedSection === 'farming'"
          :key="selectedSection"
          :farming="selectedSection === 'farming'"
          :player-id="String(route.params.id)"
        />

        <UCard v-if="selectedSection === 'crafting'" :ui="{ body: 'p-4' }">
          <template #header><h2 class="text-lg font-semibold">Crafting projects</h2></template>
          <ClaimTabCrafting :player-id="String(route.params.id)" />
        </UCard>
        <LazyBitcraftPlayerExperienceHistory v-if="selectedSection === 'xp_history'" :player-id="String(route.params.id)" />

        <div v-if="selectedSection === 'skills'">
        <UCard v-if="expeirence" :ui="{ body: 'p-4' }">
          <div class="flex flex-col gap-2">
              <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">Skills</h2>
              <p v-if="equipmentStatus === 'error'" class="text-xs text-muted">
                Equipped charms and instruments are unavailable.
              </p>
            <div class="grid gap-2 lg:grid-cols-3 xl:grid-cols-4">
              <LazyBitcraftPlayerSkill
                v-for="[skill, xp_info] of Object.entries(expeirence)"
                :key="skill"
                :xp_info="xp_info"
                :skill="skill"
                :tools="tools"
                :equipment-slots="professionEquipment.get(skill)"
                :tool-powers="skillToolPowers"
                :previous-rank="rankSnapshotsByLabel.get(skill)?.previous_rank"
                :snapshot-rank="rankSnapshotsByLabel.get(skill)?.current_rank"
              />
            </div>
            <p class="text-xs text-gray-500">Rank changes compare with the captured snapshot; the exact time of a rank change is not recorded. A missing change means no snapshot is available.</p>
            <div v-if="extraRankSnapshots.length" class="grid gap-2 sm:grid-cols-3">
              <div v-for="snapshot in extraRankSnapshots" :key="snapshot.board" class="rounded-lg bg-gray-200 p-3 text-sm dark:bg-zinc-900">
                <p class="font-semibold">{{ snapshot.label }}</p>
                <p v-if="snapshot.current_rank != null">Rank #{{ numberFormat.format(snapshot.current_rank) }}
                  <span v-if="Number(snapshot.previous_rank) > Number(snapshot.current_rank)" class="text-green-600 dark:text-green-400">▲ {{ numberFormat.format(Number(snapshot.previous_rank) - Number(snapshot.current_rank)) }}</span>
                  <span v-else-if="Number(snapshot.previous_rank) < Number(snapshot.current_rank)" class="text-red-600 dark:text-red-400">▼ {{ numberFormat.format(Number(snapshot.current_rank) - Number(snapshot.previous_rank)) }}</span>
                  <span v-else> no change</span>
                </p>
                <p v-else>Current rank unavailable</p>
                <p class="text-xs text-gray-500">Previously #{{ numberFormat.format(snapshot.previous_rank) }} · Snapshot {{ rankSnapshotTime(snapshot.captured_at) }}</p>
              </div>
            </div>
          </div>
        </UCard>
         <UProgress v-else-if="experienceStatus === 'pending' || experienceStatus === 'idle'" color="neutral" />
         <UEmpty v-else icon="i-lucide-chart-line" title="No skills available" />
        </div>

         <div v-if="selectedSection === 'traveler_tasks'">
        <UCard v-if="travelerTaskGroups.length" :ui="{ body: 'p-4' }">
          <div class="flex flex-col gap-3">
            <div class="flex flex-wrap items-center justify-between gap-2">
              <div>
                <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">
                  Traveler tasks
                </h2>
                <p class="text-xs text-gray-500 dark:text-gray-400">
                  {{ travelerTaskSummary.completed }}/{{ travelerTaskSummary.total }} completed
                </p>
              </div>
              <USwitch v-model="showTravelerTasks" label="Show tasks" />
            </div>
            <div v-if="showTravelerTasks" class="grid gap-2 lg:grid-cols-2">
              <div
                v-for="group in travelerTaskGroups"
                :key="group.npcName"
                class="rounded-lg border border-gray-200 p-3 dark:border-gray-800"
              >
                <div class="flex flex-wrap items-center justify-between gap-2">
                  <p class="text-sm font-semibold text-gray-900 dark:text-gray-100">
                    {{ group.npcName }}
                  </p>
                  <UBadge color="neutral" variant="soft">
                    {{ group.completedCount }}/{{ group.totalCount }} completed
                  </UBadge>
                </div>
                <div class="mt-3 grid gap-3 sm:grid-cols-2 lg:grid-cols-3">
                  <div
                    v-for="(entry, index) in group.items"
                    :key="`${group.npcName}-${index}`"
                    class="rounded-md border border-gray-200 p-2 text-xs dark:border-gray-800"
                  >
                    <p class="font-semibold text-gray-900 dark:text-gray-100">
                      {{
                        entry.item.item_type === "Item"
                          ? itemsAndCargoAllData?.item_desc?.[entry.item.item_id]?.name
                          : itemsAndCargoAllData?.cargo_desc?.[entry.item.item_id]?.name
                      }}
                    </p>
                    <p class="text-gray-500 dark:text-gray-400">
                      Qty: {{ numberFormat.format(entry.item.quantity) }}
                    </p>
                    <UBadge
                      class="mt-2"
                      :color="entry.task.completed ? 'success' : 'warning'"
                      variant="soft"
                    >
                      {{ entry.task.completed ? "Completed" : "Pending" }}
                    </UBadge>
                  </div>
                </div>
              </div>
            </div>
          </div>
        </UCard>
         <UProgress v-else-if="[npcStatus, travelerTasksStatus].some((status) => status === 'pending' || status === 'idle')" color="neutral" />
         <UEmpty v-else icon="i-lucide-list" title="No traveler tasks available" />
        </div>

         <div v-if="selectedSection === 'inventories'">
        <UCard v-if="inventoryData?.inventorys.length || houseInventories?.length || houses?.length" :ui="{ body: 'p-4' }">
          <div class="flex flex-col gap-2">
            <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">Inventories</h2>
            <UInput
              v-model="inventorySearch"
              icon="i-lucide-search"
              placeholder="Search all inventories for an item or cargo…"
              aria-label="Search all inventories for an item or cargo"
              class="w-full"
            >
              <template v-if="inventorySearch" #trailing>
                <UButton
                  icon="i-lucide-x"
                  color="neutral"
                  variant="link"
                  size="xs"
                  aria-label="Clear inventory search"
                  @click="inventorySearch = ''"
                />
              </template>
            </UInput>
            <p class="text-xs text-gray-500 dark:text-gray-400">
              Search items and cargo by name across player inventories and selected house storage.
            </p>
            <fieldset v-if="storageHouses.length" class="flex flex-wrap gap-x-5 gap-y-2 py-2">
              <legend class="mb-2 text-sm font-medium text-gray-700 dark:text-gray-200">
                Include house storage
              </legend>
              <UCheckbox
                v-for="house in storageHouses"
                :key="house.entity_id.toString()"
                :model-value="isHouseSelected(house)"
                @update:model-value="setHouseSelected(house, $event)"
              >
                <template #label>
                  <BitcraftPlayerName :player-id="house.owner_entity_id">{{ house.owner_username || "Unknown owner" }}</BitcraftPlayerName>
                  (Region <bitcraft-region :region="house.region_index" />)
                </template>
              </UCheckbox>
            </fieldset>
            <UEmpty
              v-if="inventorySearchQuery && !filteredInventoryList.length"
              icon="i-lucide-search"
              title="No matching items in inventories"
              description="Try another name."
            />
            <div class="inventory-masonry pt-2">
              <div
                v-for="inventory in visibleInventories"
                :key="inventory.entity_id"
                class="inventory-masonry-item"
              >
                <Inventory
                  :inventory="inventory"
                  :label="String(inventory.entity_id) === String(mainInventory?.entity_id) ? 'Player Inventory' : undefined"
                  :house="houseByInventory.get(String(inventory.entity_id))"
                  :search="inventorySearchQuery"
                  show-region
                />
              </div>
            </div>
            <UButton
              v-if="visibleInventoryCount < filteredInventoryList.length"
              color="neutral"
              variant="soft"
              class="self-center"
              @click="visibleInventoryCount += inventoryPageSize"
            >
              Show more inventories ({{ filteredInventoryList.length - visibleInventoryCount }} remaining)
            </UButton>
          </div>
        </UCard>
        <UProgress v-else-if="houseInventoriesStatus === 'idle' || houseInventoriesStatus === 'pending'" color="neutral" />
        <UEmpty v-else icon="i-lucide-package" title="No inventories available" />
        </div>

         <div v-if="selectedSection === 'houses'">
        <UCard v-if="houses && houses.length" :ui="{ body: 'p-4' }">
          <div class="flex flex-col gap-2">
            <h2 class="text-lg font-semibold text-gray-900 dark:text-gray-100">
              Accessible houses ({{ houses.length }})
            </h2>
            <div class="flex flex-col gap-4 pt-2">
              <div
                v-for="house in houses"
                :key="house.entity_id.toString()"
                class="rounded-lg border border-gray-200 p-3 dark:border-gray-800"
              >
                <house-details
                  :house="house"
                  :search="inventorySearchQuery"
                  :shared-inventories="houseInventoryById.get(String(house.entity_id))"
                  :shared-inventories-pending="houseInventoriesStatus === 'pending' || houseInventoriesStatus === 'idle'"
                ></house-details>
              </div>
            </div>
          </div>
        </UCard>
         <UProgress v-else-if="housesStatus === 'pending' || housesStatus === 'idle'" color="neutral" />
         <UEmpty v-else icon="i-lucide-house" title="No accessible houses" />
        </div>
          </div>
        </div>
        </div>
      </div>
    </template>
    <template v-else>
      <UEmpty
        icon="i-lucide-user-x"
        title="Player not found"
        description="We couldn’t find a player with that ID."
      />
    </template>
  </UContainer>
</template>

<style scoped>
.inventory-masonry {
  column-count: 1;
  column-gap: 1rem;
}

.inventory-masonry-item {
  break-inside: avoid;
}

@media (min-width: 80rem) {
  .inventory-masonry:has(> .inventory-masonry-item:nth-child(2)) {
    column-count: 2;
  }
}
</style>
