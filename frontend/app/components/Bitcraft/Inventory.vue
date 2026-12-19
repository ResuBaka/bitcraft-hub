<script setup lang="ts">
import InventoryImg from "~/components/Bitcraft/InventoryImg.vue";
import ItemHint from "./ItemHint.vue";
import type { InventoryChangelog } from "~/types/InventoryChangelog";
import type { ItemCargo } from "~/types/ItemCargo";
import type { ResolvedInventory } from "~/types/ResolvedInventory";
import type { HouseResponse } from "~/types/HouseResponse";
import { rarityToBorderClass } from "~/utils";
import type { ItemSlotResolved } from "~/types/ItemSlotResolved";

const AutocompleteItem = defineAsyncComponent(() => import("./autocomplete/AutocompleteItem.vue"));
const AutocompleteUser = defineAsyncComponent(() => import("./autocomplete/AutocompleteUser.vue"));
const InventoryChanges = defineAsyncComponent(() => import("./InventoryChanges.vue"));

const props = defineProps<{
  inventory: ResolvedInventory;
  label?: string;
  search?: string;
  showRegion?: boolean;
  house?: HouseResponse;
}>();

const visiblePockets = computed(() => {
  const term = props.search?.trim().toLowerCase();
  return props.inventory.pockets.filter((pocket): pocket is OccupiedPocket =>
    !!pocket.contents && (!term || pocket.contents.item.name.toLowerCase().includes(term)),
  );
});

// Only a single slot can show a tooltip. Keep the actual focusable elements
// mounted while moving the tooltip between slots.
type OccupiedPocket = ItemSlotResolved & { contents: NonNullable<ItemSlotResolved["contents"]> };
const hint = shallowRef<{ anchor: HTMLElement; pocket: OccupiedPocket }>();
let hintTimer: ReturnType<typeof setTimeout> | undefined;
function hideHint() {
  clearTimeout(hintTimer);
  hint.value = undefined;
}
function showHint(event: FocusEvent | PointerEvent, pocket: OccupiedPocket) {
  if ("pointerType" in event && event.pointerType === "touch") return;
  hideHint();
  const next = { anchor: event.currentTarget as HTMLElement, pocket };
  if (event.type === "focus") hint.value = next;
  else hintTimer = setTimeout(() => { hint.value = next; }, 250);
}
watch(visiblePockets, hideHint);
onScopeDispose(hideHint);

function capacity(pocket: OccupiedPocket) {
  return Number(pocket.volume) / (pocket.contents.item.volume || 1);
}

const showChangelog = ref(false);
const playerId = ref<bigint | null>();
const itemObjects = ref<ItemCargo[]>([]);
const inventoryChangesStartDay = ref<string>();
const inventoryChangesEndDay = ref<string>();
const numberFormat = new Intl.NumberFormat(undefined, {
  notation: "compact",
  compactDisplay: "short",
  maximumFractionDigits: 2,
  maximumSignificantDigits: 3,
});

const slots = computed(() => {
  const { pockets, cargo_index } = props.inventory;
  const itemCount = Math.min(pockets.length, Math.max(0, cargo_index));
  let items = 0;
  let cargo = 0;
  for (const [index, pocket] of pockets.entries()) {
    if (!pocket.contents) continue;
    if (index < itemCount) items++;
    else cargo++;
  }
  return { items, cargo, itemCount, cargoCount: pockets.length - itemCount };
});

const inventoryLabel = computed(() => {
  if (props.label) return props.label;
  if (!props.inventory) {
    return "Inventory";
  }
  return props.inventory.nickname || props.inventory.entity_id?.toString();
});

const { data: InventoryChangesFetch } = useActiveFetchMsPack<InventoryChangelog[]>(
  `inventory-history:${useId()}`,
  () => showChangelog.value,
  () => `/api/bitcraft/inventorys/changes/${props.inventory.entity_id}`,
  {
    query: computed(() => ({
      per_page: 20,
      item_id: itemObjects.value.length ? itemObjects.value.map((item) => item.id) : undefined,
      item_type: itemObjects.value.length ? itemObjects.value.map((item) => item.type) : undefined,
      user_id: playerId.value?.toString(),
      start_day: inventoryChangesStartDay.value,
      end_day: inventoryChangesEndDay.value,
    })),
  },
);

const updateInventoryChangesRange = (range: { startDay: string; endDay: string }) => {
  inventoryChangesStartDay.value = range.startDay;
  inventoryChangesEndDay.value = range.endDay;
};
</script>

<template>
  <div v-if="inventory" v-bind="$attrs" class="inventory-root">
    <UCard
      class="mb-6"
      :ui="{ header: 'p-4', body: 'p-2 sm:p-2', footer: showChangelog ? 'p-4' : 'sm:p-0 p-4' }"
    >
      <template #header>
        <div class="inventory-header">
          <div class="inventory-title">
            <h3 class="inventory-name">{{ inventoryLabel }}</h3>
            <div v-if="house" class="inventory-claim">
              House: <BitcraftPlayerName :player-id="house.owner_entity_id">{{ house.owner_username || house.owner_entity_id || house.entity_id }}</BitcraftPlayerName>
              <span>(<bitcraft-region :region="house.region_index" /> · {{ house.entity_id }})</span>
            </div>
            <div class="inventory-stats-row">
              <div class="inventory-stat">
                <span class="inventory-stat-label">Item</span>
                <span class="inventory-stat-value">
                  {{ slots.items }}/{{ slots.itemCount }}
                </span>
                <div class="inventory-stat-bar" aria-hidden="true"></div>
              </div>
              <div class="inventory-stat">
                <span class="inventory-stat-label">Cargo</span>
                <span class="inventory-stat-value">
                  {{ slots.cargo }}/{{ slots.cargoCount }}
                </span>
                <div class="inventory-stat-bar" aria-hidden="true"></div>
              </div>
            </div>
            <div v-if="inventory.claim" class="inventory-claim">
              <span>Claim</span>
              <NuxtLink
                class="inventory-claim-link"
                :to="{ name: 'claims-id', params: { id: inventory.claim.entity_id.toString() } }"
              >
                {{ inventory.claim.name }}
                <span class="inventory-claim-region">
                  (<bitcraft-region :region="inventory.claim.region" />)
                </span>
              </NuxtLink>
            </div>
          </div>
          <div class="inventory-controls">
            <div v-if="showRegion && inventory.region != null" class="inventory-region">
              <span>Region</span>
              <bitcraft-region :region="inventory.region" />
            </div>
            <USwitch v-model="showChangelog" label="Show changelog" />
          </div>
        </div>
      </template>

      <div>
        <div class="inventory-grid">
          <div v-for="(pocket, index) in visiblePockets" :key="index" class="inventory-slot">
            <div
              class="inventory-slot-box"
              :class="`background-color-tier-${pocket.contents.item.tier} ${rarityToBorderClass(pocket.contents.item.rarity)}`"
              role="img"
              :aria-label="pocket.contents.item.name"
              :aria-description="`${pocket.contents.item.rarity}, tier ${pocket.contents.item.tier}, volume ${pocket.contents.quantity}/${numberFormat.format(capacity(pocket))}`"
              tabindex="0"
              @pointerenter="showHint($event, pocket)"
              @pointerleave="hideHint"
              @focus="showHint($event, pocket)"
              @blur="hideHint"
              @keydown.esc="hideHint"
            >
              <div class="tier-label">T{{ pocket.contents.item.tier }}</div>
              <div class="item-icon">
                <InventoryImg :item="pocket.contents.item" width="85%" height="85%" />
              </div>
              <div
                class="quantity-badge"
                :class="
                  capacity(pocket) === pocket.contents.quantity
                    ? 'text-green-700'
                    : ''
                "
              >
                {{ numberFormat.format(pocket.contents.quantity) }}
              </div>
            </div>
          </div>
        </div>
        <ItemHint
          v-if="hint"
          :reference="hint.anchor"
          :label="hint.pocket.contents.item_type"
          :item="hint.pocket.contents.item"
          :open="true"
          @update:open="!$event && hideHint()"
        >
          <span hidden />
          <template #details>
            <dl class="flex justify-between gap-4">
              <dt class="text-muted">Volume</dt>
              <dd class="font-semibold tabular-nums">
                {{ hint.pocket.contents.quantity }}/{{ numberFormat.format(capacity(hint.pocket)) }}
              </dd>
            </dl>
          </template>
        </ItemHint>
      </div>

      <template #footer>
        <div v-if="showChangelog" class="inventory-changelog">
          <div class="inventory-changelog-header">History &amp; Changes</div>
          <div class="inventory-filters">
            <AutocompleteUser @model_changed="(item) => (playerId = item)" />
            <AutocompleteItem @model_changed="(items) => (itemObjects = items)" />
          </div>
          <InventoryChanges
            :items="InventoryChangesFetch"
            @range-changed="updateInventoryChangesRange"
          />
        </div>
      </template>
    </UCard>
  </div>
</template>

<style scoped>
.inventory-root {
  width: 100%;
}

.inventory-header {
  display: flex;
  flex-wrap: wrap;
  gap: 16px;
  justify-content: space-between;
  align-items: flex-start;
}

.inventory-title {
  display: grid;
  gap: 6px;
}

.inventory-name {
  font-size: 1.4rem;
  font-weight: 700;
  margin: 0;
}

.inventory-region,
.inventory-claim {
  display: flex;
  flex-wrap: wrap;
  gap: 8px;
  font-size: 0.9rem;
  color: rgba(148, 163, 184, 0.9);
}

.inventory-claim-link {
  font-weight: 600;
  color: rgb(var(--color-primary-500));
  text-decoration: none;
}

.inventory-claim-link:hover {
  text-decoration: underline;
}

.inventory-claim-region {
  font-weight: 500;
  color: rgba(148, 163, 184, 0.8);
}

.inventory-controls {
  display: flex;
  align-items: center;
  gap: 12px;
}

.inventory-stats-row {
  display: flex;
  flex-wrap: wrap;
  gap: 16px;
  align-items: center;
}

.inventory-stat {
  display: grid;
  grid-template-columns: auto auto;
  column-gap: 6px;
  row-gap: 4px;
  align-items: baseline;
  min-width: 140px;
}

.inventory-stat-label {
  display: inline-block;
  font-size: 0.75rem;
  text-transform: uppercase;
  letter-spacing: 0.12em;
  color: rgba(148, 163, 184, 0.8);
}

.inventory-stat-value {
  font-size: 0.9rem;
  font-weight: 600;
  color: rgb(var(--color-gray-200));
}

.inventory-stat-bar {
  grid-column: 1 / -1;
  width: 120px;
  height: 2px;
  border-radius: 999px;
  background: rgba(148, 163, 184, 0.35);
}

.inventory-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, 68px);
  gap: 10px;
  justify-content: start;
}

.inventory-slot {
  display: flex;
  justify-content: center;
  align-items: center;
}

.inventory-slot-box {
  width: 68px;
  height: 68px;
  cursor: default;
  overflow: hidden;
  transition: all 0.2s ease;
  border: 4px solid rgba(148, 163, 184, 0.2);
  display: grid;
  place-items: center;
  position: relative;
  box-shadow: 0 10px 20px rgba(15, 23, 42, 0.2);
}

.item-icon {
  opacity: 0.8;
  user-select: none;
  width: 100%;
  height: 100%;
  display: grid;
  place-items: center;
  padding: 6px;
}

.quantity-badge {
  position: absolute;
  bottom: 0px;
  right: 4px;
  font-size: 0.9rem;
  font-weight: 800;
  text-shadow: 0px 0px 3px rgba(15, 23, 42, 0.6);
}

.tier-label {
  position: absolute;
  top: 8px; /* Adjusted to sit just below or on the 4px border */
  left: 4px;
  font-size: 0.9rem;
  font-weight: 900;
  line-height: 1;
  text-transform: uppercase;
  user-select: none;
  /* Optional: gives it a slight shadow to pop against dark icons */
  color: rgba(226, 232, 240, 0.95);
  text-shadow: 0px 0px 2px rgba(15, 23, 42, 0.6);
}

.inventory-changelog {
  display: grid;
  gap: 16px;
}

.inventory-changelog-header {
  font-size: 1rem;
  font-weight: 600;
  text-transform: uppercase;
  letter-spacing: 0.08em;
}

.inventory-filters {
  display: grid;
  gap: 12px;
  grid-template-columns: repeat(auto-fit, minmax(220px, 1fr));
}

@media (max-width: 640px) {
  .inventory-controls {
    width: 100%;
  }

  .inventory-grid {
    grid-template-columns: repeat(auto-fill, 60px);
  }

  .inventory-slot-box {
    width: 60px;
    height: 60px;
  }
}
</style>
