<script setup lang="ts">

const player = ref<string>("");
const player_id = ref<string | null>(null);
const router = useRouter();

const emit = defineEmits({
  search_changed(payload: string) {
    // return `true` or `false` to indicate
    // validation pass / fail
  },
  model_changed(payload: bigint) {
    // return `true` or `false` to indicate
    // validation pass / fail
  },
});

const { open, term, pending, options: playerOptions } = useDirectoryOptions("players", player);
watch(term, (value) => {
  if (value) void router.push({ query: { player: value } });
});

watch(player, (value) => {
  emit("search_changed", value);
});

watch(player_id, (value) => {
  if (!value) {
    return;
  }

  emit("model_changed", BigInt(value));
});
</script>

<template>
  <UInputMenu open-on-click
    v-model:open="open"
    v-model="player_id"
    v-model:search-term="player"
    :items="playerOptions"
    value-key="value"
    label-key="label"
    icon="i-lucide-search"
    placeholder="Search or select a player"
    :loading="pending"
    clear
  />
</template>
