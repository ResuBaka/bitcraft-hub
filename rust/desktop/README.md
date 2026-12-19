# Bitcraft Hub desktop

A native [Rune](https://github.com/anomalyco/rune) proof of concept for the Account Overview page. Search by player name to add their dashboard to the page. Every tracked player's activity, vitals and crafts stay live together. Scroll between dashboards or choose a sidebar name to jump to it. Wide windows show two dashboards side by side.

![Account Overview with sample player data](account-overview.png)

## Run

From `rust/desktop/`, with a current stable Rust toolchain:

```sh
cargo run --locked
```

Choose **Try preview** to explore without a server. Alder has three tanning projects across two stations, grouped into a single **Tanned hide · T1** row. Choose **Advance demo** to replay sample WebSocket messages: the active craft finishes, stamina changes, and the passive group goes from **1/3 ready** to **2/3 ready**. **Reset demo** replays the starting snapshot. Search for `Rowan` to track a third player, or **Exit preview** to restore your saved players.

For real data, the app connects directly to the [Rust API server](../api-server/) at `http://localhost:8000`. To use a different server, set `BITCRAFT_API_URL` to its origin (without `/api/bitcraft`). The desktop app does not require the Nuxt frontend.

Each dashboard starts with its own HTTP snapshot and subscribes to the API's `/websocket?encoding=Json` endpoint on the same host (`ws://` for HTTP, `wss://` for HTTPS). **Live** means the server acknowledged that player's topics. After a disconnect the app retries, resubscribes, and refreshes to catch up. **Refresh** and **Untrack** affect only that player. Entering preview releases all live subscriptions.

Activity uses the server clock and the Nuxt overview's action priority and timing: work takes precedence over movement, recent delayed hits count, and the last action lingers for up to three seconds between hits. Offline status changes immediately. Movement distinguishes walking, running and mounted travel. Crafting shows the matching project's station, quantity and progress (including another owner's project); gathering shows the targeted resource's health when available.

Active crafts show individual progress. Passive crafts group by output item and tier (or recipe when no output is known), with ready/total project counts, stations, queue state and estimated next finish. Reaching an estimated finish does not mark a project ready until the server confirms it.

### Arrange a player's dashboard

The four tiles use the web overview's 12-column grid and 40-point rows. Automatic tiles stack in narrow windows, pair up at desktop widths, and can share one row in a wide window. Busy craft lists get more space; long lists scroll inside their tile.

Choose **Edit layout**, then drag a tile's header to move it or its lower-right size handle to resize it. The handle shows **columns × rows**. For precise adjustments, Tab to either handle and use the arrow keys. Your edited tile gets its requested cells first; the others pack around it without overlapping. Choose **Auto** on one tile to release it, or **Auto arrange** to reset the whole player’s grid.

Tracked players and their manual layouts are saved under the OS configuration directory in `bitcraft-hub-desktop/players.json`. Preview edits are temporary. Alerts and sharing remain web-only.

On Debian/Ubuntu, install `pkg-config`, `libxkbcommon-dev` and `libwayland-dev` for the native build; the renderer needs a Vulkan driver on Linux. See [Rune's platform notes](https://github.com/anomalyco/rune/tree/d68c1d7134dacab98916a33250fd8aa12a7cd596/crates/rune#linux) for other distributions.

## Headless preview

Debug builds include Rune's inspection tools:

```sh
cargo run --locked -- --scene demo --snap overview.png
cargo run --locked -- --scene demo --script scripts/track-demo.json --at 1.5 --tree tree.json
cargo run --locked -- --scene demo --script scripts/advance-demo.json --at 1 --tree updated.json
cargo run --locked -- --scene demo --script scripts/edit-grid.json --at 2 --snap edited.png
```

The search script selects Rowan Vale; its tree shows three tracked players and Rowan's vitals. The advance script shows Alder's grouped workshop after the sample updates.
