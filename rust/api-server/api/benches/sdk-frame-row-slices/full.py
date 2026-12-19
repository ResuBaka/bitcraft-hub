"""Full snapshot + live parity, including tables present only in gzip frames."""
import filecmp
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

here = Path(__file__).resolve().parent
repo, out, wire = map(lambda a: Path(a).resolve(), sys.argv[1:])
with wire.open("rb") as f:
    assert hashlib.file_digest(f,"sha256").hexdigest() == "c5c7878915085400621d32396d72a8d93c37ca80e6e2fc13859a3613a3bb3997", \
        "listener coverage below is for the region-14 recording"
out.mkdir(exist_ok=False)
snapshots = """active_buff_state buff_desc buff_type_desc building_desc building_nickname_state building_state
buy_order_state cargo_desc character_stats_state claim_local_state claim_member_state claim_state claim_tech_desc
claim_tech_state claim_tile_state collectible_desc crafting_recipe_desc deployable_state_v_2 dimension_description_state
dimension_network_state equipment_desc equipment_state experience_state extraction_recipe_desc food_desc health_state
interior_network_desc inventory_state item_desc item_list_desc location_state mobile_entity_state npc_desc
passive_craft_state permission_state player_action_state player_housing_state player_state player_username_state
portal_state progressive_action_state public_progressive_action_state resource_desc sell_order_state skill_desc
stamina_state traveler_task_desc traveler_task_state vault_state""".split()
assert len(snapshots) == 49
os.umask(0o077)
with tempfile.TemporaryDirectory(dir=out) as temp:
    stats = []
    for v in ["base", "candidate"]:
        work = out / v
        subprocess.run([sys.executable, here/"build.py", "prepare", work, repo], check=True)
        subprocess.run([sys.executable, here/"build.py", v+"-hook", work], check=True)
        conn = work / "sdk/sdks/rust/src/db_connection.rs"
        with conn.open("a") as f:
            f.write("""
impl<M: SpacetimeModule> DbContextImpl<M> {
    pub fn replay_snapshot(&self, msg: ws::v2::SubscribeApplied) {
        let initial_update = M::DbUpdate::parse_initial_rows(msg.rows).unwrap();
        self.process_message(ParsedMessage::SubscribeApplied { query_set_id:msg.query_set_id, initial_update }).unwrap();
    }
}
""")
        d = work/"driver"
        p = d/"shared.rs"
        s = p.read_text().replace("player_housing_state\n", "player_housing_state, player_username_state,"
                                  "vault_state, traveler_task_state, equipment_state, active_buff_state\n")
        # Explicit length framing also records callbacks on empty tables.
        s = s.replace("    imp.replay_register();", """
    macro_rules! snapshots {
        ($($table:ident),+) => {$({
            db.db.$table().on_initial_rows(|_,rows| initial(4,stringify!($table),rows.len(),rows.iter()));
            db.db.$table().on_initial_owned(|_,rows| initial(5,stringify!($table),rows.len(),rows.iter()));
        })+}
    }
    snapshots!(TABLES);
    imp.replay_register();""".replace("TABLES", ",".join(snapshots)))
        p.write_text(s)
        p = d/"main.rs"
        s = p.read_text()
        assert s.count("if tag == 4 {") == 1
        p.write_text(s.replace("if tag == 4 {", """
                if let ServerMessage::SubscribeApplied(msg) = m {
                    c.replay_snapshot(msg);
                } else if tag == 4 {""") + """
fn initial<'a,R:Serialize+'a>(kind:u8,name:&str,n:usize,rows:impl Iterator<Item=&'a R>) {
    CALLS.set(CALLS.get()+1);
    OUTPUT.with_borrow_mut(|w| {
        let w=w.as_mut().unwrap();
        w.write_all(&[kind]).unwrap();field(w,name.as_bytes());
        w.write_all(&(n as u64).to_le_bytes()).unwrap();
        for row in rows {field(w,&bsatn::to_vec(row).unwrap());}
    });
}
""")
        # Untimed differential check; use dev to keep codegen for 49 extra
        # table-specific listeners out of the CPU comparisons.
        env = {**os.environ, "CARGO_PROFILE_DEV_DEBUG":"0",
               "CARGO_TARGET_DIR":os.environ.get("CARGO_TARGET_DIR",str(out/"target"))}
        subprocess.run(["cargo","build","--offline","--bin","sdk-live"],env=env,cwd=d,check=True)
        reply = subprocess.check_output(["taskset","-c","2",Path(env["CARGO_TARGET_DIR"])/"debug/sdk-live",
                                        wire,"all","dump",Path(temp)/v],text=True)
        stats.append(reply.strip())
    p = Path(temp)/"base"
    assert stats[0] == stats[1] and filecmp.cmp(p,Path(temp)/"candidate",shallow=False)
    with p.open("rb") as f:
        sha = hashlib.file_digest(f,"sha256").hexdigest()
    print(json.dumps({"check":"all snapshot and live callbacks + envelopes","result":stats[0],
                      "bytes":p.stat().st_size,"sha256":sha}))
