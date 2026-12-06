use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared(
                "CREATE INDEX claim_plan_deleted_layer ON claim_plan_change(plan,layer)
               WHERE kind='delete_layer' AND reverts IS NULL;
             CREATE VIEW claim_plan_available_layer AS
               SELECT c.plan,c.layer FROM claim_plan_active_change c
               LEFT JOIN claim_plan_part p ON p.plan=c.plan AND p.layer=c.layer
               WHERE c.kind='layer' AND NOT EXISTS (
                 SELECT 1 FROM claim_plan_active_change d WHERE d.plan=c.plan
                   AND d.kind='delete_layer' AND d.layer IN(c.layer,p.parent))
               AND (p.parent IS NULL OR EXISTS (
                 SELECT 1 FROM claim_plan_active_change parent WHERE parent.plan=c.plan
                   AND parent.revision=p.parent AND parent.kind='layer'))",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager.get_connection().execute_unprepared(
            "DO $$ BEGIN IF EXISTS(SELECT 1 FROM claim_plan_change WHERE kind='delete_layer')
             THEN RAISE EXCEPTION 'Cannot downgrade plans with layer deletion history'; END IF; END $$;
             DROP VIEW claim_plan_available_layer; DROP INDEX claim_plan_deleted_layer"
        ).await?;
        Ok(())
    }
}
