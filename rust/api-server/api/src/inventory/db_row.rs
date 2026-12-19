use entity::inventory::Model;

pub(super) fn mock_row(model: &Model) -> std::collections::BTreeMap<String, sea_orm::Value> {
    [
        ("entity_id".to_owned(), model.entity_id.into()),
        (
            "pockets".to_owned(),
            serde_json::to_value(&model.pockets).unwrap().into(),
        ),
        ("inventory_index".to_owned(), model.inventory_index.into()),
        ("cargo_index".to_owned(), model.cargo_index.into()),
        ("owner_entity_id".to_owned(), model.owner_entity_id.into()),
        (
            "player_owner_entity_id".to_owned(),
            model.player_owner_entity_id.into(),
        ),
        ("region".to_owned(), model.region.into()),
    ]
    .into()
}

mod tests {
    use super::*;
    use entity::inventory::InventoryDbRow;
    use sea_orm::{ConnectionTrait, Database, DbBackend, FromQueryResult, MockDatabase, Statement};
    use service::Query;

    const FIXTURE: &str = r#"[
        {"volume":0,"contents":null,"locked":false,"extra":42},
        {"volume":30,"contents":{"item_id":7,"quantity":5,"item_type":"Item","durability":100},"locked":true},
        {"volume":40,"contents":{"item_id":8,"quantity":2,"item_type":"Cargo"},"locked":false}
    ]"#;

    #[tokio::test]
    async fn service_reads_preserve_rows_and_propagate_decode_errors() {
        let full = Model {
            entity_id: 123,
            pockets: serde_json::from_str(FIXTURE).unwrap(),
            inventory_index: 2,
            cargo_index: 3,
            owner_entity_id: 456,
            player_owner_entity_id: 789,
            region: 4,
        };
        let empty = Model {
            entity_id: 122,
            pockets: vec![],
            ..full.clone()
        };
        let mut invalid = mock_row(&empty);
        invalid.insert("pockets".into(), serde_json::json!([{}]).into());
        let db = MockDatabase::new(DbBackend::Postgres)
            .append_query_results([
                vec![mock_row(&full), mock_row(&empty)],
                vec![mock_row(&empty)],
                vec![mock_row(&full)],
                vec![],
                vec![mock_row(&full), invalid.clone()],
                vec![invalid],
            ])
            .into_connection();

        assert_eq!(
            Query::get_inventorys_by_owner_entity_ids(&db, vec![456])
                .await
                .unwrap(),
            [full.clone(), empty.clone()]
        );
        assert_eq!(
            Query::find_inventory_by_player_owner_entity_id(&db, 789)
                .await
                .unwrap(),
            [empty]
        );
        assert_eq!(
            Query::find_inventory_by_id(&db, 123).await.unwrap(),
            Some(full)
        );
        assert_eq!(Query::find_inventory_by_id(&db, 999).await.unwrap(), None);
        assert!(
            Query::get_inventorys_by_owner_entity_ids(&db, vec![456])
                .await
                .is_err()
        );
        assert!(Query::find_inventory_by_id(&db, 122).await.is_err());
    }

    #[tokio::test]
    #[ignore = "requires INVENTORY_TEST_DATABASE_URL; runs read-only PostgreSQL SELECT fixtures"]
    async fn postgres_direct_decode_matches_entity_and_propagates_errors() {
        let db = Database::connect(std::env::var("INVENTORY_TEST_DATABASE_URL").unwrap())
            .await
            .unwrap();
        for (json, valid) in [
            (Some("[]"), true),
            (Some(FIXTURE), true),
            (Some("null"), false),
            (Some("{}"), false),
            (Some("[{}]"), false),
            (None, false), // SQL NULL
        ] {
            let pockets =
                json.map(|value| serde_json::from_str::<serde_json::Value>(value).unwrap());
            let row = db.query_one_raw(Statement::from_sql_and_values(
                DbBackend::Postgres,
                "SELECT 123::bigint AS entity_id, $1::jsonb AS pockets, 2::integer AS inventory_index, 3::integer AS cargo_index, 456::bigint AS owner_entity_id, 789::bigint AS player_owner_entity_id, 4::smallint AS region",
                [pockets.into()],
            )).await.unwrap().unwrap();
            let legacy = Model::from_query_result(&row, "");
            let direct = InventoryDbRow::from_query_result(&row, "");
            assert_eq!(legacy.is_ok(), valid, "{json:?}");
            assert_eq!(direct.is_ok(), valid, "{json:?}");
            if valid {
                assert_eq!(legacy.unwrap(), direct.unwrap().0);
                assert!(InventoryDbRow::from_query_result(&row, "missing_").is_err());
            }
        }
        db.close().await.unwrap();
    }
}
