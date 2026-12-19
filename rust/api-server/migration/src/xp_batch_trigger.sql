DROP TRIGGER experience_history_record ON experience_state;

-- A statement that can change a key cannot match OLD and NEW by that key.
-- Route such statements through the original row trigger, including multi-row
-- changes that reuse another row's former key. The live upsert sets neither key.
CREATE FUNCTION mark_experience_key_update() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM set_config('bitcraft.xp_key_update', 'on', true);
    RETURN NULL;
END $$;
CREATE TRIGGER xp_key_update BEFORE UPDATE OF entity_id, skill_id ON experience_state
FOR EACH STATEMENT EXECUTE FUNCTION mark_experience_key_update();
CREATE TRIGGER xp_key_history AFTER UPDATE OF entity_id, skill_id ON experience_state
FOR EACH ROW EXECUTE FUNCTION record_player_experience_history();

CREATE FUNCTION record_player_experience_batch() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'INSERT' THEN
        INSERT INTO player_experience_history (recorded_at, player_id, skill_id, previous_experience, experience, region)
        SELECT clock_timestamp(), entity_id, skill_id, NULL, experience, region FROM new_rows;
    ELSIF current_setting('bitcraft.xp_key_update', true) = 'on' THEN
        PERFORM set_config('bitcraft.xp_key_update', 'off', true);
    ELSE
        INSERT INTO player_experience_history (recorded_at, player_id, skill_id, previous_experience, experience, region)
        SELECT clock_timestamp(), n.entity_id, n.skill_id, NULL, n.experience, n.region
        FROM new_rows n JOIN old_rows o USING (entity_id, skill_id)
        WHERE n.experience IS DISTINCT FROM o.experience;
    END IF;
    RETURN NULL;
END $$;
CREATE TRIGGER xp_insert AFTER INSERT ON experience_state
REFERENCING NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION record_player_experience_batch();
CREATE TRIGGER xp_update AFTER UPDATE ON experience_state
REFERENCING OLD TABLE AS old_rows NEW TABLE AS new_rows FOR EACH STATEMENT EXECUTE FUNCTION record_player_experience_batch();
