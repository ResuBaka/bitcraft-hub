use spacetimedb_sdk::{ReplayDecoder, __codegen::__ws::v2::TableUpdateRows};
use std::time::Instant;
include!("helpers.rs");
include!("listeners.rs");
thread_local! {static LAST:Cell<Option<Instant>>=const{Cell::new(None)};}

fn initial<'a,const CHECK:bool,const TIME:bool,R:Serialize+'a>(
    kind:u8,table:&str,n:usize,rows:impl Iterator<Item=&'a R>) {
    CALLS.set(CALLS.get()+1);
    if TIME { LAST.set(Some(Instant::now())); }
    if CHECK {
        OUTPUT.with_borrow_mut(|w|{
            let w=w.as_mut().unwrap();
            w.write_all(&[kind]).unwrap(); field(w,table.as_bytes());
            w.write_all(&(n as u64).to_le_bytes()).unwrap();
            for row in rows {field(w,&bsatn::to_vec(row).unwrap());}
        });
    } else {black_box(rows);}
}
struct Pipe {
    decoder:ReplayDecoder,
    tx:UnboundedSender<ServerMessage>,
    rx:futures_channel::mpsc::UnboundedReceiver<ServerMessage>,
    gzip_hits:usize,
    aliased_frames:usize,
}
impl Pipe {
    fn new()->Self {
        let (tx,rx)=unbounded();
        Self{decoder:ReplayDecoder::default(),tx,rx,gzip_hits:0,aliased_frames:0}
    }
    fn enqueue<const AUDIT:bool>(&mut self,wire:&[u8]) {
        let owner=frame(black_box(wire),0);
        let m=self.decoder.decode::<AUDIT>(&owner,&self.tx,&mut self.gzip_hits);
        if AUDIT && wire[0]==0 && let ServerMessage::TransactionUpdate(tx)=&m {
            let span=owner.as_ptr_range();
            let aliases=|rows:&sdk::__ws::v2::BsatnRowList| rows.iter_slices()
                .any(|s| !s.is_empty() && span.contains(&s.as_ptr()));
            if tx.query_sets.iter().flat_map(|q|&q.tables).flat_map(|t|&t.rows).any(|r| match r {
                TableUpdateRows::EventTable(r)=>aliases(&r.events),
                TableUpdateRows::PersistentTable(r)=>aliases(&r.inserts)||aliases(&r.deletes),
            }) {self.aliased_frames+=1;}
        }
        self.tx.unbounded_send(m).unwrap();
    }
    fn pass<const DUMP:bool>(&mut self,c:&Ctx,frames:&[(u8,&[u8])],batch:usize) {
        for chunk in frames.chunks(batch){
            for &(_,f) in chunk {self.enqueue::<DUMP>(f);}
            for &(tag,_) in chunk {
                let m=self.rx.try_recv().unwrap();
                if DUMP {
                    OUTPUT.with_borrow_mut(|w|{
                        let w=w.as_mut().unwrap();
                        w.write_all(&[0,tag]).unwrap(); field(w,&bsatn::to_vec(&m).unwrap());
                    });
                }
                c.replay_full(m);
            }
        }
    }
}
fn main(){
    let argv:Vec<_>=env::args().collect();
    let bytes=fs::read(&argv[1]).unwrap();
    let mut src=&bytes[..]; let mut frames=Vec::new();
    while !src.is_empty() {
        let n=u64::from_le_bytes(src[1..9].try_into().unwrap()) as usize;
        let (f,next)=src[9..].split_at(n);
        if argv[2]=="all" || src[0]==4 && match argv[2].as_str(){
            "plain"=>f[0]==0,"gzip"=>f[0]==2,"tx"=>true,_=>panic!("unknown stream")
        } {frames.push((src[0],f));}
        src=next;
    }
    let mut pipe=Pipe::new();
    let batch=argv[4].parse().unwrap();
    match argv[3].as_str() {
        "dump"=>{
            OUTPUT.with_borrow_mut(|w|*w=Some(BufWriter::new(fs::File::create_new(&argv[5]).unwrap())));
            pipe.pass::<true>(&context::<true,false>(),&frames,batch);
            OUTPUT.with_borrow_mut(|w|w.as_mut().unwrap().flush().unwrap());
            println!("frames={} calls={} gzip_hits={} aliased_frames={}",frames.len(),CALLS.get(),pipe.gzip_hits,pipe.aliased_frames);
        }
        "cpu"=>{
            let c=context::<false,false>();
            pipe.pass::<false>(&c,&frames,batch);
            #[cfg(feature="alloc-count")]
            alloc::CALLS.set(0);
            let start=cpu_ns();
            for _ in 0..4 {pipe.pass::<false>(&c,&frames,batch);}
            let elapsed=cpu_ns()-start;
            #[cfg(feature="alloc-count")]
            println!("allocations={}",alloc::CALLS.get()/4);
            println!("frames={} ns_4passes={elapsed}",frames.len());
        }
        "latency"=>{
            let c=context::<false,true>();
            pipe.pass::<false>(&c,&frames,batch);
            let mut lag=Vec::with_capacity(frames.len());
            let mut service=Vec::with_capacity(frames.len());
            // Same clock origin for already-ready frames. Preserve queue guard:
            // here all 32 envelopes are enqueued before dispatching callbacks.
            for chunk in frames.chunks(32){
                let ready=Instant::now();
                let mut starts=[ready;32];
                for (i,&(_,f)) in chunk.iter().enumerate(){starts[i]=Instant::now();pipe.enqueue::<false>(f);}
                for &start in &starts[..chunk.len()]{
                    LAST.set(None); c.replay_full(pipe.rx.try_recv().unwrap());
                    if let Some(last)=LAST.get(){lag.push((last-ready).as_nanos()); service.push((last-start).as_nanos());}
                }
            }
            println!("observed={} burst_p99_ns={} frame_to_callback_p99_ns={}",lag.len(),p99(&mut lag),p99(&mut service));
        }
        _=>panic!("unknown mode")
    }
}
