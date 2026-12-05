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
  let delay = 1_000;
  let ready = false;

  function reconnect() {
    ready = false;
    if (signal.aborted || regions === "none") return;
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
          ready = true;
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

  function setScope(next: string) {
    if (regions === next) return;
    regions = next;
    clearTimeout(retry);
    const previous = socket;
    socket = undefined;
    previous?.close();
    ready = false;
    delay = 1_000;
    connect();
  }

  // If the stream is unavailable (including an older API), a stationary map
  // still refreshes periodically. Connected clients refresh on invalidation.
  const fallback = setInterval(() => {
    if (!ready && regions !== "none") onChange();
  }, 30_000);
  signal.addEventListener(
    "abort",
    () => {
      clearInterval(fallback);
      setScope("none");
    },
    { once: true },
  );
  return setScope;
}
