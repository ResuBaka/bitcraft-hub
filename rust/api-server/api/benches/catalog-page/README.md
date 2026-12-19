# Catalog HTTP replay

From `rust/api-server`:

```sh
cargo test --locked -p api --lib compare_catalog_http -- --ignored --nocapture
```

Two Axum servers share a synthetic catalog of 5,000 items and 500 cargo
descriptions. The recipe and item-list tables are empty. Both use the same
handlers, compression, metrics middleware and CORS layer. Only the second caches
response bodies. The client alternates server order and reads the entire HTTP/1.1
response over a fresh loopback connection for every request. It requests MessagePack
from `/recipes/get_all`, `/items/world`, `/api/bitcraft/itemsAndCargo/all`,
`/api/bitcraft/itemsAndCargo/meta` and `/market/item_cargo_desc` in that order.

Local test profile, elapsed time for ten passes (50 requests **including the
first five fills**), one run:

| Accept-Encoding | Uncached | Cached | Speedup |
|---|---:|---:|---:|
| Absent | 91.25 ms | 18.13 ms | 5.0× |
| `gzip` | 269.16 ms | 29.57 ms | 9.1× |
| `gzip, deflate, br, zstd` | 112.59 ms | 14.06 ms | 8.0× |

This measures repeated catalog reads with stable descriptions. It excludes
external network latency, client decoding, PostgreSQL and live ingestion.
The first request for a variant still serializes and buffers the response.
The cache keeps at most 12 variants of up to 8 MiB each; active responses
and transient compression buffers can use additional memory. Catalog changes
invalidate all variants. Recipe and item-list writes invalidate the recipe route.

Check `catalog_response_cache_total` by `path` and `result` in `/metrics`
for hits, misses, bypasses and oversized responses. Rare encoding offers
and non-GET requests bypass caching. The separate `compare_catalog_pages`
test measures paginated in-memory preparation only.
