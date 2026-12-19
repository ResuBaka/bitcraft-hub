use crate::AppState;
use axum::extract::State;
use axum::http::StatusCode;
use entity::{cargo_desc, crafting_recipe, item_desc, item_list_desc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use ts_rs::TS;

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[ts(export)]
pub(crate) struct RecipesAllResponse {
    recipes: HashMap<i32, crafting_recipe::Model>,
    cargo_desc: Arc<HashMap<i32, Arc<cargo_desc::Model>>>,
    item_desc: Arc<HashMap<i32, Arc<item_desc::Model>>>,
    item_list_desc: HashMap<i32, item_list_desc::Model>,
}
pub(crate) async fn get_all(
    state: State<AppState>,
) -> Result<axum_codec::Codec<RecipesAllResponse>, (StatusCode, &'static str)> {
    let descriptions = state.catalog.snapshot();
    Ok(axum_codec::Codec(RecipesAllResponse {
        recipes: state
            .crafting_recipe_desc
            .iter()
            .map(|value| (*value.key(), value.clone()))
            .collect(),
        cargo_desc: Arc::clone(&descriptions.cargo),
        item_desc: Arc::clone(&descriptions.items),
        item_list_desc: state
            .item_list_desc
            .iter()
            .map(|value| (*value.key(), value.clone()))
            .collect(),
    }))
}
