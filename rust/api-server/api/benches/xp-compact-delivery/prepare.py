"""Prepare a disposable replay build; never change the production listener/handler."""
from pathlib import Path
import shutil
import sys

here = Path(__file__).resolve().parent
src = here.parents[2]  # rust/api-server
out = Path(sys.argv[1]).resolve()
out.mkdir(parents=True, exist_ok=False)
for name in ("Cargo.toml", "Cargo.lock"):
    shutil.copy2(src / name, out / name)
for name in ("entity", "migration", "game_module", "game_global_module", "service", "src", ".cargo"):
    (out / name).symlink_to(src / name, target_is_directory=True)
(out / "api").mkdir()
shutil.copy2(src / "api/Cargo.toml", out / "api/Cargo.toml")
manifest = out / "api/Cargo.toml"
manifest.write_text(manifest.read_text().replace('[dev-dependencies]\n',
    '[dev-dependencies]\nmimalloc-safe = {version="0.1.67",features=["v3"]}\n'))
shutil.copytree(src / "api/src", out / "api/src")
(out / "api/benches").mkdir()
for b in here.parent.iterdir():
    if b.name != "xp-updates":
        (out / "api/benches" / b.name).symlink_to(b)
shutil.copytree(here.parent / "xp-updates", out / "api/benches/xp-updates")
replay = out / "api/benches/xp-updates/replay.rs"
text = replay.read_text()
text = text.replace('struct Operations {', 'struct Operations {\n    delivery_groups: Vec<usize>,')
text = text.replace('                for new in xp {', '                let start = ops.messages.len();\n                for new in xp {')
key = 'ops.messages.push((previous, new, position));\n                }'
assert text.count(key) == 1
replay.write_text(text.replace(key, key + '\n                let n = ops.messages.len() - start;\n                if n > 0 { ops.delivery_groups.push(n); }'))
with replay.open("a") as f:
    f.write('\n#[cfg(target_os = "linux")]\n#[path = "../xp-compact-delivery/delivery.rs"]\nmod delivery;\n')

# Instantiate the actual update callback body with borrowed rows at its entry.
# Only the SDK context (here an Event::Transaction) and the payload projection
# are supplied by the fixture. Metrics and the send path are production code.
w = out / "api/src/websocket/mod.rs"
s = w.read_text()
body = s.split('move |ctx: &EventContext, old: &$state_type, new: &$state_type| {', 1)[1].split('\n            },', 1)[0]
assert body.count('ListenerRow::') == 2 and body.count('send_metrics.send(') == 1
body = body.replace('&ctx.event', '&spacetimedb_sdk::Event::Transaction').replace('$database_region', '14')
body = body.replace('send_metrics.send(', 'let (old,new) = project(old,new);\n                send_metrics.send(')
body = body.replace('old: ListenerRow::old(old),','old,').replace('new: ListenerRow::live(new),','new,')
w.write_text(s + '''
#[cfg(test)]
pub(crate) fn bench_xp_callback<T>(
    temp_tx: worker_channel::UnboundedSender<SpacetimeUpdateMessages<T>>,
    project: impl Fn(&ExperienceState, &ExperienceState) -> (T,T),
) -> impl Fn(&ExperienceState, &ExperienceState) {
    let event_metrics = ListenerMetrics::new("experience_state", "idc-14".into(), "update");
    let send_metrics = WorkerSendMetrics::new("experience_state");
    move |old,new| {''' + body + '\n    }\n}\n')

# Specialize exactly the existing single-skill path. Baseline and fallback call
# the original methods. Extract bodies rather than maintain a second hand-written
# version of the board/history/notification code in the benchmark.
p = out / "api/src/leaderboard/bitcraft.rs"
s = p.read_text()
v = s[s.index('fn visit_changed_skills('):s.index('    // Reorder, add/remove')]
v = v.replace('fn visit_changed_skills(', 'fn bench_visit_single(').replace('    old: &[ExperienceStack],','    old_value: &ExperienceStack,').replace('    change: StackChange,','    i: usize,')
v = v.replace('    if let StackChange::Single(i) = change {','    {').replace('&old[i]', 'old_value') + '}\n'
method = s[s.index('    async fn handle_update('):s.index('    async fn handle_remove(', s.index('    async fn handle_update('))]
method = method[method.index('        let id = new.entity_id as i64;'):]
needle = 'visit_changed_skills(\n            &old.experience_stacks,\n            &new.experience_stacks,\n            change,'
assert method.count(needle) == 1
method = method.replace(needle,'bench_visit_single(\n            &old_value,\n            &new.experience_stacks,\n            i,')
p.write_text(s + '\n#[cfg(test)]\n' + v + '''
#[cfg(test)]
impl ExperienceStateWorker {
    async fn bench_handle_single(&mut self, new: ExperienceState, database_name: Region, i: usize, quantity: i32) {
        let old_value = ExperienceStack { skill_id: new.experience_stacks[i].skill_id, quantity };
''' + method + '}\n')
