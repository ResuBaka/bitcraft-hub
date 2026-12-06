<script setup lang="ts">
import { refDebounced } from "@vueuse/core";
import type { ClaimResponse } from "~/types/ClaimResponse";
const selected = defineModel<string>();
const search = ref("");
const term = refDebounced(search, 250);
const { data: claims, status: claimStatus } = useLazyFetchMsPack<ClaimResponse>(
  () => `/api/bitcraft/claims?per_page=20&search=${encodeURIComponent(term.value)}`,
  { server: false },
);
const options = computed(() => {
  const items = (claims.value?.claims ?? []).map((c) => ({
    value: String(c.entity_id),
    label: `${c.name} (#${c.entity_id})`,
  }));
  for (const id of [search.value.trim(), selected.value]) {
    if (id && /^\d+$/.test(id) && !items.some((i) => i.value === id))
      items.unshift({ value: id, label: `Claim #${id}` });
  }
  return items;
});
</script>
<template>
  <UFormField label="Claim">
    <UInputMenu
      v-model="selected"
      v-model:search-term="search"
      :items="options"
      value-key="value"
      ignore-filter
      class="w-full"
      placeholder="Search by name or enter a claim ID"
      :loading="claimStatus === 'pending'"
    />
  </UFormField>
</template>
