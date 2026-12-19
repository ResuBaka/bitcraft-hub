DROP TRIGGER xp_insert ON experience_state;
DROP TRIGGER xp_update ON experience_state;
DROP TRIGGER xp_key_update ON experience_state;
DROP TRIGGER xp_key_history ON experience_state;
DROP FUNCTION mark_experience_key_update();
DROP FUNCTION record_player_experience_batch();
CREATE TRIGGER experience_history_record AFTER INSERT OR UPDATE ON experience_state
FOR EACH ROW EXECUTE FUNCTION record_player_experience_history();
