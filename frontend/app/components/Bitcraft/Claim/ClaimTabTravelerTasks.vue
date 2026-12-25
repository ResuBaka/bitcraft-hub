<script setup lang="ts">
const props = defineProps<{
  travelerTaskRows: {
    taskId: string;
    players: bigint[];
    items: {
      key: string;
      quantity: number;
      name?: string;
      color?: string;
      icon: string | null;
    }[];
    npc_name: string;
  }[];
  claimMembers: Record<string, { user_name: string }>;
  numberFormat: Intl.NumberFormat;
}>();

const config = useConfigStore();
const router = useRouter();
// The same player can appear in dozens of rows. Resolve one link per player
// and keep native link behavior for modified clicks and opening new tabs.
const playerLinks = computed(() => {
  const links = new Map<bigint, string>();
  for (const task of props.travelerTaskRows) {
    for (const id of task.players) {
      if (!links.has(id)) links.set(id, router.resolve(`/players/${id}`).href);
    }
  }
  return links;
});
</script>

<template>
  <div class="overflow-x-auto">
    <table class="min-w-full text-left text-sm text-muted">
      <thead class="border-b border-accented text-xs tracking-widest uppercase">
        <tr>
          <th v-for="header in ['Items', 'Name', 'NPC', 'Players', 'User names']" :key="header" scope="col" class="p-4">
            {{ header }}
          </th>
        </tr>
      </thead>
      <tbody class="divide-y divide-default">
        <tr v-if="!travelerTaskRows.length">
          <td colspan="5" class="py-6 text-center">No data</td>
        </tr>
        <tr v-for="task in travelerTaskRows" :key="task.taskId" class="align-top">
          <td class="p-4">
            <div class="flex flex-wrap gap-2">
              <div v-for="item in task.items" :key="item.key" class="relative">
                <picture v-if="item.icon">
                  <source :srcset="`${item.icon}.jxl`" type="image/jxl" />
                  <source :srcset="`${item.icon}.avif`" type="image/avif" />
                  <img
                    :src="`${item.icon}.webp`"
                    alt=""
                    loading="lazy"
                    decoding="async"
                    class="h-10 w-10 rounded-md object-contain"
                  />
                </picture>
                <span class="absolute -right-2 -top-2 rounded-full bg-gray-900 px-1 text-[10px] font-semibold text-white dark:bg-gray-100 dark:text-gray-900">
                  {{ numberFormat.format(item.quantity) }}
                </span>
              </div>
            </div>
          </td>
          <td class="space-y-1 p-4 whitespace-nowrap">
            <div v-for="item in task.items" :key="item.key" :class="item.color">{{ item.name }}</div>
          </td>
          <td class="p-4">{{ task.npc_name }}</td>
          <td class="p-4">{{ task.players.length }}</td>
          <td class="p-4">
            <div class="flex flex-wrap gap-2">
              <a
                v-for="playerId in task.players"
                :key="String(playerId)"
                :href="playerLinks.get(playerId)"
                class="inline-flex items-baseline gap-1 font-semibold whitespace-nowrap text-gray-900 hover:underline dark:text-gray-100"
                @click.left.exact.prevent="router.push(`/players/${playerId}`)"
              >
                {{ claimMembers[playerId.toString()]?.user_name }}
                <UIcon v-if="config.isPlayerHighlighted(playerId)" name="i-lucide-star" class="size-[0.85em] shrink-0 text-amber-500" aria-label="Highlighted player" />
              </a>
            </div>
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
