export type AtlasResourceChange = {
  region: number;
  areas: Record<string, [number, number, number, number]> | null;
};

export function connectAtlasResourceUpdates(
  base: string,
  signal: AbortSignal,
  onChange: (changes?: AtlasResourceChange[]) => void,
) {
  let regions = "none";
  let socket: WebSocket | undefined;
  let retry: ReturnType<typeof setTimeout> | undefined;
  let fallback: ReturnType<typeof setInterval> | undefined;
  let delay = 1_000;

  function reconnect() {
    if (signal.aborted || regions === "none") return;
    startFallback();
    retry = setTimeout(connect, delay);
    delay = Math.min(delay * 2, 15_000);
  }

  function connect() {
    if (signal.aborted || regions === "none") return;
    let ws: WebSocket;
    try {
      const url = new URL(`${base.replace(/\/+$/, "")}/websocket`, globalThis.location?.href);
      if (url.protocol === "http:") url.protocol = "ws:";
      if (url.protocol === "https:") url.protocol = "wss:";
      url.searchParams.set("stream", "atlasResources");
      if (regions) url.searchParams.set("regions", regions);
      ws = new WebSocket(url);
    } catch {
      reconnect();
      return;
    }
    socket = ws;
    ws.addEventListener("message", ({ data }) => {
      if (socket !== ws || typeof data !== "string") return;
      try {
        const update = JSON.parse(data);
        if (update?.type === "reset") {
          clearInterval(fallback);
          fallback = undefined;
          delay = 1_000;
          onChange();
        } else if (update?.type === "changed" && Array.isArray(update.changes)) {
          onChange(update.changes);
        }
      } catch {
        // Ignore malformed frames.
      }
    });
    ws.addEventListener("close", () => {
      if (socket !== ws) return;
      socket = undefined;
      reconnect();
    });
  }

  // Keep a stationary map fresh while the stream is unavailable.
  function startFallback() {
    fallback ??= setInterval(() => onChange(), 30_000);
  }

  function disconnect() {
    clearTimeout(retry);
    clearInterval(fallback);
    fallback = undefined;
    const previous = socket;
    socket = undefined;
    previous?.close();
  }

  // A new subscription starts with a reset. The caller can coalesce its
  // initial load with that message if the connection opens quickly.
  function setScope(next: string) {
    if (signal.aborted || regions === next) return false;
    disconnect();
    regions = next;
    if (regions === "none") return false;
    delay = 1_000;
    startFallback();
    connect();
    return !!socket;
  }

  signal.addEventListener("abort", disconnect, { once: true });
  return setScope;
}
