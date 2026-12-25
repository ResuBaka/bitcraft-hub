# World Atlas

`/map` shows the current Overworld. When a terrain snapshot is available,
the map uses BitCraft's Cartesian projection (`x` east, `z` north) and requests
only visible WebP tiles. At very close zoom, it reads colors from the finest
tiles and draws crisp large terrain hexes instead of magnifying raster edges.
Without a snapshot, it shows the 5×5 region layout
with the nine active regions highlighted (7–9, 12–14, 17–19). This fallback is
schematic and does not show terrain or claim to know live world coordinates.

The map fills the viewport below the navigation bar. The **Layers** menu toggles
terrain and overlays. Region grid lines, numbers, and names are off by default
and can be enabled in **Settings**. Names require a snapshot that includes them.
Enable **Claims** to see the tier at each claim flag; click a marker to open a
popover with the claim name, member and tile counts, and a link to its page. Markers come from
the API on demand and do not require rebuilding terrain tiles.
Badges shrink as you zoom out without moving off their flags. Higher tiers
stay visible first when badges overlap. Resource counts, claim tiers, services,
and building labels share space, in that priority order. At wide zoom, the
atlas picks the highest-priority visible flag in each small area before
laying out badges. Zoom in to separate nearby flags.

Use **Layers → Search all layers** to toggle a layer, claim detail, tier,
building group, resource, or display option. Combine words such as `T3 tree`
or `regional bank`. Checking a filter also turns on its layer with the saved
filters. Press Enter to toggle the first result, or use the arrow keys to
choose another. Escape clears the search, then closes the menu.

The browser saves the map position, zoom, visible layers, filters, and selected
region or claim. Right-click the map to copy a link centered on the clicked
point, copy the current view, or copy in-game chat coordinates as `(coord=N,E)`.
Opening a shared link restores its view and saves it locally. The bottom-left
readout shows the cursor's in-game **N / E** coordinates.

Use the ruler to select points in order, or right-click to add a point. Use
**Done** to return to regular map clicks, **Add points** to continue, and
**Undo last point** to remove the last point. The ruler totals all legs.
**On-foot route** finds a path through the terrain snapshot and
estimates travel time using BitCraft's base movement speeds and terrain rules
for climbing and swimming. It does not account for paving, building or resource
obstacles, mounts, or character speed bonuses. If a long search reaches its
limit, try a shorter leg. **Straight line** measures directly between the points
and lets you enter a custom speed. Both modes show distance in big hexes, where
one big hex is the distance between two adjacent terrain hex centers.
Dashed legs without a terrain route are estimated in a straight line at
BitCraft's slower walk speed. Terrain and detours can add time.

On HTTPS or localhost, recent paving, claim-detail, and resource responses
are cached in the browser. Revisiting the same view can show the saved overlay
while the API refreshes it. Unchanged resource results reuse their existing
markers. In dense towns the atlas batches building labels by group and tier,
and reuses rendered paving during movement. When movement stops it draws
the exact paving paths at the final zoom. Terrain uses the normal tile cache,
and online player positions are never saved.

Each API instance caches one snapshot of claim markers for up to five seconds.
Simultaneous requests share the same refresh. The API applies region filters
and any shared claim selection to each response, and includes the snapshot's
age in the 30-second HTTP cache lifetime. Claim rosters are fetched separately.

Use **Settings → Region data** to choose which regions load overlays and live
player data. Terrain and region labels stay visible. The nine main regions and
16 event regions each have their own enable-all and disable-all controls.
You can also switch individual resource markers
and their legend from icons to colored dots. These preferences stay in your
browser and never change shared map links.

Under **Settings → Map display**, use **Icon size** for markers on the map only
and **Info size** for region labels, coordinates, legend text, and
claim details. Both sliders range from 75% to 175% and reset independently to
100%. These preferences are saved only in the browser and do not change the camera.
Use **Terrain saturation** and **Paving saturation** to adjust how vivid each
layer looks. Both run from 0% (grayscale) to 400%, with the original colors at 100%.

The **Claims** row opens a side menu for claim borders, claim banks, regional
banks, markets, waystones, and tier markers. Its checkbox remains the master
switch. Turning it off preserves the individual choices. Building markers
appear at regional zoom, while borders still require a close-up. Both refresh
for the visible area while panning or zooming; tier filters apply at every zoom.
These choices are also saved in the URL.

The separate **Buildings** layer shows overworld buildings at close zoom.
Buildings first appear as dots colored by group. Zoom in for labels with
the highest positive level in the building's game description
(`T5`, for example); unlevelled buildings have no tier label. Its flyout can
toggle crafting, refining, trading, housing, storage, and other buildings.
These filters are shareable and do not change the Claims layer's service options.

The API reads the indexed PostgreSQL `atlas_building` table. Migration
`m20261223_000001_atlas_building` backfills overworld buildings, replaces the
old location index, and installs statement triggers on `building_state` and
`location_state`. During the backfill, writes to both tables wait. The triggers
keep the map in sync in the same transaction as each source change, including
bulk imports and deletes. Use PostgreSQL's default `READ COMMITTED` isolation
for source writes. Changes at `REPEATABLE READ` or `SERIALIZABLE` are rejected
because a concurrent import could otherwise leave a building missing from the
map. Read-only queries can still use those isolation levels.

Enable **Online players** to see teal dots for signed-in characters in the
Overworld. The live WebSocket runs while this layer is enabled or you are tracking
players, and reconnects automatically. Enable **Settings → Players → Show player
names** to label online and tracked markers. This browser preference defaults to
off; overlapping labels are reduced to keep the map readable. Interior
locations and signed-out players are not shown.

Open **Monitor** to search for and track players or claims. Tracking a claim
includes its current members; the roster refreshes periodically while the map is
open. Tracked players are highlighted even when the general **Online players**
layer is off. Use **Jump** in **Monitor → Tracking** to center on a visible player.
Tracking and favorites
are saved separately in this browser and are never added to shared map links.

Enable **Paving / roads** and zoom in to see the Overworld's standalone paved
hexes. Paving uses Tier 1–10 colors based on the game's paving descriptions,
with clay-orange, olive, and blue-gray tones matched to in-game paving.
If a tile's tier is unavailable, it keeps a stable color based on
its type ID. The atlas loads visible paving first, then nearby sections ahead
of a pan. It reuses recent sections when you go back and refreshes visible
ones in the background. Dense sections that exceed the exact-tile limit
use a simplified overview with smoothed road edges.
Zooming in requests individual tiles again. Hex outlines appear once the tiles
are large enough to distinguish and get stronger as you zoom closer.
The game table does not distinguish standalone blueprint paving from pavement
laid by a player.

Use **Resources** to search node types by name, category, or tier and select
up to eight at a time. At wide zoom levels, soft shading shows where resources
are concentrated. Nearby samples with the same dominant resource form a patch.
Its color represents that resource, and its count includes all selected types.
A single node appears as a dot without a number. Click a marker to zoom toward
it, or scroll in to see a patch split into smaller groups. Individual nodes
first appear as colored dots, then as in-game icons. Icons in dense patches
stay smaller until there is room to show them at full size. The resource picker and
the legend below **Layers** use the same sprites. Sprites are
served from `NUXT_PUBLIC_ICON_DOMAIN`, like the rest of the site. A colored
dot is used if a sprite is unavailable. Dense views
show up to 3,000 nodes, nearest the center first, with a hint in the legend.
Zoom in to fetch a smaller area. Your selection is saved locally and included in copied map links.

The resource overlay requests the latest visible area when it leaves the
cached bounds. During continuous movement it spaces requests at least 160 ms
apart. A filter change or the end of a pan can bring the next request forward
by up to 80 ms. Only one request runs at a time. Slow responses increase the
interval, and truncated or partially synced views keep a 250 ms interval.

With resources selected, the map listens for WebSocket notifications in enabled
regions. A change that matches the displayed resource types and area refreshes
the current nodes or clusters over HTTP, even while the map is still. The
previous overlay stays visible while the refresh loads. If the WebSocket is
unavailable, the map checks for updates periodically.
Use the swatch next to a selected resource to set or reset its hex color.
Use **×** or **Clear all** in the legend to remove resource selections.
Colors apply to dots, clusters, and shading and are saved only in this browser.
Use the star next to a resource in the Layers picker to save it to **Monitor →
Favorites**. Use **Show** there to enable the resource overlay and select it.
Saving a favorite alone does not select the resource or change the shared link.

With resource types selected, use **Find nearby** in Layers, right-click a
starting point, or open **Monitor → Nearby resources** to search from the map
center or a tracked player's current position. The finder lists up to five
closest nodes within 100 big hexes, with estimated travel times. Use **Map
lines** to show straight lines or terrain routes to one result or all results.
Nodes without a terrain route show a labeled straight-line walking estimate.

With API live updates enabled, a dedicated SpacetimeDB subscription for each
configured region syncs Overworld resources and their locations. After copying
one region's snapshot into PostgreSQL, the server can receive the next region
while the previous transaction finishes. Only one snapshot transaction runs
at a time. Live changes can queue during that wait and are written in short
batches after their region's commit. The last saved data stays available
during reconnects. This does not use SpacetimeDB's HTTP SQL endpoint. On read-only API
replicas that share PostgreSQL, set `[world_map].resource_sync_enabled = false`
to avoid opening duplicate subscriptions.

## Build the current terrain cache

Configure `[spacetimedb]` as for the API: `domain`, `databases` (the regional
modules), and `password` if a token is needed. Use `[world_map]` to choose where
the API writes and reads the generated cache:

```toml
[world_map]
directory = "world-map"
webp_quality = 78 # lossy WebP quality, 0–100
```

From `rust/api-server`, run:

```sh
cargo run --release -- generate-world-map
```

This one-shot command fetches `world_region_state`, `world_region_name_state`,
and dimension-1 `terrain_chunk_state` from each configured regional module, then renders the
terrain into a sparse WebP pyramid and a routing file for the same revision.
Regenerate older snapshots to enable on-foot routing. It does not need PostgreSQL. Run it as a
separate job when terrain needs refreshing, not on every API restart. A failed
fetch or render leaves the last published atlas in place. Quality changes apply
to newly generated tiles.

With the updated API image, you can also run the generator inside the API
container, provided its terrain directory is mounted writable:

```sh
docker exec -it crafting-app-live-1 generate-world-map
```

If your API uses a custom config path, pass `--config-path` to the command.

Terrain tiles and the map backdrop share the same ocean color. The generator
feathers water where terrain coverage ends, without fading land or borders
between regions that both have terrain.

The atlas palette approximates the revealed in-game map, with muted olive
greens, earthy browns, and slate-blue water. Snowy Peaks brighten to a warm
off-white, and Misty Tundra grades from muted mauve in the lowlands to pale
frost on high ridges. Both use elevation and slope shading. The atlas does
not apply fog of war. Palette changes take effect when the terrain cache is rebuilt.

The regular API (`serve`) exposes `/world-map/index.json`,
`/world-map/{version}/{z}/{x}/{y}.webp`, and `/world-map/claims` for the separate
claim overlay. In a container, mount the same cache
directory for the generator and API. The manifest is revalidated; tiles have
immutable URLs. A successful generation keeps the active revision and the
immediately previous revision (for browsers still using its manifest), then
removes older generated revisions. Existing caches are pruned the next time
the generator successfully publishes.

Nuxt uses `NUXT_PUBLIC_API_BASE` to find these endpoints. If the manifest is
absent, the map falls back to the schematic.
