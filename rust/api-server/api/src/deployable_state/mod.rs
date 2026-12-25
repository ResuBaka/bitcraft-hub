pub(crate) mod bitcraft;

// Inventory and mounted-player lookups only read these four fields.
pub(crate) struct CachedDeployable {
    pub(crate) owner_id: i64,
    pub(crate) nickname: Box<str>,
    pub(crate) deployable_description_id: i32,
    pub(crate) region: entity::shared::Region,
}

impl crate::AppState {
    fn cache_deployable(&self, row: &entity::deployable_state::Model) {
        use dashmap::mapref::entry::Entry;
        match self.deployable_state.entry(row.entity_id) {
            Entry::Occupied(mut entry) => {
                let cached = entry.get_mut();
                cached.owner_id = row.owner_id;
                cached.deployable_description_id = row.deployable_description_id;
                cached.region = row.region;
                if *cached.nickname != row.nickname {
                    cached.nickname = row.nickname.as_str().into();
                }
            }
            Entry::Vacant(entry) => {
                entry.insert(CachedDeployable {
                    owner_id: row.owner_id,
                    nickname: row.nickname.as_str().into(),
                    deployable_description_id: row.deployable_description_id,
                    region: row.region,
                });
            }
        }
    }
}

#[tokio::test]
async fn cache_keeps_the_name_allocation_when_ownership_changes() {
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let state = crate::AppState::new(Default::default(), tx, Default::default());
    let mut row = entity::deployable_state::Model {
        entity_id: 1,
        owner_id: 2,
        claim_entity_id: 3,
        direction: 0,
        deployable_description_id: 4,
        nickname: "cart".into(),
        hidden: false,
        appearance_override_id: 0,
        region: 1,
    };
    state.cache_deployable(&row);
    let name = state.deployable_state.get(&1).unwrap().nickname.as_ptr();
    row.region = 2;
    row.owner_id = 5;
    row.deployable_description_id = 6;
    state.cache_deployable(&row);
    {
        let cached = state.deployable_state.get(&1).unwrap();
        assert_eq!(cached.nickname.as_ptr(), name);
        assert_eq!(cached.owner_id, 5);
        assert_eq!(cached.region, 2);
        assert_eq!(cached.deployable_description_id, 6);
    }
    row.nickname = "wagon".into();
    state.cache_deployable(&row);
    assert_eq!(&*state.deployable_state.get(&1).unwrap().nickname, "wagon");
    assert!(size_of::<CachedDeployable>() < size_of::<entity::deployable_state::Model>());
}
