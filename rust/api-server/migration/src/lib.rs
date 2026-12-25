pub use sea_orm_migration::prelude::*;

mod m20220101_000001_player_state;
mod m20240727_170250_skill_desc;
mod m20240728_160123_vehicle_state;
mod m20240801_163734_changes_experience_state;
mod m20241201_181644_fix_typo_for_player_state;
mod m20241203_212013_vault_state;
mod m20241204_132147_collectible_desc;
mod m20241208_112015_inventory_changelog;
mod m20241208_205237_raw_event_data;
mod m20241210_182840_raw_event_data_user_id;
mod m20250219_215440_add_to_item_desc_convert_to_on_durability_zero;
mod m20250219_221732_add_to_building_desc_interact_permission;
mod m20250220_115114_add_crafting_recipe;
mod m20250221_122758_add_new_fields_to_collectible_desc;
mod m20250221_220058_player_to_claim;
mod m20250317_184148_remove_interaction_level_from_building_desc;
mod m20250427_141500_small_changes_for_beta;
mod m20250601_141123_fix_type_claim_tech_state_scheduled_id;
mod m20250602_184227_building_nickname_state;
mod m20250605_111309_fix_crafting_recipe;
mod m20250612_121707_redo_inventory_changelog;
mod m20250617_140552_treveler_tasks;
mod m20250622_112143_correct_item_cargo_desc_id_type;
mod m20250718_234013_set_correct_cargo_desc_type;
mod m20250721_155813_add_region_to_state_data;
mod m20250816_092123_inventory_changelog_hypetable;
mod m20250816_105212_inventory_changelog_hypetable_compression;
mod m20250819_160231_add_two_now_field_to_collectible_desc;
mod m20260211_000001_create_interior_network_desc;
mod m20260211_000002_create_dimension_description_state;
mod m20260211_000003_create_player_housing_state;
mod m20260211_000004_create_permission_state;
mod m20260212_000001_create_portal_state;
mod m20260212_000002_create_location_state;
mod m20260212_000003_add_indices;
mod m20260212_000004_fix_location_state_types;
mod m20260212_000005_add_region_to_location_state;
mod m20260216_000001_create_resource_tables;
mod m20260225_202858_handle_ea_part_2;
mod m20260227_160220_add_new_fields_to_claim_tech_desc;
mod m20260301_131918_add_region_to_travler_tasks_state;
mod m20260321_113758_inventory_pocket_jsonb;
mod m20260330_184152_progressive_action_state;
mod m20260503_080615_migrate_to_number_for_region_storage;
mod m20260503_091149_remove_region_from_player_housing_state;
mod m20260825_145603_move_to_v2_of_deployable_state;
mod m20261003_000001_claim_event;
mod m20261004_000001_claim_member_events;
mod m20261031_000001_player_username_trigram;
mod m20261031_000002_item_name_trigram;
mod m20261031_000003_experience_history;
mod m20261031_000004_experience_aggregates;
mod m20261101_000001_leaderboard_snapshots;
mod m20261101_000002_experience_claim_history;
mod m20261101_000003_unify_experience_history;
mod m20261113_000001_fix_claim_tech_desc_identity;
mod m20261115_000001_public_progressive_action_state;
mod m20261115_000002_craft_activity;
mod m20261115_000003_passive_craft_state;
mod m20261115_000004_progressive_action_building_index;
mod m20261115_000005_craft_owner_indexes;
mod m20261117_000001_extraction_xp;
mod m20261124_000001_empire;
mod m20261124_000002_watchtower_history;
mod m20261124_000003_empire_decay_parameters;
mod m20261124_000004_resource_health;
mod m20261124_000005_placeables;
mod m20261124_000006_placeable_tag;
mod m20261124_000007_placeable_outcomes;
mod m20261126_000001_atlas_building_locations;
mod m20261126_000002_atlas_resource_locations;
mod m20261126_000003_atlas_resource_subscription;
mod m20261126_000004_atlas_resource_clusters;
mod m20261126_000005_atlas_resource_cluster_positions;
mod m20261127_000001_craft_activity_columnstore;
mod m20261127_000002_player_experience_history_columnstore;
mod m20261128_000001_xp_month_history;
mod m20261128_000002_xp_minute_history;
mod m20261205_000001_market_trade_history;
mod m20261205_000002_claim_planner;
mod m20261205_000003_claim_brush;
mod m20261206_000001_claim_import;
mod m20261206_000002_claim_layers;
mod m20261206_000003_claim_sharing;
mod m20261206_000004_claim_edit_code;
mod m20261206_000005_claim_layer_deletion;
mod m20261206_000006_construction_recipe_buildings;
mod m20261206_000007_claim_selection_moves;
mod m20261218_000001_batch_experience_history;
mod m20261218_000002_duplicate_state_indexes;
mod m20261218_000003_snapshot_indexes;
mod m20261218_000004_xp_append_index;
mod m20261218_000005_craft_activity_indexes;
mod m20261223_000001_atlas_building;
mod m20261224_000001_resource_autovacuum;
mod m20261224_000002_xp_compression_after_one_day;

pub struct Migrator;

#[async_trait::async_trait]
impl MigratorTrait for Migrator {
    fn migrations() -> Vec<Box<dyn MigrationTrait>> {
        vec![
            Box::new(m20220101_000001_player_state::Migration),
            Box::new(m20240727_170250_skill_desc::Migration),
            Box::new(m20240728_160123_vehicle_state::Migration),
            Box::new(m20240801_163734_changes_experience_state::Migration),
            Box::new(m20241201_181644_fix_typo_for_player_state::Migration),
            Box::new(m20241203_212013_vault_state::Migration),
            Box::new(m20241204_132147_collectible_desc::Migration),
            Box::new(m20241208_112015_inventory_changelog::Migration),
            Box::new(m20241208_205237_raw_event_data::Migration),
            Box::new(m20241210_182840_raw_event_data_user_id::Migration),
            Box::new(m20250219_215440_add_to_item_desc_convert_to_on_durability_zero::Migration),
            Box::new(m20250219_221732_add_to_building_desc_interact_permission::Migration),
            Box::new(m20250220_115114_add_crafting_recipe::Migration),
            Box::new(m20250221_122758_add_new_fields_to_collectible_desc::Migration),
            Box::new(m20250221_220058_player_to_claim::Migration),
            Box::new(m20250317_184148_remove_interaction_level_from_building_desc::Migration),
            Box::new(m20250427_141500_small_changes_for_beta::Migration),
            Box::new(m20250601_141123_fix_type_claim_tech_state_scheduled_id::Migration),
            Box::new(m20250602_184227_building_nickname_state::Migration),
            Box::new(m20250605_111309_fix_crafting_recipe::Migration),
            Box::new(m20250612_121707_redo_inventory_changelog::Migration),
            Box::new(m20250617_140552_treveler_tasks::Migration),
            Box::new(m20250622_112143_correct_item_cargo_desc_id_type::Migration),
            Box::new(m20250718_234013_set_correct_cargo_desc_type::Migration),
            Box::new(m20250721_155813_add_region_to_state_data::Migration),
            Box::new(m20250816_092123_inventory_changelog_hypetable::Migration),
            Box::new(m20250816_105212_inventory_changelog_hypetable_compression::Migration),
            Box::new(m20250819_160231_add_two_now_field_to_collectible_desc::Migration),
            Box::new(m20260211_000001_create_interior_network_desc::Migration),
            Box::new(m20260211_000002_create_dimension_description_state::Migration),
            Box::new(m20260211_000003_create_player_housing_state::Migration),
            Box::new(m20260211_000004_create_permission_state::Migration),
            Box::new(m20260212_000001_create_portal_state::Migration),
            Box::new(m20260212_000002_create_location_state::Migration),
            Box::new(m20260212_000003_add_indices::Migration),
            Box::new(m20260212_000004_fix_location_state_types::Migration),
            Box::new(m20260212_000005_add_region_to_location_state::Migration),
            Box::new(m20260216_000001_create_resource_tables::Migration),
            Box::new(m20260225_202858_handle_ea_part_2::Migration),
            Box::new(m20260227_160220_add_new_fields_to_claim_tech_desc::Migration),
            Box::new(m20260301_131918_add_region_to_travler_tasks_state::Migration),
            Box::new(m20260321_113758_inventory_pocket_jsonb::Migration),
            Box::new(m20260330_184152_progressive_action_state::Migration),
            Box::new(m20260503_080615_migrate_to_number_for_region_storage::Migration),
            Box::new(m20260503_091149_remove_region_from_player_housing_state::Migration),
            Box::new(m20260825_145603_move_to_v2_of_deployable_state::Migration),
            Box::new(m20261003_000001_claim_event::Migration),
            Box::new(m20261004_000001_claim_member_events::Migration),
            Box::new(m20261031_000001_player_username_trigram::Migration),
            Box::new(m20261031_000002_item_name_trigram::Migration),
            Box::new(m20261031_000003_experience_history::Migration),
            Box::new(m20261031_000004_experience_aggregates::Migration),
            Box::new(m20261101_000001_leaderboard_snapshots::Migration),
            Box::new(m20261101_000002_experience_claim_history::Migration),
            Box::new(m20261101_000003_unify_experience_history::Migration),
            Box::new(m20261113_000001_fix_claim_tech_desc_identity::Migration),
            Box::new(m20261115_000001_public_progressive_action_state::Migration),
            Box::new(m20261115_000002_craft_activity::Migration),
            Box::new(m20261115_000003_passive_craft_state::Migration),
            Box::new(m20261115_000004_progressive_action_building_index::Migration),
            Box::new(m20261115_000005_craft_owner_indexes::Migration),
            Box::new(m20261117_000001_extraction_xp::Migration),
            Box::new(m20261124_000001_empire::Migration),
            Box::new(m20261124_000002_watchtower_history::Migration),
            Box::new(m20261124_000003_empire_decay_parameters::Migration),
            Box::new(m20261124_000004_resource_health::Migration),
            Box::new(m20261124_000005_placeables::Migration),
            Box::new(m20261124_000006_placeable_tag::Migration),
            Box::new(m20261124_000007_placeable_outcomes::Migration),
            Box::new(m20261126_000001_atlas_building_locations::Migration),
            Box::new(m20261126_000002_atlas_resource_locations::Migration),
            Box::new(m20261126_000003_atlas_resource_subscription::Migration),
            Box::new(m20261126_000004_atlas_resource_clusters::Migration),
            Box::new(m20261126_000005_atlas_resource_cluster_positions::Migration),
            Box::new(m20261127_000001_craft_activity_columnstore::Migration),
            Box::new(m20261127_000002_player_experience_history_columnstore::Migration),
            Box::new(m20261128_000001_xp_month_history::Migration),
            Box::new(m20261128_000002_xp_minute_history::Migration),
            Box::new(m20261205_000001_market_trade_history::Migration),
            Box::new(m20261205_000002_claim_planner::Migration),
            Box::new(m20261205_000003_claim_brush::Migration),
            Box::new(m20261206_000001_claim_import::Migration),
            Box::new(m20261206_000002_claim_layers::Migration),
            Box::new(m20261206_000003_claim_sharing::Migration),
            Box::new(m20261206_000004_claim_edit_code::Migration),
            Box::new(m20261206_000005_claim_layer_deletion::Migration),
            Box::new(m20261206_000006_construction_recipe_buildings::Migration),
            Box::new(m20261206_000007_claim_selection_moves::Migration),
            Box::new(m20261218_000001_batch_experience_history::Migration),
            Box::new(m20261218_000002_duplicate_state_indexes::Migration),
            Box::new(m20261218_000003_snapshot_indexes::Migration),
            Box::new(m20261218_000004_xp_append_index::Migration),
            Box::new(m20261218_000005_craft_activity_indexes::Migration),
            Box::new(m20261223_000001_atlas_building::Migration),
            Box::new(m20261224_000001_resource_autovacuum::Migration),
            Box::new(m20261224_000002_xp_compression_after_one_day::Migration),
        ]
    }
}
