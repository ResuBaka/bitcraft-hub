use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "CREATE TABLE market_trade_history (
                id BIGSERIAL PRIMARY KEY,
                timestamp TIMESTAMPTZ NOT NULL,
                region SMALLINT NOT NULL,
                listing_entity_id BIGINT NOT NULL,
                listing_remaining_quantity INTEGER NOT NULL,
                listing_type TEXT NOT NULL,
                claim_entity_id BIGINT NOT NULL,
                buyer_entity_id BIGINT NOT NULL,
                seller_entity_id BIGINT NOT NULL,
                item_type INTEGER NOT NULL,
                item_id INTEGER NOT NULL,
                quantity INTEGER NOT NULL,
                unit_price INTEGER NOT NULL,
                UNIQUE (region, listing_entity_id, timestamp, listing_remaining_quantity)
             );
             CREATE INDEX market_trade_history_time ON market_trade_history (timestamp, id);
             CREATE INDEX market_trade_history_item_time ON market_trade_history (item_type, item_id, timestamp, id)"
        ).await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE market_trade_history")
            .await?;
        Ok(())
    }
}
