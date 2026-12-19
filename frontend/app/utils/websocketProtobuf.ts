import {
  ClientFrame,
  ServerFrame,
  type BoardRow,
  type Metadata,
  type Rank,
} from "../generated/websocket";
import type { InboundWebSocketMessages } from "../types/InboundWebSocketMessages";
import type { OutboundWebSocketMessages } from "../types/OutboundWebSocketMessages";

export { protobufPackage } from "../generated/websocket";

export function encodeCommand(message: InboundWebSocketMessages): ArrayBuffer {
  let command: ClientFrame["command"];
  switch (message.t) {
    case "Subscribe":
      command = { $case: message.t, value: message.c };
      break;
    case "ListSubscribedTopics":
      command = { $case: message.t, value: {} };
      break;
    case "SyncLeaderboardBoard":
      command = { $case: message.t, value: message.c };
      break;
    case "Unsubscribe":
      command = { $case: message.t, value: message.c.topic };
      break;
  }
  return ClientFrame.encode({ command }).finish().slice().buffer;
}

function metadata(data: Metadata | null): unknown {
  const kind = data?.kind;
  if (!kind || kind.$case === "null_value") return null;
  switch (kind.$case) {
    case "sequence":
      return kind.value.entries.map(metadata);
    case "properties":
      return Object.fromEntries(kind.value.entries.map(({ key, value }) => [key, metadata(value)]));
    case "negative":
    case "positive":
      return Number.isSafeInteger(Number(kind.value)) ? Number(kind.value) : kind.value;
    default:
      return kind.value;
  }
}

// The leaderboard intentionally omits missing scores/tools. A zero score
// or a present but empty order is meaningful and must not be discarded.
function boardRow({
  player_id,
  player_name,
  signed_in,
  experience,
  level,
  time_played,
  tool,
}: BoardRow) {
  return {
    player_id,
    player_name,
    signed_in,
    ...(experience != null && { experience }),
    ...(level != null && { level }),
    ...(time_played != null && { time_played }),
    ...(tool && { tool }),
  };
}

function rank({
  player_id,
  player_name,
  rank,
  experience,
  experience_per_hour,
  level,
  time_played,
  tool,
}: Rank) {
  const base = { player_id, player_name, rank };
  if (time_played != null) return { ...base, time_played };
  if (experience_per_hour != null) return { ...base, experience, experience_per_hour };
  return {
    ...base,
    ...(experience != null && { experience: Number(experience) }),
    ...(level != null && { level: Number(level) }),
    ...(tool && { tool }),
  };
}

type Event = NonNullable<ServerFrame["event"]>;

// Restore the existing event payloads at the codec boundary. Most messages
// already match; only tuples, untagged unions and nullable collections differ.
function payload({ $case, value }: Event) {
  switch ($case) {
    case "SubscribedTopics":
      return value.topics;
    case "PlayerLocation": {
      const current = value.current_claim;
      return {
        ...value,
        current_claim:
          current?.$case === "claim"
            ? { status: "claim", ...current.value }
            : { status: current?.$case ?? "unknown" },
      };
    }
    case "PlayerStatsChanged": {
      const stats = value.stats;
      if (!stats) return value;
      const buffs =
        stats.buffs?.entries.map((buff) => ({
          ...buff,
          stats: buff.stats?.entries ?? null,
        })) ?? null;
      return { ...value, stats: { ...stats, buffs } };
    }
    case "PlayerCharacterStatsChanged": {
      const delta = value.delta;
      if (!delta) return value;
      return {
        ...value,
        delta: { ...delta, changes: delta.changes.map(({ index, value }) => [index, value]) },
      };
    }
    case "PlayerActivityChanged": {
      const activity = value.activity;
      if (!activity) return value;
      return { ...value, activity: { ...activity, actions: activity.actions?.entries ?? null } };
    }
    case "PlayerActionStateChangeName":
      return [value.name, value.id];
    case "PlayerActionState":
      return {
        ...value,
        layer: metadata(value.layer),
        last_action_result: metadata(value.last_action_result),
        target: metadata(value.target),
      };
    case "ActionState":
      return { ...value, cooldown: metadata(value.cooldown) };
    case "InsertSellOrder":
    case "UpdateSellOrder":
    case "RemoveSellOrder":
    case "InsertBuyOrder":
    case "UpdateBuyOrder":
    case "RemoveBuyOrder":
      return { ...value, timestamp: { __timestamp_micros_since_unix_epoch__: value.timestamp } };
    case "InventoryInsert":
    case "InventoryUpdate":
    case "InventoryRemove": {
      const inventory = value.resolved_inventory;
      if (!inventory) throw new Error("Missing WebSocket inventory");
      const pockets = inventory.pockets.map(({ contents, ...slot }) => ({
        ...slot,
        contents: contents && { ...contents, item: contents.item?.value },
      }));
      return { ...value, resolved_inventory: { ...inventory, pockets } };
    }
    case "LeaderboardBoardUpdated":
    case "LeaderboardBoardReset":
      return { ...value, rows: value.rows.map(boardRow) };
    case "LeaderboardBoardDelta": {
      const { order, upserts, ...revision } = value;
      return {
        ...revision,
        upserts: upserts.map(boardRow),
        ...(order && { order: Array.from(order) }),
      };
    }
    case "LeaderboardUpdated":
      return {
        player_map: Object.fromEntries(
          value.players.map((player) => [String(player.entity_id), player]),
        ),
        leaderboard: Object.fromEntries(
          value.boards.map(({ name, rows }) => [name, rows.map(rank)]),
        ),
      };
    default:
      return value;
  }
}

export function decodeEvent(frame: ArrayBuffer): OutboundWebSocketMessages | undefined {
  const { event } = ServerFrame.decode(new Uint8Array(frame));
  // Older clients ignore unknown oneof tags.
  if (!event) return;
  return { t: event.$case, c: payload(event) } as OutboundWebSocketMessages;
}
