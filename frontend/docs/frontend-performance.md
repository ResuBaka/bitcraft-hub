# Frontend performance — 2026-12-13

Across 49 equally weighted views, average renderer task time fell from **146 to 128 ms** (12%) and retained JavaScript heap from **11.22 to 9.36 MiB** (17%). Heap was lower in all 49 views. Task time fell in 46 and was unchanged to the nearest millisecond in three. The browser loaded 31% less decoded JavaScript per view on average, including speculative requests. This reflects the code loaded on entry, not a 31% smaller application bundle.

First contentful paint averaged 108 → 98 ms. It was later in 11 views by 4–16 ms, and the claims directory still had the slowest first paint (320 ms). The three legacy shells, `/market/:id`, `/tradeOrders` and `/tradeOrders/:id`, have no active page content. Excluding them, task time fell 11%, retained heap fell 16%, and first paint improved 6% on average.

## What changed

- Stopped speculative downloads for unrendered panels. Load settings, directory lookups, map controls, planner tools and player sections on demand.
- Virtualized large menus, simplified static tables, and limited claim building cards to batches of 60. Search still covers the full fetched page. Each inventory creates a tooltip only for the active slot.
- Kept a single recipe graph plus metadata and released large MessagePack input buffers. On the reroll planner, retained backing storage fell from 10.16 to 1.03 MiB in addition to the heap reduction.
- Trimmed serialized claim and directory data. The claim members document fell from 2.47 to 1.53 MB. Removing an unused order fetch reduced the empty trade orders document from 7.85 MB to 30 kB.
- On the market, closed groups now skip building individual tree nodes until needed. Order books and the optional daily table load when opened.

## How to read the measurements

Each cell shows **before → after**, the median of three fresh loads per view and version. These were isolated Nuxt production builds of the working tree, using Playwright 1.64.1 with headless Chromium at 1440 × 900. The baseline was captured before editing. The final player directory, plan viewer, and both XP history views were remeasured after a further optimization. No runs were selected by speed.

- **Task** is Chromium renderer task duration through network idle, before forced garbage collection. It measures main-thread work, not elapsed loading time. **FCP** is first contentful paint; on client-rendered pages it can precede data and chart rendering.
- **Heap** is post-GC JavaScript heap from CDP `Runtime.getHeapUsage`. **Backing** is separately reported backing storage, including binary buffers. Neither measures peak memory, GPU usage, or total browser or server RAM.
- **HTML** and **JS** are decoded document and script sizes in decimal kB from browser timing entries, not compressed transfer sizes. API data fetched after navigation is excluded from these size columns.
- The API ran locally with real, changing data and local sprites. Defaults were used, including WebSocket updates off. Detail pages used one representative record each. The plan viewer used a read-only, empty 32 × 32 fixture. Small changes can reflect measurement noise. This does not measure large collaborative plans or sustained live traffic.

## Routes

| View | Task (ms) | Heap (MiB) | Backing (MiB) | FCP (ms) | HTML (kB) | JS (kB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `/` | 155 → 118 | 10.52 → 8.70 | 0.92 → 0.78 | 92 → 80 | 185 → 126 | 982 → 802 |
| `/items` | 212 → 113 | 20.49 → 8.30 | 0.95 → 0.90 | 80 → 80 | 87 → 86 | 930 → 852 |
| `/items/stats` | 251 → 155 | 23.61 → 11.61 | 3.07 → 0.96 | 68 → 56 | 46 → 46 | 936 → 857 |
| `/items/:type/:id` | 288 → 272 | 25.95 → 20.01 | 1.64 → 1.33 | 48 → 52 | 30 → 29 | 976 → 938 |
| `/claims` | 193 → 184 | 13.43 → 9.70 | 0.85 → 0.81 | 312 → 320 | 1384 → 941 | 910 → 834 |
| `/claims/:id` | 168 → 154 | 11.56 → 10.76 | 0.95 → 0.91 | 176 → 172 | 2470 → 1528 | 1548 → 941 |
| `/map` | 153 → 151 | 9.65 → 9.23 | 1.40 → 1.29 | 52 → 52 | 29 → 29 | 1402 → 1260 |
| `/empires` | 106 → 104 | 7.85 → 7.73 | 0.93 → 0.89 | 88 → 76 | 104 → 104 | 921 → 842 |
| `/empires/:id` | 101 → 101 | 7.61 → 7.49 | 0.82 → 0.78 | 84 → 84 | 100 → 100 | 887 → 808 |
| `/watchtowers/:id` | 88 → 87 | 6.74 → 6.60 | 0.81 → 0.77 | 68 → 68 | 66 → 65 | 875 → 796 |
| `/players` | 93 → 93 | 7.74 → 7.43 | 0.82 → 0.78 | 72 → 88 | 87 → 78 | 885 → 805 |
| `/players/:id` | 107 → 101 | 8.72 → 7.79 | 1.12 → 0.83 | 76 → 76 | 174 → 171 | 1484 → 856 |
| `/market` | 211 → 200 | 16.19 → 13.91 | 2.81 → 1.10 | 80 → 64 | 45 → 45 | 1220 → 1037 |
| `/market/:id` | 68 → 65 | 6.14 → 6.01 | 0.80 → 0.76 | 44 → 56 | 30 → 30 | 862 → 783 |
| `/buildings` | 100 → 100 | 7.61 → 7.47 | 0.82 → 0.78 | 92 → 92 | 135 → 106 | 886 → 808 |
| `/buildings/:id` | 74 → 68 | 6.34 → 6.16 | 0.82 → 0.77 | 56 → 56 | 34 → 33 | 885 → 793 |
| `/tools` | 73 → 72 | 6.37 → 6.25 | 0.80 → 0.76 | 56 → 56 | 34 → 34 | 866 → 787 |
| `/tools/account-overview` | 104 → 87 | 7.61 → 7.04 | 1.01 → 0.87 | 64 → 64 | 48 → 40 | 1095 → 900 |
| `/tools/claim-planner` | 103 → 80 | 7.71 → 6.99 | 1.46 → 0.84 | 60 → 64 | 40 → 39 | 903 → 866 |
| `/tools/claim-planner/:id` | 123 → 120 | 7.86 → 7.68 | 1.05 → 0.99 | 44 → 56 | 29 → 29 | 1044 → 944 |
| `/tools/reroll-planner` | 280 → 263 | 25.45 → 19.91 | 10.16 → 1.03 | 44 → 48 | 30 → 29 | 957 → 878 |
| `/paving-preview` | 98 → 97 | 6.98 → 6.71 | 0.82 → 0.78 | 68 → 76 | 354 → 331 | 884 → 805 |
| `/tradeOrders` | 142 → 63 | 11.10 → 6.01 | 0.80 → 0.76 | 288 → 44 | 7853 → 30 | 863 → 783 |
| `/tradeOrders/:id` | 66 → 64 | 6.14 → 6.01 | 0.80 → 0.76 | 44 → 52 | 30 → 30 | 862 → 783 |

## Additional claim tabs

| View | Task (ms) | Heap (MiB) | Backing (MiB) | FCP (ms) | HTML (kB) | JS (kB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `/claims/:id/building-items` | 151 → 134 | 10.54 → 9.61 | 1.00 → 0.85 | 144 → 128 | 2303 → 1357 | 1548 → 877 |
| `/claims/:id/player-items` | 148 → 140 | 10.52 → 9.55 | 1.00 → 0.85 | 152 → 132 | 2299 → 1356 | 1548 → 877 |
| `/claims/:id/player-tools` | 144 → 133 | 10.45 → 9.54 | 0.99 → 0.85 | 136 → 132 | 2305 → 1360 | 1548 → 877 |
| `/claims/:id/player-offline-items` | 154 → 138 | 10.59 → 9.67 | 1.00 → 0.85 | 152 → 132 | 2302 → 1357 | 1548 → 877 |
| `/claims/:id/player-offline-tools` | 147 → 135 | 10.47 → 9.56 | 0.99 → 0.85 | 144 → 132 | 2305 → 1361 | 1548 → 877 |
| `/claims/:id/buildings` | 168 → 139 | 12.59 → 8.84 | 1.94 → 0.82 | 128 → 116 | 2236 → 1284 | 1548 → 834 |
| `/claims/:id/crafting` | 159 → 145 | 12.78 → 11.51 | 0.97 → 0.81 | 248 → 228 | 4650 → 3458 | 1548 → 837 |
| `/claims/:id/leaderboards` | 165 → 134 | 12.04 → 10.08 | 0.96 → 0.81 | 196 → 164 | 2621 → 1616 | 1548 → 833 |
| `/claims/:id/xp-history` | 162 → 130 | 12.18 → 9.90 | 1.22 → 1.00 | 168 → 144 | 2372 → 1479 | 1756 → 1032 |
| `/claims/:id/upgrades` | 145 → 132 | 11.59 → 10.65 | 0.95 → 0.80 | 160 → 144 | 2384 → 1438 | 1548 → 825 |
| `/claims/:id/inventory-changelogs` | 142 → 125 | 9.85 → 9.22 | 1.15 → 1.14 | 164 → 132 | 2264 → 1308 | 1548 → 1179 |
| `/claims/:id/events` | 151 → 131 | 10.59 → 9.50 | 1.06 → 0.94 | 164 → 148 | 2282 → 1352 | 1548 → 972 |
| `/claims/:id/traveler-tasks` | 230 → 190 | 17.58 → 13.74 | 3.38 → 0.82 | 132 → 112 | 2229 → 1283 | 1548 → 824 |
| `/claims/:id/marketplace` | 149 → 132 | 12.99 → 11.84 | 2.58 → 0.97 | 136 → 120 | 2233 → 1289 | 1548 → 981 |

## Additional player sections

| View | Task (ms) | Heap (MiB) | Backing (MiB) | FCP (ms) | HTML (kB) | JS (kB) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| `/players/:id/stats` | 129 → 125 | 9.34 → 8.51 | 1.19 → 0.94 | 80 → 76 | 176 → 174 | 1484 → 892 |
| `/players/:id/equipment` | 138 → 125 | 9.25 → 8.33 | 1.20 → 0.90 | 76 → 80 | 175 → 173 | 1484 → 860 |
| `/players/:id/deployables` | 113 → 105 | 8.76 → 7.83 | 1.12 → 0.83 | 80 → 76 | 184 → 181 | 1484 → 856 |
| `/players/:id/placeables` | 125 → 118 | 8.87 → 8.05 | 1.19 → 0.90 | 76 → 68 | 174 → 172 | 1484 → 860 |
| `/players/:id/farming` | 126 → 112 | 8.87 → 8.04 | 1.19 → 0.90 | 76 → 76 | 174 → 172 | 1484 → 860 |
| `/players/:id/crafting` | 118 → 111 | 8.93 → 7.99 | 1.13 → 0.84 | 88 → 80 | 182 → 180 | 1484 → 871 |
| `/players/:id/xp-history` | 145 → 138 | 11.57 → 10.16 | 1.19 → 1.10 | 92 → 92 | 208 → 206 | 1484 → 1065 |
| `/players/:id/skills` | 169 → 158 | 12.56 → 11.59 | 1.19 → 0.91 | 76 → 72 | 173 → 171 | 1484 → 863 |
| `/players/:id/traveler-tasks` | 115 → 112 | 8.94 → 8.01 | 1.21 → 0.92 | 72 → 76 | 173 → 171 | 1484 → 856 |
| `/players/:id/inventories` | 251 → 194 | 17.25 → 11.05 | 1.90 → 0.93 | 116 → 112 | 312 → 305 | 1491 → 865 |
| `/players/:id/houses` | 146 → 139 | 11.35 → 10.16 | 1.40 → 1.11 | 76 → 76 | 173 → 171 | 1762 → 1136 |

## Interaction and retention checks

Checked leaderboard switching, item tags and reset, recipe inventory selection, the reroll basket, player and claim lookups, settings, map monitor, market selection and chart/table switching, plan details, XP filters, claim item locations, building batches, player tabs, and inventory hover, keyboard focus, and search.

Repeated the claim buildings ↔ traveler tasks and player inventories ↔ skills round trips 25 times each during optimization. At the same return view, DOM node and event-listener counts stayed stable and backing storage stayed at 0.84 and 0.94 MiB respectively. After GC, heap grew from 11.32 to 12.66 MiB for claims and 12.79 to 14.69 MiB for players between the first and last round trips. Growth slowed after warm-up; this short run cannot establish long-term memory stability.

No failed API requests, uncaught page exceptions, or hydration mismatch messages appeared in the final page-load measurements. The player inventory still requested a missing local `LostGift.jxl` sprite and used its fallback.

## Follow-up — 2026-12-23

Across nine equally weighted views, mean renderer task time fell from **239 to 209 ms** (12%) and mean retained JavaScript heap from **17.03 to 13.65 MiB** (20%). The largest changes came from the crafting and traveler tabs on a large claim.

Each cell is the median of five fresh loads per version. The comparison alternated two isolated Nuxt production builds of the working tree, before and after this round of changes. Both used the same local API, sprite files, and Chromium viewport (1440 × 900). The sample used claim `504403158654886948`, item `17840106` and default settings with live updates off. This is a separate comparison from the December 13 run.

| View | Task (ms) | Heap (MiB) | FCP (ms) | Decoded HTML (kB) |
| --- | ---: | ---: | ---: | ---: |
| Claim crafting | 239 → 139 | 22.83 → 9.07 | 540 → 212 | 11,811 → 1,180 |
| Claim traveler tasks | 263 → 200 | 21.42 → 10.88 | 180 → 172 | 2,795 → 1,007 |
| Claim members | 179 → 164 | 11.93 → 11.60 | 228 → 228 | 3,046 → 1,253 |
| Claim building items | 166 → 150 | 10.39 → 10.05 | 208 → 192 | 2,869 → 1,084 |
| Claim marketplace | 205 → 193 | 15.97 → 14.29 | 204 → 180 | 2,804 → 1,017 |
| Item recipe | 330 → 311 | 21.37 → 19.71 | 52 → 48 | 30 → 30 |
| Equipment reroll planner | 297 → 270 | 19.95 → 18.36 | 56 → 52 | 30 → 30 |
| Marketplace | 219 → 209 | 14.12 → 14.05 | 60 → 60 | 45 → 45 |
| Marketplace, search `a` | 252 → 247 | 15.30 → 14.80 | 60 → 60 | 47 → 47 |

Task time covers renderer work through network idle. Heap was measured after forced garbage collection. Small timing differences can reflect run-to-run variation. HTML excludes subsequent API requests, including the recipe catalog. No failed requests, uncaught page exceptions or hydration mismatches appeared in the 90 measured loads.

- Claim inventories now carry compact location tuples. Opening an item expands only its slots. The traveler table reuses player URLs across tasks.
- Claim crafting initially requests active projects. Showing passive crafts fetches a fresh snapshot and subscribes to their live updates. On this claim, that added about 13,800 projects. In two separate trials with live updates enabled, heap reached 26–27 MiB while showing them and returned to about 11.5 MiB after hiding them. Player crafting still loads all projects.
- Recipe and market views retain fewer catalog fields and avoid repeated grouping. The updated recipe graph matched all 6,455 original item entries, and all 1,890 equipment targets produced the same reroll decisions and estimates for both optimization priorities.
