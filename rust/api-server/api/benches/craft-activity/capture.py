"""Capture the last 97 complete flushes of the single append-only writer."""
import itertools
import json
import subprocess
import sys

container, db, destination = sys.argv[1:4]
# Optional known last ID. Include its successor to detect a split transaction.
bound = int(sys.argv[4]) if len(sys.argv) > 4 else None
where = "" if bound is None else f" WHERE id <= {bound + 1}"
rows = subprocess.check_output([
    "docker", "exec", "-e", "PGOPTIONS=-c default_transaction_read_only=on",
    container, "psql", "-XqAt", "-v", "ON_ERROR_STOP=1", "-U", "postgres", "-d", db,
    "-c", f"""SELECT xmin::text, row_to_json(c) FROM public.craft_activity c
              {where} ORDER BY id DESC LIMIT 48502""",
], text=True).splitlines()
if bound is not None:
    successor = rows.pop(0).split("|", 1)
    xid, last = rows[0].split("|", 1)
    assert json.loads(successor[1])["id"] == bound + 1
    assert json.loads(last)["id"] == bound and xid != successor[0]
groups = [(xid, [json.loads(r.split("|", 1)[1]) for r in records][::-1])
          for xid, records in itertools.groupby(rows, lambda r: r.split("|", 1)[0])]
assert len(groups) > 97  # Only the oldest group can be partial in this snapshot.
assert len({x for x, _ in groups}) == len(groups)
batches = [batch for _, batch in groups[:97][::-1]]
assert all(1 <= len(batch) <= 500 for batch in batches)
with open(destination, "x") as f:
    json.dump(batches, f, separators=(",", ":"))
