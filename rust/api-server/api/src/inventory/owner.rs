use super::{bank_inventory_name, resolve_pocket};
use crate::AppState;
use entity::inventory::{InventoryDbRow, ResolvedInventory};
use sea_orm::{ConnectionTrait, DbBackend, DbErr, FromQueryResult, Statement};

// One MVCC snapshot for both ownership paths, deployable names and buildings.
// Both joins are on primary keys. OR selects each inventory only once even if
// it matches the direct, deployable and player predicates at the same time.
// A NULL player disables both player-specific paths (zero is a valid owner).
const BY_OWNER: &str = "
WITH mobile AS (
    SELECT entity_id, nickname FROM deployable_state WHERE owner_id = $2
)
SELECT i.*, m.nickname AS mobile_name, b.claim_entity_id, b.building_description_id
FROM inventory i
LEFT JOIN mobile m ON m.entity_id = i.owner_entity_id
LEFT JOIN building_state b ON b.entity_id = i.owner_entity_id
WHERE i.owner_entity_id = ANY(ARRAY(SELECT entity_id FROM mobile UNION ALL SELECT $1::bigint))
   OR i.player_owner_entity_id = $2
ORDER BY i.entity_id";

pub(super) async fn load(
    state: &AppState,
    db: &impl ConnectionTrait,
    id: i64,
    player: Option<i64>,
) -> Result<Vec<ResolvedInventory>, DbErr> {
    let rows = db
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Postgres,
            BY_OWNER,
            [id.into(), player.into()],
        ))
        .await?;
    let descriptions = state.catalog.snapshot();
    rows.into_iter()
        .map(|row| {
            let inventory = InventoryDbRow::from_query_result(&row, "")?.0;
            let owner = inventory.owner_entity_id;
            let mobile: Option<String> = row.try_get("", "mobile_name")?;
            let mut nickname = mobile.or_else(|| {
                let name = match (player == Some(owner), inventory.inventory_index) {
                    (true, 0) => "Inventory",
                    (true, 1) => "Tool belt",
                    (true, 2) => "Wallet",
                    _ => bank_inventory_name(&inventory)?,
                };
                Some(name.to_owned())
            });
            let mut claim = None;
            if nickname.is_none()
                && let Some(desc) = row.try_get::<Option<i32>>("", "building_description_id")?
            {
                let claim_id: i64 = row.try_get("", "claim_entity_id")?;
                if claim_id != 0 {
                    claim = state.claim_state.get(&claim_id).map(|m| m.clone());
                }
                nickname = state
                    .building_nickname_state
                    .get(&owner)
                    .map(|m| m.nickname.clone())
                    .or_else(|| {
                        state
                            .building_desc
                            .get(&i64::from(desc))
                            .map(|d| d.name.clone())
                    });
            }
            Ok(ResolvedInventory {
                entity_id: inventory.entity_id,
                region: inventory.region,
                pockets: inventory
                    .pockets
                    .iter()
                    .map(|p| resolve_pocket(p, &descriptions))
                    .collect(),
                inventory_index: inventory.inventory_index,
                cargo_index: inventory.cargo_index,
                owner_entity_id: owner,
                player_owner_entity_id: inventory.player_owner_entity_id,
                nickname,
                claim,
            })
        })
        .collect()
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires FIXED_SHAPE_TEST_DATABASE_URL; isolated temporary tables"]
async fn overlapping_ownership_results_return_each_inventory_once() -> anyhow::Result<()> {
    use sea_orm::{Database, TransactionTrait};
    let db = Database::connect(std::env::var("FIXED_SHAPE_TEST_DATABASE_URL")?).await?;
    let txn = db.begin().await?;
    txn.execute_unprepared("
        CREATE TEMP TABLE inventory (entity_id bigint PRIMARY KEY, pockets jsonb DEFAULT '[]',
            inventory_index int DEFAULT 0, cargo_index int DEFAULT 0,
            owner_entity_id bigint, player_owner_entity_id bigint, region smallint DEFAULT 1);
        CREATE TEMP TABLE deployable_state (entity_id bigint PRIMARY KEY, nickname text, owner_id bigint);
        CREATE TEMP TABLE building_state (entity_id bigint PRIMARY KEY, claim_entity_id bigint, building_description_id int);
        INSERT INTO deployable_state VALUES (200,'Boat',100),(201,'Cart',100),(202,'Other',999);
        INSERT INTO building_state VALUES (300,42,11),(200,42,11);
        INSERT INTO inventory (entity_id,owner_entity_id,player_owner_entity_id,inventory_index)
        VALUES (7,0,100,0),(6,201,999,0),(5,100,100,2),(4,100,0,1),
            (3,300,100,1),(2,200,100,0),(1,100,100,0),(8,202,999,0);
    ").await?;
    let (tx, _) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(db.clone(), tx, Default::default());
    state.claim_state.insert(
        42,
        entity::claim_state::Model {
            entity_id: 42,
            owner_player_entity_id: 1,
            owner_building_entity_id: 2,
            name: "Test".into(),
            neutral: false,
            region: 1,
        },
    );
    let rows = load(&state, &txn, 100, Some(100)).await?;
    let ids = |rows: &[ResolvedInventory]| rows.iter().map(|r| r.entity_id).collect::<Vec<_>>();
    assert_eq!(ids(&rows), [1, 2, 3, 4, 5, 6, 7]);
    assert_eq!(
        rows.iter()
            .map(|r| r.nickname.as_deref())
            .collect::<Vec<_>>(),
        [
            Some("Inventory"),
            Some("Boat"),
            None,
            Some("Tool belt"),
            Some("Wallet"),
            Some("Cart"),
            Some("Starter Town Bank")
        ]
    );
    assert!(rows[1].claim.is_none());
    assert_eq!(rows[2].claim.as_ref().unwrap().entity_id, 42);
    let direct = load(&state, &txn, 100, None).await?;
    assert_eq!(ids(&direct), [1, 4, 5]);
    assert!(direct.iter().all(|r| r.nickname.is_none()));
    assert_eq!(ids(&load(&state, &txn, 0, None).await?), [7]);
    txn.execute_unprepared("UPDATE inventory SET pockets = '[{}]' WHERE entity_id = 1")
        .await?;
    assert!(load(&state, &txn, 100, Some(100)).await.is_err());
    txn.rollback().await?;
    Ok(())
}
