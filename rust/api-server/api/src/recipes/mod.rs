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
    recipes: HashMap<i32, Arc<crafting_recipe::Model>>,
    cargo_desc: Arc<HashMap<i32, Arc<cargo_desc::Model>>>,
    item_desc: Arc<HashMap<i32, Arc<item_desc::Model>>>,
    item_list_desc: HashMap<i32, Arc<item_list_desc::Model>>,
}
pub(crate) async fn get_all(
    state: State<AppState>,
) -> Result<axum_codec::Codec<RecipesAllResponse>, (StatusCode, &'static str)> {
    let descriptions = state.catalog.snapshot();
    Ok(axum_codec::Codec(RecipesAllResponse {
        recipes: state
            .crafting_recipe_desc
            .iter()
            .map(|value| (*value.key(), Arc::clone(value.value())))
            .collect(),
        cargo_desc: Arc::clone(&descriptions.cargo),
        item_desc: Arc::clone(&descriptions.items),
        item_list_desc: state
            .item_list_desc
            .iter()
            .map(|value| (*value.key(), Arc::clone(value.value())))
            .collect(),
    }))
}

#[tokio::test]
async fn responses_share_the_cached_rows_and_keep_their_version() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Default::default(), tx, Default::default());
    let mut list = item_list_desc::Model {
        id: 1,
        name: "original".into(),
        possibilities: vec![],
    };
    let update = |row: &item_list_desc::Model| {
        crate::websocket::initial_sync::update_cache_if_changed(&state.item_list_desc, 1, row)
    };
    update(&list);
    let response = get_all(State(state.clone())).await.unwrap().0;
    update(&list);
    assert!(Arc::ptr_eq(
        &response.item_list_desc[&1],
        state.item_list_desc.get(&1).unwrap().value(),
    ));
    list.name = "updated".into();
    update(&list);
    assert_eq!(response.item_list_desc[&1].name, "original");
    assert_eq!(state.item_list_desc.get(&1).unwrap().name, "updated");
}
