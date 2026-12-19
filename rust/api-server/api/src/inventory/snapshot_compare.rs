//! Compare the usual PostgreSQL JSONB wire representation without allocating
//! a second pocket vector. A mismatch is never evidence of a change: the
//! typed decoder handles other formats, unknown fields and malformed data.
use entity::inventory::{InventoryDbRow, ItemType, Model, Pocket};
use sea_orm::{
    DbErr, FromQueryResult, QueryResult,
    sqlx::{Row, postgres::PgValueFormat},
};

pub(super) fn matches(row: &QueryResult, model: &Model) -> Result<bool, DbErr> {
    if let Some(pg) = row.try_as_pg_row()
        && let Ok(raw) = pg.try_get_raw("pockets")
        && raw.format() == PgValueFormat::Binary
        && let Ok([1, json @ ..]) = raw.as_bytes()
        && canonical(json, &model.pockets).is_some()
    {
        // The caller has already matched entity_id. Still validate all scalar
        // fields before observing the result, even if the first one differs.
        let saved: (i32, i32, i64, i64, i16) = (
            row.try_get("", "inventory_index")?,
            row.try_get("", "cargo_index")?,
            row.try_get("", "owner_entity_id")?,
            row.try_get("", "player_owner_entity_id")?,
            row.try_get("", "region")?,
        );
        return Ok(saved
            == (
                model.inventory_index,
                model.cargo_index,
                model.owner_entity_id,
                model.player_owner_entity_id,
                model.region,
            ));
    }
    Ok(&InventoryDbRow::from_query_result(row, "")?.0 == model)
}

// Check exact bytes including punctuation and the end of the array. There
// are no user strings: all variable fields are integers, booleans or enums.
fn canonical(mut json: &[u8], pockets: &[Pocket]) -> Option<()> {
    let mut number = itoa::Buffer::new();
    json = json.strip_prefix(b"[")?;
    for (i, pocket) in pockets.iter().enumerate() {
        if i != 0 {
            json = json.strip_prefix(b", ")?;
        }
        json = if pocket.locked {
            json.strip_prefix(br#"{"locked": true, "volume": "#)?
        } else {
            json.strip_prefix(br#"{"locked": false, "volume": "#)?
        };
        json = json.strip_prefix(number.format(pocket.volume).as_bytes())?;
        if let Some(stack) = &pocket.contents {
            json = json.strip_prefix(br#", "contents": {"item_id": "#)?;
            json = json.strip_prefix(number.format(stack.item_id).as_bytes())?;
            json = json.strip_prefix(br#", "quantity": "#)?;
            json = json.strip_prefix(number.format(stack.quantity).as_bytes())?;
            json = match stack.item_type {
                ItemType::Item => json.strip_prefix(br#", "item_type": "Item", "durability": "#)?,
                ItemType::Cargo => {
                    json.strip_prefix(br#", "item_type": "Cargo", "durability": "#)?
                }
            };
            json = match stack.durability {
                Some(value) => json.strip_prefix(number.format(value).as_bytes())?,
                None => json.strip_prefix(b"null")?,
            };
            json = json.strip_prefix(b"}}")?;
        } else {
            json = json.strip_prefix(br#", "contents": null}"#)?;
        }
    }
    (json == b"]").then_some(())
}

#[cfg(test)]
#[tokio::test]
#[ignore = "requires FIXED_SHAPE_TEST_DATABASE_URL; read-only"]
async fn jsonb_comparison_matches_typed_decode_including_fallback() -> anyhow::Result<()> {
    use sea_orm::{ConnectionTrait, Database, DbBackend, Statement};
    let db = Database::connect(std::env::var("FIXED_SHAPE_TEST_DATABASE_URL")?).await?;
    let read = |pockets: String| {
        db.query_one_raw(Statement::from_sql_and_values(
        DbBackend::Postgres, "SELECT 1::bigint AS entity_id, $1::jsonb AS pockets, 0 AS inventory_index,
        2 AS cargo_index, 3::bigint AS owner_entity_id, 4::bigint AS player_owner_entity_id, 7::smallint AS region",
        [pockets.into()]))
    };
    let json = r#"[{"volume":-2147483648,"locked":true,"contents":null},
        {"volume":0,"locked":false,"contents":{"item_id":-2,"quantity":99,"item_type":"Item","durability":null}},
        {"volume":2147483647,"locked":false,"contents":{"item_id":1,"quantity":0,"item_type":"Cargo","durability":-9}}]"#;
    let row = read(json.into()).await?.unwrap();
    let mut model = InventoryDbRow::from_query_result(&row, "")?.0;
    let raw = row.try_as_pg_row().unwrap().try_get_raw("pockets")?;
    assert_eq!(
        canonical(&raw.as_bytes().unwrap()[1..], &model.pockets),
        Some(())
    );
    assert!(matches(&row, &model)?);
    let extra = read(json.replace("\"volume\":0", "\"extra\":42,\"volume\":0"))
        .await?
        .unwrap();
    assert!(matches(&extra, &model)?);
    model.region = 9;
    assert!(!matches(&row, &model)?);
    model.region = 7;
    model.pockets[1].contents.as_mut().unwrap().quantity = 9;
    assert!(!matches(&row, &model)?);
    assert!(matches(&read("[{}]".into()).await?.unwrap(), &model).is_err());
    Ok(())
}
