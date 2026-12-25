//! Only public, parameter-independent catalog GETs belong here. Compression is
//! inside the cache; origin-specific CORS and request metrics stay outside.
use crate::{AppRouter, AppState, catalog::Catalog, items, items_and_cargo, recipes};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use axum_codec::{Accept, ContentType, routing::get};
use parking_lot::Mutex;
use std::{collections::VecDeque, sync::Arc};
use tower_http::compression::CompressionLayer;

const RECIPES: &str = "/recipes/get_all";
const ITEMS: &str = "/items/world";
const ALL: &str = "/api/bitcraft/itemsAndCargo/all";
const META: &str = "/api/bitcraft/itemsAndCargo/meta";
const MARKET: &str = "/market/item_cargo_desc";
const PATHS: [&str; 5] = [RECIPES, ITEMS, ALL, META, MARKET];
const MAX_SLOTS: usize = 12;
const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;

fn endpoints() -> AppRouter {
    Router::new()
        .route(RECIPES, get(recipes::get_all).into())
        .route(ITEMS, get(items::list_world_items).into())
        .route(ALL, get(items_and_cargo::get_all).into())
        .route(META, get(items_and_cargo::meta).into())
        .route(
            MARKET,
            get(crate::auction_listing_state::market_item_cargo_desc).into(),
        )
        .layer(CompressionLayer::new())
}

pub(super) fn routes(state: &AppState) -> AppRouter {
    endpoints().route_layer(middleware::from_fn_with_state(
        Arc::clone(&state.catalog),
        cached,
    ))
}

#[derive(PartialEq)]
struct Key {
    path: &'static str,
    format: ContentType,
    encoding: &'static str,
}

impl Key {
    fn new(req: &Request, format: ContentType) -> Option<Self> {
        if req.method() != Method::GET {
            return None;
        }
        let path = PATHS.into_iter().find(|path| *path == req.uri().path())?;
        // Keep the exact offer as the key. Unusual negotiation (quality values,
        // repeated headers, etc.) goes through tower-http without caching.
        let mut offers = req.headers().get_all(header::ACCEPT_ENCODING).iter();
        let encoding = match offers.next() {
            None => "",
            Some(value) => [
                "gzip",
                "gzip, deflate",
                "gzip, deflate, br",
                "gzip, deflate, br, zstd",
                "br",
                "zstd",
            ]
            .into_iter()
            .find(|offer| value.as_bytes() == offer.as_bytes())?,
        };
        if offers.next().is_some() {
            return None;
        }
        Some(Self {
            path,
            format,
            encoding,
        })
    }
}

struct Cached {
    headers: HeaderMap,
    body: Bytes,
}

#[derive(Default)]
enum Entry {
    #[default]
    Empty,
    Ready(Cached),
    Oversized,
}

type Slot = Arc<tokio::sync::Mutex<Entry>>;

#[derive(Default)]
pub(crate) struct ResponseCache(Mutex<VecDeque<(Key, Slot)>>);

impl ResponseCache {
    fn slot(&self, key: Key) -> Slot {
        let mut slots = self.0.lock();
        let slot = if let Some(i) = slots.iter().position(|(k, _)| k == &key) {
            slots.remove(i).unwrap().1
        } else {
            if slots.len() == MAX_SLOTS {
                slots.pop_front();
            }
            Slot::default()
        };
        slots.push_back((key, Arc::clone(&slot)));
        slot
    }

    // Detach in-flight builders too: a late response can only populate its old slot.
    pub(crate) fn clear(&self) {
        self.0.lock().clear();
    }

    pub(crate) fn invalidate_recipes(&self) {
        self.0.lock().retain(|(key, _)| key.path != RECIPES);
    }
}

async fn cached(
    State(catalog): State<Arc<Catalog>>,
    accept: Accept,
    req: Request,
    next: Next,
) -> Response {
    let Some(key) = Key::new(&req, accept.content_type()) else {
        let path = PATHS
            .into_iter()
            .find(|p| *p == req.uri().path())
            .unwrap_or("other");
        metrics::counter!("catalog_response_cache_total", "result" => "bypass", "path" => path)
            .increment(1);
        return next.run(req).await;
    };
    let path = key.path;
    let slot = catalog.responses.slot(key);
    let mut entry = slot.lock().await;
    match &*entry {
        Entry::Ready(hit) => {
            metrics::counter!("catalog_response_cache_total", "result" => "hit", "path" => path)
                .increment(1);
            return (hit.headers.clone(), hit.body.clone()).into_response();
        }
        Entry::Oversized => {
            drop(entry);
            metrics::counter!("catalog_response_cache_total", "result" => "oversized", "path" => path).increment(1);
            return next.run(req).await;
        }
        Entry::Empty => {}
    }
    metrics::counter!("catalog_response_cache_total", "result" => "miss", "path" => path)
        .increment(1);
    let response = next.run(req).await;
    if response.status() != StatusCode::OK {
        return response;
    }
    let (parts, body) = response.into_parts();
    let bytes = match to_bytes(body, usize::MAX).await {
        Ok(bytes) => bytes,
        Err(error) => {
            tracing::error!(%error, "catalog response compression failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if bytes.len() <= MAX_BODY_BYTES {
        *entry = Entry::Ready(Cached {
            headers: parts.headers.clone(),
            body: bytes.clone(),
        });
    } else {
        *entry = Entry::Oversized;
    }
    Response::from_parts(parts, Body::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inventory::resolution_tests::{cargo_description, item_description};
    use tower::ServiceExt;

    fn fixture(size: i32) -> AppState {
        let state = AppState::new(
            Default::default(),
            tokio::sync::mpsc::unbounded_channel().0,
            Default::default(),
        );
        let items = (0..size)
            .map(|id| {
                let mut item = item_description();
                item.id = id;
                item.name = format!("Example item {id}");
                item.tag = format!("Group {}", id % 30);
                (id, Arc::new(item))
            })
            .collect();
        let cargo = (0..size / 10)
            .map(|id| {
                let mut row = cargo_description();
                row.id = id;
                (id, Arc::new(row))
            })
            .collect();
        state.catalog.replace(items, cargo);
        state
    }

    async fn fetch(
        router: &Router,
        path: &str,
        accept: &str,
        encoding: Option<&str>,
    ) -> (HeaderMap, Bytes) {
        let mut req = Request::builder().uri(path).header(header::ACCEPT, accept);
        if let Some(value) = encoding {
            req = req.header(header::ACCEPT_ENCODING, value);
        }
        let response = router
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let (parts, body) = response.into_parts();
        (parts.headers, to_bytes(body, usize::MAX).await.unwrap())
    }

    #[tokio::test]
    async fn isolates_formats_encodings_and_routes_and_invalidates_live_data() {
        let state = fixture(20);
        let router = routes(&state).with_state(state.clone());
        let json = "application/json";
        let msg = "application/vnd.msgpack";
        let plain = fetch(&router, ALL, json, None).await;
        let packed = fetch(&router, ALL, msg, None).await;
        assert_ne!(
            plain.0[header::CONTENT_TYPE],
            packed.0[header::CONTENT_TYPE]
        );
        let compressed = fetch(&router, ALL, msg, Some("gzip")).await;
        assert_eq!(compressed.0[header::CONTENT_ENCODING], "gzip");
        assert_eq!(compressed, fetch(&router, ALL, msg, Some("gzip")).await);
        assert_eq!(plain, fetch(&router, ALL, json, None).await);
        assert_eq!(packed, fetch(&router, ALL, msg, None).await);
        assert_ne!(plain.1, fetch(&router, ITEMS, json, None).await.1);
        let recipes = fetch(&router, RECIPES, json, None).await;
        state.item_list_desc.insert(
            4,
            Arc::new(entity::item_list_desc::Model {
                id: 4,
                name: "test".into(),
                possibilities: vec![],
            }),
        );
        state.catalog.responses.invalidate_recipes();
        assert_ne!(recipes.1, fetch(&router, RECIPES, json, None).await.1);
        assert_eq!(
            plain.1.as_ptr(),
            fetch(&router, ALL, json, None).await.1.as_ptr()
        );
        state.catalog.remove_item(1);
        assert_ne!(plain.1, fetch(&router, ALL, json, None).await.1);
        let meta = fetch(&router, META, json, None).await;
        state.catalog.replace_cargo(Default::default());
        assert_ne!(meta.1, fetch(&router, META, json, None).await.1);
    }

    #[tokio::test]
    async fn eviction_and_invalidation_detach_in_flight_builds() {
        let cache = ResponseCache::default();
        let key = |path, encoding| Key {
            path,
            format: ContentType::MsgPack,
            encoding,
        };
        let first = cache.slot(key(RECIPES, ""));
        let _building = first.lock().await;
        cache.invalidate_recipes();
        assert!(!Arc::ptr_eq(&first, &cache.slot(key(RECIPES, ""))));
        for encoding in ["gzip", "br", "zstd"] {
            for path in PATHS {
                cache.slot(key(path, encoding));
            }
        }
        let slots = cache.0.lock();
        assert_eq!(slots.len(), MAX_SLOTS);
        assert!(slots.iter().all(|(k, _)| !k.encoding.is_empty()));
    }

    #[tokio::test]
    async fn simultaneous_reads_share_one_body_and_head_cannot_seed_a_get() {
        let state = fixture(20);
        let router = routes(&state).with_state(state.clone());
        let head = Request::builder()
            .method(Method::HEAD)
            .uri(ALL)
            .body(Body::empty())
            .unwrap();
        router.clone().oneshot(head).await.unwrap();
        assert!(state.catalog.responses.0.lock().is_empty());
        let requests = (0..10).map(|_| fetch(&router, ALL, "application/json", Some("gzip")));
        let replies = futures::future::join_all(requests).await;
        assert!(!replies[0].1.is_empty());
        assert!(
            replies
                .iter()
                .all(|(_, b)| b.as_ptr() == replies[0].1.as_ptr())
        );
        fetch(&router, ALL, "application/json", Some("gzip;q=0")).await;
        assert_eq!(state.catalog.responses.0.lock().len(), 1);
    }

    #[tokio::test]
    #[ignore = "manual HTTP/1.1 benchmark over loopback"]
    async fn compare_catalog_http() {
        use std::time::Instant;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        let state = fixture(5000);
        let mut servers = Vec::new();
        for app in [endpoints(), routes(&state)] {
            let app = app
                .layer(tower_http::cors::CorsLayer::new())
                .route_layer(middleware::from_fn(crate::track_metrics))
                .with_state(state.clone());
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            servers.push((addr, task));
        }
        for encoding in ["identity", "gzip", "gzip, deflate, br, zstd"] {
            let mut samples = [Vec::new(), Vec::new()];
            let mut totals = [std::time::Duration::ZERO; 2];
            for pass in 0..10 {
                for i in [pass % 2, 1 - pass % 2] {
                    let start = Instant::now();
                    let mut size = 0;
                    for path in PATHS {
                        let offer = if encoding == "identity" {
                            String::new()
                        } else {
                            format!("Accept-Encoding: {encoding}\r\n")
                        };
                        let request = format!(
                            "GET {path} HTTP/1.1\r\nHost: localhost\r\nAccept: application/vnd.msgpack\r\n{offer}Connection: close\r\n\r\n"
                        );
                        let mut socket = TcpStream::connect(servers[i].0).await.unwrap();
                        socket.write_all(request.as_bytes()).await.unwrap();
                        let mut reply = Vec::new();
                        socket.read_to_end(&mut reply).await.unwrap();
                        assert!(reply.starts_with(b"HTTP/1.1 200 OK\r\n"));
                        size += reply.len();
                    }
                    let elapsed = start.elapsed();
                    totals[i] += elapsed;
                    if pass > 0 {
                        samples[i].push(elapsed);
                    } else {
                        eprintln!("{encoding} cache={i} cold {size} bytes {elapsed:?}");
                    }
                }
            }
            let [before, after] = samples.map(|mut times| {
                times.sort_unstable();
                times[4]
            });
            eprintln!("{encoding} median HTTP batch {before:?} -> {after:?}");
            eprintln!(
                "{encoding} 50 requests including first fills: {:?} -> {:?}",
                totals[0], totals[1]
            );
        }
        for (_, server) in servers {
            server.abort();
        }
    }
}
