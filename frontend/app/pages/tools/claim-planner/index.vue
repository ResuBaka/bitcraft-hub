<script setup lang="ts">
import { editCodeKey, type CreatedPlan } from "~/utils/claimPlanner";
import { useStorage } from "@vueuse/core";

useSeoMeta({ title: "Claim Planner", description: "Design a BitCraft claim with other players." });
const baseURL = useRuntimeConfig().public.api.base;
const name = ref("");
const saving = ref(false);
const error = ref("");
const recent = useStorage<{ id: string; name: string }[]>("claim-planner:recent", [], undefined, {
  initOnMounted: true,
});

const created = ref<CreatedPlan>();
const copyNotice = ref("");
async function showCreated(result: CreatedPlan | string, title: string) {
  // During a rolling upgrade the previous API still returns a URL id.
  if (typeof result === "string") {
    await navigateTo("/tools/claim-planner/" + result);
    return;
  }
  created.value = result;
  recent.value = [
    { id: result.id, name: title },
    ...recent.value.filter((p) => p.id !== result.id),
  ].slice(0, 12);
  try {
    localStorage.setItem(editCodeKey(result.id), result.edit_code);
  } catch {
    copyNotice.value = "This browser could not save the code. Copy it before opening the plan.";
  }
}
async function copyCode() {
  if (!created.value) return;
  try {
    await navigator.clipboard.writeText(created.value.edit_code);
    copyNotice.value = "Edit code copied.";
  } catch {
    copyNotice.value = "Select the code above to copy it.";
  }
}

const query = useRoute().query;
const fromClaim =
  typeof query.claim === "string" && /^\d+$/.test(query.claim) ? query.claim : undefined;
const selected = ref<string | undefined>(fromClaim);
const importing = ref(false);
const separateLayers = useClaimImportFields();
const importError = ref("");
async function importClaim() {
  if (!selected.value || importing.value) return;
  importing.value = true;
  importError.value = "";
  try {
    const result = await $fetch<CreatedPlan | string>(
      `/api/bitcraft/claim-plans/import/${selected.value}`,
      {
        baseURL,
        method: "POST",
        body: { separate_layers: separateLayers.value },
        retry: 0,
      },
    );
    await showCreated(result, "Imported claim " + selected.value);
  } catch (e) {
    const message = (e as { data?: unknown }).data;
    importError.value = typeof message === "string" ? message : "Could not import this claim.";
  } finally {
    importing.value = false;
  }
}

async function createPlan() {
  if (!name.value.trim() || saving.value) return;
  saving.value = true;
  error.value = "";
  try {
    const result = await $fetch<CreatedPlan | string>("/api/bitcraft/claim-plans", {
      baseURL,
      method: "POST",
      body: { name: name.value.trim() },
      retry: 0,
      timeout: 10000,
    });
    await showCreated(result, name.value.trim());
  } catch {
    error.value = "Could not create the plan. Please try again.";
  } finally {
    saving.value = false;
  }
}
</script>

<template>
  <UContainer class="max-w-3xl space-y-6 py-8">
    <UCard v-if="created">
      <div class="space-y-3">
        <h1 class="text-xl font-semibold">Save your plan’s edit code</h1>
        <p>
          Keep this code and your private management link. A URL alone opens the plan read-only.
          Give editors the code separately from their edit link.
        </p>
        <code class="block select-all font-mono" aria-label="Plan edit code">{{
          created.edit_code
        }}</code>
        <div class="flex flex-wrap gap-2">
          <UButton variant="subtle" @click="copyCode">Copy edit code</UButton>
          <UButton :to="'/tools/claim-planner/' + created.id">Open plan</UButton>
        </div>
        <p v-if="copyNotice" role="status">{{ copyNotice }}</p>
      </div>
    </UCard>
    <template v-else>
      <div>
        <p class="text-sm text-muted">Tools / Claim Planner</p>
        <h1 class="mt-2 text-3xl font-semibold">Plan a claim</h1>
        <p class="mt-2 text-muted">
          Lay out paving, mark claimed hexes and place buildings on shared layers. Keep your
          management link private and share separate read-only or edit links, with an optional
          password for each.
        </p>
      </div>
      <UCard>
        <form class="space-y-3" @submit.prevent="createPlan">
          <UFormField label="Plan name">
            <UInput
              v-model="name"
              class="w-full"
              placeholder="Riverside settlement"
              maxlength="80"
              required
            />
          </UFormField>
          <UButton type="submit" icon="i-lucide-plus" :loading="saving" :disabled="!name.trim()"
            >Create plan</UButton
          >
          <p v-if="error" role="alert" class="text-error">{{ error }}</p>
        </form>
      </UCard>
      <UCard id="import-claim">
        <form class="space-y-3" @submit.prevent="importClaim">
          <h2 class="font-semibold">Import a live claim</h2>
          <p class="text-sm text-muted">
            Create a new plan from the claim’s current overworld tiles, standalone paving and
            buildings. Buildings keep their occupied hexes and orientation.
          </p>
          <ClaimPlannerClaimPicker v-model="selected" />
          <ClaimPlannerImportLayers v-model="separateLayers" />
          <UButton type="submit" icon="i-lucide-import" :loading="importing" :disabled="!selected"
            >Import as new plan</UButton
          >
          <p v-if="importError" role="alert" class="text-error">{{ importError }}</p>
        </form>
      </UCard>
      <div v-if="recent.length">
        <h2 class="font-semibold">Recently opened on this device</h2>
        <ul class="mt-2 space-y-2">
          <li v-for="plan in recent" :key="plan.id">
            <NuxtLink class="text-primary underline" :to="`/tools/claim-planner/${plan.id}`">{{
              plan.name
            }}</NuxtLink>
          </li>
        </ul>
      </div>
    </template>
  </UContainer>
</template>
