use crate::catalog::Rows;
use crate::{AppState, Params};
use axum::extract::{Query, State};
use axum::http::StatusCode;
use entity::item_desc;
use serde_json::{Value, json};
use service::Query as QueryCore;
use std::sync::Arc;

pub(crate) mod bitcraft;

pub async fn list_items(
    state: State<AppState>,
    Query(params): Query<Params>,
) -> Result<axum_codec::Codec<Value>, (StatusCode, &'static str)> {
    let page = params.page.unwrap_or(1);
    let posts_per_page = params.per_page.unwrap_or(5);
    let search = params.search;

    let (items, num_pages) = QueryCore::find_items(&state.conn, page, posts_per_page, search)
        .await
        .expect("Cannot find items");
    let descriptions = state.catalog.snapshot();
    let metadata = descriptions.metadata();

    Ok(axum_codec::Codec(json!({
        "items": items,
        "tiers": metadata.item_tiers,
        "tags": metadata.item_tags,
        "perPage": posts_per_page,
        "total": num_pages.number_of_items,
        "page": page,
    })))
}

pub async fn list_world_items(
    state: State<AppState>,
) -> Result<axum_codec::Codec<Arc<Rows<item_desc::Model>>>, (StatusCode, &'static str)> {
    Ok(axum_codec::Codec(Arc::clone(
        &state.catalog.snapshot().items,
    )))
}
