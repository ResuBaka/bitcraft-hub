<script setup lang="ts">
import type { PlanField } from "~/utils/claimPlanner";

const separate = defineModel<PlanField[]>({ required: true });
const types = [
  { value: "claim", label: "Claim tiles" },
  { value: "tile", label: "Paving" },
  { value: "building", label: "Buildings" },
] satisfies { value: PlanField; label: string }[];
</script>

<template>
  <div class="space-y-1">
    <UCheckboxGroup v-model="separate" :items="types" legend="Import into separate layers" />
    <p class="text-xs text-muted">
      Each checked type gets its own layer. Unchecked types are imported together.
    </p>
  </div>
</template>
