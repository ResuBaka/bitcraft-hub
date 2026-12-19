<script setup lang="ts">
const selected = defineModel<string>();
const search = ref("");
const { open, pending, options: claims } = useDirectoryOptions("claims", search);
const options = computed(() => {
  const items = claims.value.map(({ value, label }) => ({ value, label: `${label} (#${value})` }));
  for (const id of [search.value.trim(), selected.value]) {
    if (id && /^\d+$/.test(id) && !items.some((i) => i.value === id))
      items.unshift({ value: id, label: `Claim #${id}` });
  }
  return items;
});
</script>
<template>
  <UFormField label="Claim">
    <UInputMenu open-on-click
      v-model="selected"
      v-model:open="open"
      v-model:search-term="search"
      :items="options"
      value-key="value"
      ignore-filter
      class="w-full"
      placeholder="Search by name or enter a claim ID"
      :loading="pending"
    />
  </UFormField>
</template>
