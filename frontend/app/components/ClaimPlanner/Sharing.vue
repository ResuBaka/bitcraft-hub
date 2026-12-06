<script setup lang="ts">
import type { PlanRole } from "~/composables/useClaimPlan";

const props = defineProps<{ id: string; role: PlanRole; headers: Record<string, string> }>();
type Role = "view" | "edit";
interface ShareLink {
  link: string;
  role: Role;
  protected: boolean;
}
const kinds: Role[] = ["view", "edit"];
const labels = { view: "Read-only link", edit: "Edit link" };
const baseURL = useRuntimeConfig().public.api.base;
const path = `/api/bitcraft/claim-plans/${encodeURIComponent(props.id)}/sharing`;
const links = ref<ShareLink[]>([]);
const drafts = reactive({ view: "", edit: "" });
const loaded = ref(false),
  busy = ref(false),
  error = ref(""),
  notice = ref("");
const current = (role: Role) => links.value.find((link) => link.role === role);
const url = (link: string) =>
  new URL(`/tools/claim-planner/${encodeURIComponent(link)}`, window.location.origin).href;
const recoveryKey = "claim-planner:management:" + props.id;
const management = ref(localStorage.getItem(recoveryKey));
function describe(e: unknown) {
  const message = (e as { data?: unknown }).data;
  return typeof message === "string" ? message : "Could not update sharing. Please try again.";
}
async function load() {
  try {
    links.value = await $fetch<ShareLink[]>(path, {
      baseURL,
      cache: "no-store",
      headers: props.headers,
      retry: 0,
    });
    loaded.value = true;
  } catch (e) {
    loaded.value = false;
    error.value = describe(e);
  }
}
watch(
  () => props.role,
  (role) => {
    if (role === "owner") void load();
  },
  { immediate: true },
);

async function setup() {
  if (busy.value) return;
  busy.value = true;
  error.value = "";
  try {
    // Save locally before the request so a lost response cannot lose the only manager credential.
    const key =
      management.value ??
      "o." +
        Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) =>
          b.toString(16).padStart(2, "0"),
        ).join("");
    localStorage.setItem(recoveryKey, key);
    management.value = key;
    await $fetch(path + "/setup", { baseURL, method: "POST", body: { owner_key: key }, retry: 0 });
    await navigateTo("/tools/claim-planner/" + key, { replace: true });
  } catch (e) {
    error.value = describe(e);
  } finally {
    busy.value = false;
  }
}
async function update(role: Role, action: "create" | "password" | "remove" | "revoke") {
  if (busy.value) return;
  busy.value = true;
  error.value = "";
  notice.value = "";
  const link = current(role)?.link;
  try {
    await $fetch(path, {
      baseURL,
      headers: props.headers,
      method: "POST",
      retry: 0,
      body:
        action === "create"
          ? { action, role, password: drafts[role] || null }
          : action === "revoke"
            ? { action, link }
            : { action: "password", link, password: action === "remove" ? null : drafts[role] },
    });
    drafts[role] = "";
    notice.value = {
      create: "Link created.",
      revoke: "Link revoked.",
      remove: "Password removed.",
      password: "Password saved.",
    }[action];
  } catch (e) {
    error.value = describe(e);
  }
  await load();
  busy.value = false;
}
async function copy(link: string) {
  try {
    await navigator.clipboard.writeText(url(link));
    notice.value = "Link copied.";
  } catch {
    notice.value = "Select the link and copy it.";
  }
}
</script>

<template>
  <section class="space-y-3 border-t border-default pt-3 text-sm">
    <h3 class="font-semibold">Sharing</h3>
    <template v-if="role === 'legacy'">
      <p>
        The first person to set up sharing gets the private management link. The current URL will
        become an edit link you can protect or revoke.
      </p>
      <UButton :loading="busy" @click="setup">Set up sharing</UButton>
    </template>
    <template v-else-if="role === 'owner'">
      <p class="text-muted">
        Bookmark this page: its address is your private management link. Give collaborators one of
        the links below.
      </p>
      <template v-if="loaded">
        <fieldset
          v-for="kind in kinds"
          :key="kind"
          :disabled="busy"
          class="space-y-2 rounded-md border border-default p-2"
        >
          <legend class="px-1 font-medium">{{ labels[kind] }}</legend>
          <template v-if="current(kind)">
            <p class="text-xs text-muted">
              {{ current(kind)!.protected ? "Password protected" : "No password" }}
            </p>
            <input
              :aria-label="labels[kind]"
              class="w-full text-primary"
              readonly
              :value="url(current(kind)!.link)"
              @focus="($event.target as HTMLInputElement).select()"
            />
            <UButton size="xs" @click="copy(current(kind)!.link)">Copy link</UButton>
          </template>
          <form
            class="space-y-2"
            @submit.prevent="update(kind, current(kind) ? 'password' : 'create')"
          >
            <UFormField :label="current(kind)?.protected ? 'New password' : 'Optional password'">
              <UInput
                type="password"
                v-model="drafts[kind]"
                autocomplete="new-password"
                maxlength="256"
                class="w-full"
              />
            </UFormField>
            <UButton size="xs" type="submit" :disabled="!!current(kind) && !drafts[kind]">{{
              current(kind) ? "Save password" : "Create link"
            }}</UButton>
          </form>
          <div v-if="current(kind)" class="flex flex-wrap gap-2">
            <UButton
              v-if="current(kind)!.protected"
              size="xs"
              variant="subtle"
              @click="update(kind, 'remove')"
              >Remove password</UButton
            >
            <UButton size="xs" color="error" variant="subtle" @click="update(kind, 'revoke')"
              >Revoke link</UButton
            >
          </div>
        </fieldset>
      </template>
      <UButton
        v-else-if="error"
        @click="
          error = '';
          load();
        "
        >Retry loading links</UButton
      >
    </template>
    <template v-else>
      <p>
        {{ role === "view" ? "Read-only link" : "Edit link" }} · Only the plan manager can change
        sharing.
      </p>
      <NuxtLink v-if="management" :to="'/tools/claim-planner/' + management" class="text-primary"
        >Open saved management link</NuxtLink
      >
    </template>
    <p v-if="notice" role="status">{{ notice }}</p>
    <p v-if="error" role="alert" class="text-error">{{ error }}</p>
  </section>
</template>
