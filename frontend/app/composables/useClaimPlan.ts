import { until, useStorage } from "@vueuse/core";
import { editCodeKey, type PlanAction, type PlanChange } from "~/utils/claimPlanner";

import { translateChange, type PlanGrid, type LiveLayer } from "~/utils/claimLayers";

import type { SelectionMove } from "~/utils/claimSelection";

export type PlanRole = "owner" | "legacy" | "edit" | "view";
interface PlanPage extends PlanGrid {
  role: PlanRole;
  needs_edit_code: boolean;
  live: LiveLayer[];
  parts: Record<number, number>;
  cols: number;
  rows: number;
  name: string;
  changes: PlanChange[];
  more: boolean;
}

function requestId() {
  return Array.from(crypto.getRandomValues(new Uint32Array(4)), (n) =>
    n.toString(16).padStart(8, "0"),
  ).join("");
}

interface PendingEdit {
  grid: PlanGrid;
  action: PlanAction;
  preview: PlanChange;
  resolve: (revision?: number) => void;
}

export function useClaimPlan(id: string) {
  const baseURL = useRuntimeConfig().public.api.base;
  const path = `/api/bitcraft/claim-plans/${encodeURIComponent(id)}`;
  const name = ref("");
  const grid = shallowRef<PlanGrid>({ cols: 32, rows: 32, grid_x: 0, grid_z: 0, grid_version: 0 });
  const cols = computed(() => grid.value.cols),
    rows = computed(() => grid.value.rows);
  const live = shallowRef<LiveLayer[]>([]);
  const parts = shallowRef<Record<number, number>>({});
  const confirmed = shallowRef<PlanChange[]>([]);
  const pending = shallowRef<PendingEdit[]>([]);
  const role = ref<PlanRole>();
  const canEdit = computed(() => !!role.value && role.value !== "view");
  const needsPassword = ref(false);
  const unlockError = ref("");
  const unlocking = ref(false);
  const sessionKey = `claim-planner:access:${id}`;
  const token = ref(sessionStorage.getItem(sessionKey) ?? "");
  const codeKey = editCodeKey(id);
  const editCode = ref(localStorage.getItem(codeKey) ?? sessionStorage.getItem(codeKey) ?? "");
  const needsEditCode = ref(false);
  const checkingCode = ref(false);
  const codeError = ref("");
  const authHeaders = computed((): Record<string, string> => {
    const headers: Record<string, string> = {};
    if (token.value) headers.Authorization = `Bearer ${token.value}`;
    if (editCode.value) headers["x-plan-edit-code"] = editCode.value;
    return headers;
  });
  const ready = ref(false);
  const saving = ref(false);
  const moving = ref(false);
  const syncError = ref("");
  const editError = ref("");
  const editor = useStorage("claim-planner:editor", requestId());
  const author = useStorage("claim-planner:author", `Planner ${editor.value.slice(0, 4)}`);
  const recent = useStorage<{ id: string; name: string }[]>("claim-planner:recent", []);
  let read: Promise<void> | undefined;
  let timer: ReturnType<typeof setInterval>;
  const controller = new AbortController();
  const revisions = new Map<number, number>();
  const queue: PendingEdit[] = [];
  let temporary = 0;
  const revisionOf = (revision: number) => revisions.get(revision) ?? revision;
  const cursor = () => confirmed.value.at(-1)?.revision ?? 0;

  // Preserve references between rapid local strokes (and undos) until the
  // server assigns their ordered revisions. Polls may see a write before its POST returns.
  const changes = computed(() => {
    const local = pending.value
      .map(({ preview, grid: from }) => ({
        ...(from.grid_version === grid.value.grid_version
          ? preview
          : translateChange(preview, from, grid.value)),
        revision: revisionOf(preview.revision),
        layer: revisionOf(preview.layer),
        reverts: preview.reverts === null ? null : revisionOf(preview.reverts),
      }))
      .filter((c) => c.revision < 0 || c.revision > cursor());
    return local.length ? [...confirmed.value, ...local] : confirmed.value;
  });

  function reconcile() {
    pending.value = pending.value.filter(({ preview }) => {
      const revision = revisions.get(preview.revision);
      return revision === undefined || revision > cursor();
    });
  }

  function sync() {
    return (read ??= load().finally(() => {
      read = undefined;
    }));
  }

  async function syncAfterWrite() {
    if (read) await read;
    await sync();
  }

  async function load() {
    try {
      let more = true;
      while (more) {
        const page = await $fetch<PlanPage>(path, {
          baseURL,
          headers: authHeaders.value,
          query: { after: cursor() },
          signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10000)]),
          cache: "no-store",
          retry: 0,
        });
        if (controller.signal.aborted) return;
        needsPassword.value = false;
        role.value = page.role;
        needsEditCode.value = page.needs_edit_code;
        name.value = page.name;
        const next = {
          cols: page.cols ?? 32,
          rows: page.rows ?? 32,
          grid_x: page.grid_x ?? 0,
          grid_z: page.grid_z ?? 0,
          grid_version: page.grid_version ?? 0,
        };
        if (!ready.value || next.grid_version !== grid.value.grid_version) {
          const from = grid.value;
          if (from.grid_version !== next.grid_version)
            confirmed.value = confirmed.value.map((c) => translateChange(c, from, next));
          grid.value = next;
        }
        if (Object.keys(parts.value).length !== Object.keys(page.parts ?? {}).length)
          parts.value = page.parts ?? {};
        const refs = page.live ?? [];
        if (
          refs.length !== live.value.length ||
          refs.some((r, i) => live.value[i]?.layer !== r.layer)
        )
          live.value = refs;
        if (page.changes.length) {
          const byRequest = new Map(
            pending.value.map((job) => [job.preview.request_id, job.preview.revision]),
          );
          for (const change of page.changes) {
            const local = byRequest.get(change.request_id);
            if (local !== undefined) revisions.set(local, change.revision);
          }
          confirmed.value = [...confirmed.value, ...page.changes];
          reconcile();
        }
        more = page.more;
      }
      if (!ready.value)
        recent.value = [{ id, name: name.value }, ...recent.value.filter((p) => p.id !== id)].slice(
          0,
          12,
        );
      ready.value = true;
      syncError.value = "";
    } catch (error) {
      if (controller.signal.aborted) return;
      const status = (error as { status?: number }).status;
      if (status === 401 || status === 404 || status === 403) {
        ready.value = false;
        role.value = undefined;
        confirmed.value = [];
        parts.value = {};
        live.value = [];
        name.value = "";
        needsPassword.value = status === 401;
        token.value = "";
        sessionStorage.removeItem(sessionKey);
        syncError.value =
          status === 401 ? "Password required." : "This plan link is no longer available.";
        if (status !== 401) clearInterval(timer);
      } else syncError.value = "Could not sync the plan. Reconnecting…";
    }
  }

  async function enterEditCode(input: string) {
    if (checkingCode.value) return;
    const code = input.trim().toUpperCase().replace(/[-\s]/g, "");
    if (!/^[A-F0-9]{24}$/.test(code)) {
      codeError.value = "Enter all 24 characters of the edit code.";
      return;
    }
    checkingCode.value = true;
    codeError.value = "";
    editCode.value = code.match(/.{4}/g)!.join("-");
    try {
      await syncAfterWrite();
      if (!canEdit.value || syncError.value) {
        codeError.value = syncError.value || "That edit code does not match this plan.";
        editCode.value = "";
      } else {
        sessionStorage.setItem(codeKey, editCode.value);
      }
    } finally {
      checkingCode.value = false;
    }
  }

  async function unlock(password: string) {
    if (unlocking.value) return;
    unlocking.value = true;
    unlockError.value = "";
    try {
      const credential = await $fetch<string>(path + "/unlock", {
        baseURL,
        method: "POST",
        body: { password },
        retry: 0,
        signal: controller.signal,
      });
      if (read) await read;
      if (controller.signal.aborted) return;
      token.value = credential;
      sessionStorage.setItem(sessionKey, credential);
      await sync();
    } catch (error) {
      const message = (error as { data?: unknown }).data;
      unlockError.value = typeof message === "string" ? message : "Could not unlock this link.";
    } finally {
      unlocking.value = false;
    }
  }

  function confirmedRevision(revision: number) {
    const actual = revisionOf(revision);
    if (actual < 0) throw new Error("An earlier edit was not saved.");
    return actual;
  }

  function resolveAction(action: PlanAction): PlanAction {
    if (action.type === "layer") return action;
    if (action.type === "delete_layer")
      return { ...action, layer: confirmedRevision(action.layer) };
    if (action.type !== "brush") return { ...action, revision: confirmedRevision(action.revision) };
    return {
      ...action,
      layer: confirmedRevision(action.layer),
      cells: action.cells.map((c) => ({ ...c, expected: confirmedRevision(c.expected) })),
    };
  }

  async function drain() {
    if (saving.value) return;
    saving.value = true;
    try {
      while (queue.length && !controller.signal.aborted) {
        const job = queue.shift()!;
        const { preview } = job;
        let revision: number | undefined;
        try {
          revision = await $fetch<number>(path, {
            baseURL,
            headers: authHeaders.value,
            method: "POST",
            retryStatusCodes: [408, 500, 502, 503, 504],
            retry: 1,
            signal: AbortSignal.any([controller.signal, AbortSignal.timeout(10000)]),
            body: {
              grid_version: job.grid.grid_version,
              grid: job.grid,
              editor: preview.editor,
              author: preview.author,
              request_id: preview.request_id,
              action: resolveAction(job.action),
            },
          });
          revisions.set(preview.revision, revision);
          reconcile();
        } catch (error) {
          if (!controller.signal.aborted) {
            await sync();
            revision = revisions.get(preview.revision);
            if (revision === undefined) {
              const message = (error as { data?: unknown }).data;
              editError.value =
                typeof message === "string"
                  ? message
                  : "Could not confirm the edit. Check history before trying again.";
              pending.value = pending.value.filter((p) => p !== job);
            }
          }
        }
        job.resolve(revision);
      }
    } finally {
      saving.value = false;
      if (!controller.signal.aborted) void sync();
    }
  }

  // The server expands a move (and its Undo/Redo) into one atomic batch. Wait
  // for its authoritative revisions instead of previewing a partial move.
  async function submitGroup(
    action:
      | SelectionMove
      | { type: "rotate"; revisions: number[] }
      | Extract<PlanAction, { revision: number }>,
  ) {
    if (saving.value || !canEdit.value || !ready.value || syncError.value || !author.value.trim())
      return;
    saving.value = moving.value = true;
    editError.value = "";
    const request = requestId();
    try {
      const revision = await $fetch<number>(path, {
        baseURL,
        headers: authHeaders.value,
        method: "POST",
        retry: 1,
        retryStatusCodes: [408, 500, 502, 503, 504],
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(30000)]),
        body: {
          grid_version: grid.value.grid_version,
          request_id: request,
          editor: editor.value,
          author: author.value.trim(),
          action,
        },
      });
      await syncAfterWrite();
      return revision;
    } catch (error) {
      if (controller.signal.aborted) return;
      await syncAfterWrite();
      const saved = confirmed.value.find((c) => c.request_id === request);
      if (saved) return saved.revision;
      const message = (error as { data?: unknown }).data;
      editError.value =
        typeof message === "string"
          ? message
          : "Could not confirm the selection edit. Check the plan history.";
    } finally {
      saving.value = moving.value = false;
    }
  }

  function submit(action: PlanAction): Promise<number | undefined> {
    if (moving.value || !canEdit.value || !ready.value || syncError.value || !author.value.trim())
      return Promise.resolve(undefined);
    if (
      (action.type === "revert" || action.type === "redo") &&
      changes.value.find((c) => c.revision === action.revision)?.move_group
    )
      return submitGroup(action);
    const revision = --temporary;
    const preview: PlanChange = {
      revision,
      request_id: requestId(),
      editor: editor.value,
      author: author.value.trim(),
      created_at: new Date().toISOString(),
      kind: "layer",
      x: 0,
      z: 0,
      layer: revision,
      value: null,
      reverts: null,
    };
    if (action.type === "layer") preview.value = action.name;
    else if (action.type === "delete_layer") {
      preview.kind = "delete_layer";
      preview.layer = action.layer;
    } else if (action.type === "brush") {
      const first = action.cells[0]?.index;
      if (first === undefined) return Promise.resolve(undefined);
      Object.assign(preview, {
        kind: action.field,
        layer: action.layer,
        value: action.value,
        cells: action.cells.map((c) => c.index),
        x: action.building?.x ?? first % cols.value,
        z: action.building?.z ?? Math.floor(first / cols.value),
        building_id: action.building?.id,
        perimeter: action.building?.perimeter,
        direction: action.building?.direction,
      });
    } else {
      const target = changes.value.find((c) => c.revision === action.revision);
      if (!target) return Promise.resolve(undefined);
      Object.assign(preview, {
        kind: target.kind,
        layer: target.layer,
        reverts: target.revision,
        redo: action.type === "redo",
      });
    }
    editError.value = "";
    return new Promise((resolve) => {
      const job = { action, preview, resolve, grid: grid.value };
      pending.value = [...pending.value, job];
      queue.push(job);
      void drain();
    });
  }

  onBeforeRouteLeave(async () => {
    if (!saving.value) return;
    await until(saving).toBe(false);
    if (editError.value) return false;
  });
  function beforeUnload(event: BeforeUnloadEvent) {
    if (saving.value) event.preventDefault();
  }
  onMounted(() => {
    window.addEventListener("beforeunload", beforeUnload);
    timer = setInterval(sync, 1500);
    void sync();
  });
  onBeforeUnmount(() => {
    window.removeEventListener("beforeunload", beforeUnload);
    clearInterval(timer);
    controller.abort();
    for (const job of queue.splice(0)) job.resolve();
  });
  return {
    name,
    cols,
    rows,
    grid,
    live,
    parts,
    sync: syncAfterWrite,
    changes,
    editor,
    author,
    ready,
    role,
    canEdit,
    needsPassword,
    unlock,
    unlocking,
    unlockError,
    authHeaders,
    editCode,
    needsEditCode,
    enterEditCode,
    checkingCode,
    codeError,
    saving,
    moving,
    submitGroup,
    syncError,
    editError,
    submit,
  };
}
