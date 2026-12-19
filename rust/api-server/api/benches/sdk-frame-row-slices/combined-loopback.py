"""Compare real gzip-on native sockets and validate each successful capture record."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile

here = Path(__file__).resolve().parent
repo, out = map(Path,sys.argv[1:])
out = out.resolve()
subprocess.run([sys.executable,here/"combined-build.py","prepare",out,repo],check=True)
driver = out/"driver"
src = here.parent/"sdk-owned-initial"
client = (src/"lifecycle.rs").read_text().replace('.with_database_name("fixture")',
    '.with_database_name("fixture").with_bsatn_capture(std::path::Path::new('
    '&std::env::var("CAPTURE_DIR").unwrap()).join(if has_initial {"2"} else {"1"}), 65536)')
(driver/"lifecycle.rs").write_text(client)
js = (src/"lifecycle.js").read_text()
js = 'import {gzipSync} from "node:zlib";\n'+js.replace('let opened = 0;', '''
const expected=[null,[],[]];
function emit(ws,wire,decoded) {
  expected[ws.data.round].push({wire,decoded});
  ws.send(wire);
}
let opened = 0;''').replace(
    'ws.send(cat(byte(0), byte(0), Buffer.alloc(48), blob(Buffer.from("test"))));',
    'const msg=cat(byte(0), Buffer.alloc(48), blob(Buffer.from("test"))); emit(ws,cat(byte(0),msg),msg);')
old = 'const send = (tag, ...parts) => ws.send(cat(byte(0), byte(tag), ...parts));'
assert js.count(old)==1
js = js.replace(old,'''
const send = (tag,...parts) => {
  if (tag === 4) ws.send(Buffer.from([0,4,1])); // invalid plain envelope
  if (tag === 4 && ws.data.round === 1 || tag === 2) {
    const body=cat(byte(tag),...parts);
    emit(ws,cat(byte(0),body),body);
  } else {
    const pad=Buffer.alloc(tag === 6 ? 16384 : 1600);
    for (let i=0;i<pad.length;i++) pad[i]=((i%47)+(i%103))%31;
    const body=cat(byte(tag),...parts,pad), gz=gzipSync(body);
    assert.ok(gz.length+1<=4096);
    if (tag!==6) assert.equal(gz[10]&7,5);
    if (tag===4) {
      const bad=Buffer.from(gz); bad[bad.length-8]^=1;
      ws.send(cat(byte(2),bad)); ws.send(cat(byte(2),gz.subarray(0,-1)));
    }
    emit(ws,cat(byte(2),gz,Buffer.alloc(4)),body);
  }
};''')
js = js.replace("assert.equal(opened, 2);", """
  assert.equal(opened,2);
  for (const round of [1,2]) {
    const data=Buffer.from(await Bun.file(`${process.env.CAPTURE_DIR}/${round}`).arrayBuffer());
    assert.equal(data.subarray(0,8).toString(),"STDBCAP1");
    let pos=8;
    for (const {wire,decoded} of expected[round]) {
      assert.equal(data.readBigUInt64LE(pos+8),BigInt(wire.length));
      assert.equal(data.readBigUInt64LE(pos+16),BigInt(decoded.length));
      assert.equal(data[pos+24],wire[0]);
      assert.deepEqual(data.subarray(pos+25,pos+25+decoded.length),decoded);
      pos+=25+decoded.length;
    }
    assert.equal(pos,data.length);
  }""")
(driver/"loopback.js").write_text(js)
env = {**os.environ, "CARGO_TARGET_DIR":str(out/"target"), "CARGO_INCREMENTAL":"0","CARGO_PROFILE_DEV_DEBUG":"0"}
transcript = None
for v in ["base","candidate"]:
    if v=="candidate":
        subprocess.run(["git","apply",here/"combined.patch"],cwd=out/"sdk",check=True)
    for mode in ([""] if v=="base" else ["","retain-row-bytes","client-cache"]):
        flags=["--features","spacetimedb-sdk/"+mode] if mode else []
        subprocess.run(["cargo","build","--offline","--bin","lifecycle",*flags],env=env,cwd=driver,check=True)
        with tempfile.TemporaryDirectory(dir=out) as tmp:
            result=subprocess.check_output(["taskset","-c","2","bun",driver/"loopback.js",out/"target/debug/lifecycle"],
                                          text=True, env={**env,"CAPTURE_DIR":tmp})
        if transcript is None:
            transcript=result
        assert result==transcript and "delete-initial" in result
        print(v,mode or "cacheless","ordered transcript + mixed capture OK",flush=True)
