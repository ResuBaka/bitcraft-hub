export interface WebsocketBuild {
  build: string;
  protocol: string;
}

// A rollout can briefly serve different builds for the page and version check.
// Reserve each reload before navigation, even if the page comes back stale.
export function claimWebsocketReload(
  latest: WebsocketBuild,
  currentBuild: string,
  requiredProtocol: string | null,
  storage: Pick<Storage, "getItem" | "setItem">,
): boolean {
  if (!latest.build || !latest.protocol || latest.build === currentBuild) return false;
  if (requiredProtocol && latest.protocol !== requiredProtocol && latest.protocol !== "MessagePack") {
    return false;
  }
  const key = `websocket:reloaded:${latest.build}`;
  if (storage.getItem(key)) return false;
  storage.setItem(key, "1");
  return true;
}
