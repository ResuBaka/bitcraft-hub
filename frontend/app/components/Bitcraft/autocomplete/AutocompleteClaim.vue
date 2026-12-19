<script setup lang="ts">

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
const claim = ref<string>("");
const claim_id = ref<string | null>(null);
const router = useRouter();

const { open, term, pending, options: claimOptions } = useDirectoryOptions("claims", claim);
watch(term, (value) => {
  if (value) void router.push({ query: { claim: value } });
});

watch(claim, (value) => {
  emit("search_changed", value);
});

watch(claim_id, (value) => {
  if (!value) {
    return;
  }

  emit("model_changed", BigInt(value));
});
</script>

<template>
  <UInputMenu open-on-click
    v-model:open="open"
    v-model="claim_id"
    v-model:search-term="claim"
    :items="claimOptions"
    value-key="value"
    label-key="label"
    icon="i-lucide-search"
    placeholder="Search or select a claim"
    :loading="pending"
    clear
  />
</template>
