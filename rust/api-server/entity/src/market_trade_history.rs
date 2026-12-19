use sea_orm::entity::prelude::*;

#[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
#[sea_orm(table_name = "market_trade_history")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    pub timestamp: DateTimeUtc,
    pub region: crate::shared::Region,
    pub listing_entity_id: i64,
    pub listing_remaining_quantity: i32,
    pub listing_type: String,
    pub claim_entity_id: i64,
    pub buyer_entity_id: i64,
    pub seller_entity_id: i64,
    pub item_type: i32,
    pub item_id: i32,
    pub quantity: i32,
    pub unit_price: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
impl ActiveModelBehavior for ActiveModel {}
