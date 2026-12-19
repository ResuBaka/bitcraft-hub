use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

// Each of these indexes duplicates a primary key or another btree, including
// column order. Keep the primary keys and the original foreign-key lookups.
const INDEXES: &[(&str, &str, &str)] = &[
    (
        "experience_state_entity_id_skill_id",
        "experience_state",
        "entity_id, skill_id",
    ),
    (
        "idx-inventory-owner-entity-id",
        "inventory",
        "owner_entity_id",
    ),
    (
        "idx-building-state-claim-entity-id",
        "building_state",
        "claim_entity_id",
    ),
    (
        "idx-deployable-state-claim-entity-id",
        "deployable_state",
        "claim_entity_id",
    ),
    ("VaultStateEntityId", "vault_state", "entity_id"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let db = manager.get_connection();
        for &(name, table, _) in INDEXES {
            // Some installations have older, hand-maintained schemas. Only
            // drop an index with an equivalent valid replacement on this table.
            db.execute_unprepared(&format!(
                r#"DO $$
                BEGIN
                  IF EXISTS (
                    SELECT FROM pg_index i
                    JOIN pg_index other ON other.indrelid = i.indrelid
                      AND other.indexrelid <> i.indexrelid
                      AND other.indkey = i.indkey AND other.indclass = i.indclass
                      AND other.indcollation = i.indcollation AND other.indoption = i.indoption
                    WHERE i.indrelid = '{table}'::regclass
                      AND i.indexrelid = to_regclass('"{name}"')
                      AND NOT i.indisunique AND NOT i.indisreplident
                      AND i.indpred IS NULL AND other.indpred IS NULL
                      AND i.indexprs IS NULL AND other.indexprs IS NULL
                      AND other.indisvalid AND other.indisready
                  ) THEN
                    DROP INDEX "{name}";
                  END IF;
                END $$"#
            ))
            .await?;
        }
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        for &(name, table, columns) in INDEXES {
            manager
                .get_connection()
                .execute_unprepared(&format!(
                    r#"CREATE INDEX IF NOT EXISTS "{name}" ON {table} ({columns})"#
                ))
                .await?;
        }
        Ok(())
    }
}
