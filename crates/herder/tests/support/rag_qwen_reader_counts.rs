//! Actual reader-admission regression with injected time and synthetic peers.
use super::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}},
    thread::JoinHandle,
};

/// The production path invokes on_read immediately before each genuine
/// source read, including its mandatory pre-effect revalidation.
pub(super) fn child() -> ! {
    use herder::rag::{VectorIndex, background::{Budget, Limiter}, indexing, scope::IndexScope};
    let mut reader_calls=0usize;
    let mut eligible=0usize;
    let result=(|| -> Result<usize,Box<dyn std::error::Error + Send + Sync>> {
        let home=PathBuf::from(std::env::var_os("HOME").ok_or("missing fixture HOME")?);
        let profile=PathBuf::from(std::env::var_os("RAG_SYNTHETIC_OWNER_PROFILE").ok_or("missing fixture owner")?);
        let harness=std::env::var("RAG_SYNTHETIC_HARNESS")?;
        let source_id=std::env::var("RAG_SYNTHETIC_SOURCE")?;
        let now_ms:i64=std::env::var("RAG_SYNTHETIC_NOW_MS")?.parse()?;
        if profile.parent()!=Some(home.as_path())
            || !home.file_name().and_then(|n|n.to_str()).is_some_and(|n|n.starts_with("rag-synthetic-"))
        {return Err("synthetic fixture only".into());}
        let permit=IndexScope::for_owner_profile(profile)?.authorize(&harness,&source_id)?;
        let mut on_read=||{reader_calls+=1;};
        let Some(prepared)=indexing::prepare_source(permit,now_ms,&mut on_read)? else {return Ok(0);};
        eligible=1;
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let count=runtime.block_on(async {
            let mut limit=Limiter::new(Budget::configured().ok_or("indexing budget unavailable")?);
            VectorIndex::configured().ok_or("embedding settings unavailable")?
                .index_prepared_with_budget(prepared,&mut limit,&mut on_read).await
        })?;
        Ok(count)
    })();
    let row=json!({"eligible_sources":eligible,"reader_calls":reader_calls,
                   "indexed":result.as_ref().ok()});
    println!("\n{row}");
    std::io::stdout().flush().unwrap();
    match result {
        Ok(_) => std::process::exit(0),
        Err(error) => {eprintln!("{error}");std::process::exit(1);}
    }
}

struct Peers {
    qurl:String,
    eurl:String,
    stop:Arc<AtomicBool>,
    qthread:Option<JoinHandle<()>>,
    ethread:Option<JoinHandle<()>>,
    requests:Arc<AtomicUsize>,
    embeds:Arc<AtomicUsize>,
    writes:Arc<AtomicUsize>,
}

impl Peers {
    fn start()->Self {
        let qdrant=TcpListener::bind("127.0.0.1:0").unwrap();
        let embeddings=TcpListener::bind("127.0.0.1:0").unwrap();
        qdrant.set_nonblocking(true).unwrap();
        embeddings.set_nonblocking(true).unwrap();
        let qurl=format!("http://{}",qdrant.local_addr().unwrap());
        let eurl=format!("http://{}/v1/embeddings",embeddings.local_addr().unwrap());
        let stop=Arc::new(AtomicBool::new(false));
        let requests=Arc::new(AtomicUsize::new(0));
        let embeds=Arc::new(AtomicUsize::new(0));
        let writes=Arc::new(AtomicUsize::new(0));
        let qthread={
            let (stop,requests,writes)=(stop.clone(),requests.clone(),writes.clone());
            thread::spawn(move||{
                let mut points=BTreeMap::<String,Value>::new();
                while !stop.load(Ordering::SeqCst) {
                    let Some(mut stream)=next(&qdrant) else {continue;};
                    requests.fetch_add(1,Ordering::SeqCst);
                    let (line,body)=request(&mut stream);
                    let reply=if line==format!("GET /collections/{COLLECTION} HTTP/1.1") {
                        json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}}}})
                    } else if line==format!("POST /collections/{COLLECTION}/points?consistency=all HTTP/1.1") {
                        let found:Vec<_>=body["ids"].as_array().unwrap().iter().filter_map(|id|
                            points.get(id.as_str().unwrap()).map(|row|json!({"id":row["id"],"payload":row["payload"]}))).collect();
                        json!({"status":"ok","result":found})
                    } else if line==format!("POST /collections/{COLLECTION}/points/count HTTP/1.1") {
                        let must=body["filter"]["must"].as_array().unwrap();
                        assert!(must.iter().any(|r|r["key"]=="owner_scope"));
                        let count=points.values().filter(|row|
                            must.iter().all(|r|row["payload"][r["key"].as_str().unwrap()]==r["match"]["value"])).count();
                        json!({"status":"ok","result":{"count":count}})
                    } else if line==format!("PUT /collections/{COLLECTION}/points?wait=true HTTP/1.1") {
                        for row in body["points"].as_array().unwrap(){
                            let id=row["id"].as_str().unwrap();
                            assert!(points.insert(id.to_owned(),row.clone()).is_none(),"unchanged point was rewritten");
                            writes.fetch_add(1,Ordering::SeqCst);
                        }
                        json!({"status":"ok","result":{"status":"completed"}})
                    } else {panic!("unexpected synthetic Qdrant request: {line}");};
                    respond(&mut stream,"200 OK",reply);
                }
            })
        };
        let ethread={
            let (stop,requests,embeds)=(stop.clone(),requests.clone(),embeds.clone());
            thread::spawn(move||{
                while !stop.load(Ordering::SeqCst) {
                    let Some(mut stream)=next(&embeddings) else {continue;};
                    requests.fetch_add(1,Ordering::SeqCst);
                    let (line,body)=request(&mut stream);
                    assert_eq!(line,"POST /v1/embeddings HTTP/1.1");
                    assert_eq!(body["model"],MODEL);
                    assert_eq!(body["dimensions"],DIMENSIONS);
                    let inputs=body["input"].as_array().unwrap();
                    embeds.fetch_add(inputs.len(),Ordering::SeqCst);
                    let rows:Vec<_>=inputs.iter().enumerate().map(|(i,_)|json!({"index":i,"embedding":vec![0.25f32;DIMENSIONS]})).collect();
                    respond(&mut stream,"200 OK",json!({"model":MODEL,"data":rows}));
                }
            })
        };
        Self{qurl,eurl,stop,qthread:Some(qthread),ethread:Some(ethread),requests,embeds,writes}
    }
    fn stats(&self)->(usize,usize,usize){
        (self.requests.load(Ordering::SeqCst),self.embeds.load(Ordering::SeqCst),self.writes.load(Ordering::SeqCst))
    }
    fn run(&self,f:&Fixture,now_ms:i64)->Output{
        f.cli().env("RAG_SYNTHETIC_READER_COUNTS","1")
            .env("RAG_SYNTHETIC_NOW_MS",now_ms.to_string())
            .env("AGENT_HERDER_QDRANT_URL",&self.qurl)
            .env("AGENT_HERDER_EMBEDDING_URL",&self.eurl)
            .output().unwrap()
    }
    fn finish(mut self){
        self.stop.store(true,Ordering::SeqCst);
        self.qthread.take().unwrap().join().unwrap();
        self.ethread.take().unwrap().join().unwrap();
    }
}
impl Drop for Peers{fn drop(&mut self){self.stop.store(true,Ordering::SeqCst);}}

fn next(listener:&TcpListener)->Option<TcpStream>{
    match listener.accept(){
        Ok((stream,_))=>Some(stream),
        Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{
            thread::sleep(Duration::from_millis(5));None
        }
        Err(e)=>panic!("{e}"),
    }
}
fn expect(output:Output,eligible:u64,reads:u64,indexed:u64){
    assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
    assert_eq!(child_json(&output),json!({"eligible_sources":eligible,"reader_calls":reads,"indexed":indexed}));
}
fn checkpoint(f:&Fixture)->PathBuf{
    let dir=f.home.join("rag-qwen1024-v1.checkpoints");
    fs::read_dir(dir).unwrap().map(|entry|entry.unwrap().path())
        .find(|p|p.file_name().unwrap().to_string_lossy().ends_with(".checkpoint.json")).unwrap()
}
fn checkpoint_snapshot(f:&Fixture)->(Vec<u8>,(u64,u64,i64,i64,i64,i64)){
    let path=checkpoint(f);let m=fs::metadata(&path).unwrap();
    (fs::read(path).unwrap(),(m.ino(),m.len(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec()))
}
fn now_ms()->i64{chrono::Utc::now().timestamp_millis()}
const SETTLED_MS:i64=600_001;

#[test]
fn codex_outer_reader_counts_first_unchanged_hot_append_and_old_checkpoint(){
    let f=Fixture::new("codex");
    let unchanged=Fixture::with_native("codex",true,"synthetic-other-rollout");
    let peers=Peers::start();
    let first=now_ms()+SETTLED_MS;
    // Two eligible sources, each with two genuine full reads: selection
    // plus mandatory pre-effect revalidation. No guard is silently disabled.
    for source in [&f,&unchanged]{expect(peers.run(source,first),1,2,1);}
    let baseline=peers.stats();
    assert_eq!((baseline.1,baseline.2),(2,2));
    let saved=checkpoint_snapshot(&f);
    let other_saved=checkpoint_snapshot(&unchanged);
    for source in [&f,&unchanged]{expect(peers.run(source,first),0,0,0);}
    assert_eq!(peers.stats(),baseline);
    assert_eq!(checkpoint_snapshot(&f),saved);
    assert_eq!(checkpoint_snapshot(&unchanged),other_saved);

    let row=json!({"type":"response_item","timestamp":"2026-01-01T00:01:00Z",
        "payload":{"type":"message","id":"m2","role":"assistant",
                   "content":[{"text":"A new synthetic message appended to the real Codex rollout."}]}});
    writeln!(OpenOptions::new().append(true).open(&f.source).unwrap(),"{row}").unwrap();
    let hot=now_ms();
    for source in [&f,&unchanged]{expect(peers.run(source,hot),0,0,0);}
    assert_eq!(peers.stats(),baseline);
    assert_eq!(checkpoint_snapshot(&f),saved);
    expect(peers.run(&f,hot+SETTLED_MS),1,2,1);
    expect(peers.run(&unchanged,hot+SETTLED_MS),0,0,0);
    assert_eq!(checkpoint_snapshot(&unchanged),other_saved);
    let after_append=peers.stats();
    assert_eq!((after_append.1,after_append.2),(3,3));
    let saved=checkpoint_snapshot(&f);
    expect(peers.run(&f,hot+SETTLED_MS),0,0,0);
    assert_eq!(peers.stats(),after_append);
    assert_eq!(checkpoint_snapshot(&f),saved);

    // An actual committed receipt lacking the new metadata fingerprint must
    // read the source once; unchanged points do not reopen model or recipient.
    let path=checkpoint(&f);
    let mut old:Value=serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert!(old.as_object_mut().unwrap().remove("source_fingerprint").is_some());
    fs::write(&path,old.to_string()).unwrap();
    expect(peers.run(&f,hot+SETTLED_MS),1,1,0);
    assert_eq!(peers.stats(),after_append);
    let upgraded=checkpoint_snapshot(&f);
    expect(peers.run(&f,hot+SETTLED_MS),0,0,0);
    assert_eq!(checkpoint_snapshot(&f),upgraded);
    assert_eq!(peers.stats(),after_append);

    // Exact native metadata is malformed: no body reads, model or writes.
    let meta=rusqlite::Connection::open(f.home.join("state_5.sqlite")).unwrap();
    meta.execute("UPDATE threads SET rollout_path=NULL WHERE id=?1",[NATIVE]).unwrap();
    let result=peers.run(&f,now_ms()+SETTLED_MS);
    assert!(!result.status.success());
    assert_eq!(child_json(&result)["reader_calls"],0);
    assert_eq!(child_json(&result)["eligible_sources"],0);
    assert_eq!(peers.stats(),after_append);
    assert_eq!(checkpoint_snapshot(&f),upgraded);
    peers.finish();
}
