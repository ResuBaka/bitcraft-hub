import { describe, expect, test } from "bun:test";
import { decodeEvent, encodeCommand } from "../app/utils/websocketProtobuf";
import type { InboundWebSocketMessages } from "../app/types/InboundWebSocketMessages";
import { ServerFrame } from "../app/generated/websocket";

function decode(hex: string) {
  return decodeEvent(Uint8Array.from(Buffer.from(hex, "hex")).buffer);
}

function roundTrip(event: ServerFrame["event"]) {
  return decodeEvent(ServerFrame.encode({ event }).finish().slice().buffer);
}

describe("WebSocket Protobuf compatibility", () => {
  test("commands match the Rust upgrade and board-sync fixtures", () => {
    const commands: InboundWebSocketMessages[] = [
      { t: "Subscribe", c: { topics: ["test.42"] } },
      { t: "ListSubscribedTopics" },
      { t: "Unsubscribe", c: { topic: "test.42" } },
      { t: "SyncLeaderboardBoard", c: { board_id: -3, epoch: "v1", revision: 0 } },
      { t: "SyncLeaderboardBoard", c: { board_id: -1, epoch: null, revision: null } },
    ];
    expect(commands.map((c) => Buffer.from(encodeCommand(c)).toString("hex"))).toEqual([
      "0a090a07746573742e3432",
      "1200",
      "2207746573742e3432",
      "1a080805120276311800",
      "1a020801",
    ]);
  });

  test("decodes server fixtures without rounding IDs or dropping explicit zeroes", () => {
    expect(decode("1a1008ffffffffffffffff7f12045a6fc3ab")).toEqual({
      t: "PlayerUsername",
      c: { entity_id: 9223372036854775807n, username: "Zoë" },
    });
    expect(decode("4a050a01311000")).toEqual({
      t: "ResourceHealthChanged",
      c: { target_id: "1", health: 0 },
    });
    expect(decode("b201131211080410051a0208011a0708021500000000")).toEqual({
      t: "PlayerCharacterStatsChanged",
      c: {
        player_id: null,
        delta: {
          base_revision: 4,
          revision: 5,
          changes: [
            [1, null],
            [2, 0],
          ],
        },
      },
    });
    expect(decode("12090a07746573742e3432")).toEqual({ t: "SubscribedTopics", c: ["test.42"] });
    expect(decode("1200")).toEqual({ t: "SubscribedTopics", c: [] });
    expect(decode("820600")).toBeUndefined(); // future oneof tag
  });

  test("distinguishes removing every ranked player from retaining the existing order", () => {
    const delta = { board_id: -2, epoch: "v1", base_revision: 1, revision: 2, upserts: [] };
    expect(decode("f2020c080312027631180120023200")).toEqual({
      t: "LeaderboardBoardDelta",
      c: { ...delta, order: [] },
    });
    expect(roundTrip({ $case: "LeaderboardBoardDelta", value: delta })).toStrictEqual({
      t: "LeaderboardBoardDelta",
      c: delta,
    });
  });

  test("handles partial outages and the all-live region snapshot", () => {
    for (const value of [
      { disconnected: [7, 12], syncing: [15] },
      { disconnected: [], syncing: [] },
    ]) {
      expect(roundTrip({ $case: "RegionStatus", value })).toEqual({ t: "RegionStatus", c: value });
    }
  });

  test("preserves nullable activity lists and exact nested action targets", () => {
    for (const actions of [null, { entries: [] }]) {
      const activity = {
        player_id: "1",
        available: true,
        signed_in: true,
        walking: false,
        server_time_ms: 100n,
        region: 12,
        mount: null,
        actions,
      };
      expect(
        roundTrip({ $case: "PlayerActivityChanged", value: { player_id: "1", activity } }),
      ).toEqual({
        t: "PlayerActivityChanged",
        c: { player_id: "1", activity: { ...activity, actions: actions && [] } },
      });
    }
    const base = { entity_id: 2n, owner_entity_id: 3n, action_id: 4, region: 12 };
    const id = 18446744073709551615n;
    expect(
      roundTrip({
        $case: "ActionState",
        value: {
          ...base,
          cooldown: {
            kind: {
              $case: "sequence",
              value: {
                entries: [
                  { kind: { $case: "positive", value: 0n } },
                  { kind: { $case: "positive", value: id } },
                ],
              },
            },
          },
        },
      }),
    ).toEqual({ t: "ActionState", c: { ...base, cooldown: [0, id] } });
  });
});
