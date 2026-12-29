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
    let mut row=json!({"eligible_sources":eligible,"reader_calls":reader_calls,
                   "indexed":result.as_ref().ok()});
    if let Ok(query)=std::env::var("RAG_SYNTHETIC_SEARCH") { row["found"]=found(&query); }
    println!("\n{row}");
    std::io::stdout().flush().unwrap();
    match result {
        Ok(_) => std::process::exit(0),
        Err(error) => {eprintln!("{error}");std::process::exit(1);}
    }
}

/// The owner's meaning search over the synthetic recipient, as the search
/// tool filters it: this owner, this harness, these registered sessions.
fn found(query:&str)->Value {
    use herder::{domain::address::{InstanceRef,NodeRef},rag::{self,VectorIndex}};
    let harness=std::env::var("RAG_SYNTHETIC_HARNESS").unwrap();
    let source=std::env::var("RAG_SYNTHETIC_SOURCE").unwrap();
    let instance=InstanceRef{node:NodeRef(NODE.into()),instance_id:INSTANCE.into()};
    let owner=rag::scope::owner_scope(PRINCIPAL,&instance,owner_state::GENERATION,&harness);
    let must=vec![json!({"key":"owner_scope","match":{"value":owner}}),json!({"key":"harness","match":{"value":harness}}),
        json!({"key":"session_id","match":{"any":[source]}}),json!({"key":"embedding_model","match":{"value":MODEL}}),
        json!({"key":"embedding_dimensions","match":{"value":DIMENSIONS}})];
    let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let hits=runtime.block_on(VectorIndex::configured().unwrap().search(query,must,5)).unwrap();
    json!(hits.iter().map(|hit|json!({"session_id":hit.payload["session_id"],"text":hit.payload["text"]})).collect::<Vec<_>>())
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
                            if let Some(old)=points.insert(id.to_owned(),row.clone()) {
                                assert_ne!(old,*row,"unchanged point was rewritten");
                                assert_eq!(old["payload"]["message_id"],row["payload"]["message_id"]);
                                assert_eq!(old["payload"]["owner_scope"],row["payload"]["owner_scope"]);
                                assert_eq!(old["payload"]["source_scope"],row["payload"]["source_scope"]);
                            }
                            writes.fetch_add(1,Ordering::SeqCst);
                        }
                        json!({"status":"ok","result":{"status":"completed"}})
                    } else if line==format!("POST /collections/{COLLECTION}/points/search HTTP/1.1") {
                        let must=body["filter"]["must"].as_array().unwrap();
                        let hits:Vec<_>=points.values().filter(|row|must.iter().all(|r|{
                            let value=&row["payload"][r["key"].as_str().unwrap()];
                            match (&r["match"]["value"],r["match"]["any"].as_array()) {
                                (_,Some(any))=>any.contains(value),
                                (expected,None)=>expected==value,
                            }
                        })).map(|row|json!({"id":row["id"],"score":0.9,"payload":row["payload"]})).collect();
                        json!({"status":"ok","result":hits})
                    } else if line==format!("POST /collections/{COLLECTION}/points/delete?wait=true HTTP/1.1") {
                        assert!(body.get("filter").is_none(),"broad deletion forbidden");
                        for id in body["points"].as_array().unwrap() {
                            assert!(points.remove(id.as_str().unwrap()).is_some(),"unknown or duplicate deletion");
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
        self.run_source(f,&f.native_id,now_ms)
    }
    fn run_source(&self,f:&Fixture,native:&str,now_ms:i64)->Output{
        f.cli_for(&f.profile,&f.harness,native).env("RAG_SYNTHETIC_READER_COUNTS","1")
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
type Snapshot=(Vec<u8>,(u64,u64,i64,i64,i64,i64));
fn snapshot(path:&Path)->Snapshot{
    let m=fs::metadata(path).unwrap();
    (fs::read(path).unwrap(),(m.ino(),m.len(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec()))
}
fn checkpoint_snapshot(f:&Fixture)->Snapshot{snapshot(&checkpoint(f))}
fn now_ms()->i64{chrono::Utc::now().timestamp_millis()}

#[test]
fn only_a_changed_word_index_revision_reads_text_and_the_session_is_found(){
    for harness in ["codex","opencode"] {
        let f=Fixture::new(harness);
        let unchanged=Fixture::with_native(harness,true,"synthetic-other-session");
        let peers=Peers::start();
        let now=now_ms();
        // Two eligible sources, each with two genuine full reads: selection
        // plus mandatory pre-effect revalidation. No guard is silently disabled.
        for source in [&f,&unchanged]{expect(peers.run(source,now),1,2,1);}
        let baseline=peers.stats();
        assert_eq!((baseline.1,baseline.2),(2,2));
        let saved=checkpoint_snapshot(&f);
        let other_saved=checkpoint_snapshot(&unchanged);
        // A tick with nothing changed reads no text and calls nobody.
        for source in [&f,&unchanged]{expect(peers.run(source,now),0,0,0);}
        assert_eq!(peers.stats(),baseline);
        assert_eq!(checkpoint_snapshot(&f),saved);
        assert_eq!(checkpoint_snapshot(&unchanged),other_saved);

        // herder stores one more message: only that session is read again,
        // and only the new message goes to the model.
        f.set_messages(&[("m","user",TEXT),("m2","assistant","A new synthetic answer stored by the word index.")]);
        expect(peers.run(&f,now),1,2,1);
        expect(peers.run(&unchanged,now),0,0,0);
        assert_eq!(checkpoint_snapshot(&unchanged),other_saved);
        let after_append=peers.stats();
        assert_eq!((after_append.1,after_append.2),(3,3));
        let saved=checkpoint_snapshot(&f);
        expect(peers.run(&f,now),0,0,0);
        assert_eq!(peers.stats(),after_append);
        assert_eq!(checkpoint_snapshot(&f),saved);

        // A committed receipt lacking the current witness reads the text
        // once; unchanged points do not reopen model or recipient writes.
        let path=checkpoint(&f);
        let mut old:Value=serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert!(old.as_object_mut().unwrap().remove("source_fingerprint").is_some());
        fs::write(&path,old.to_string()).unwrap();
        expect(peers.run(&f,now),1,1,0);
        let upgraded=checkpoint_snapshot(&f);
        expect(peers.run(&f,now),0,0,0);
        assert_eq!(checkpoint_snapshot(&f),upgraded);
        assert_eq!(peers.stats().2,after_append.2);

        // The owner's meaning search finds the session by its text.
        let output=f.cli_for(&f.profile,&f.harness,&f.native_id).env("RAG_SYNTHETIC_READER_COUNTS","1")
            .env("RAG_SYNTHETIC_NOW_MS",now.to_string()).env("RAG_SYNTHETIC_SEARCH","synthetic answer")
            .env("AGENT_HERDER_QDRANT_URL",&peers.qurl).env("AGENT_HERDER_EMBEDDING_URL",&peers.eurl)
            .output().unwrap();
        assert!(output.status.success(),"{}",String::from_utf8_lossy(&output.stderr));
        let found=child_json(&output)["found"].clone();
        assert!(found.as_array().unwrap().iter().any(|hit|hit["session_id"]==NATIVE
            && hit["text"]=="A new synthetic answer stored by the word index."),"{found}");

        // Revoked registration: refused before any text is read.
        f.revoke_registration_proof();
        let before=peers.stats();
        let result=peers.run(&f,now);
        assert!(!result.status.success());
        assert_eq!(child_json(&result)["reader_calls"],0);
        assert_eq!(peers.stats().1,before.1);
        assert_eq!(checkpoint_snapshot(&f),upgraded);
        peers.finish();
    }
}
