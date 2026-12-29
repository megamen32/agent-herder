use super::*;

#[test]
fn growing_rollout_indexes_new_message_and_recovers_lost_ack_without_duplicate_write() {
    exercise_incremental(None);
}
#[test]
fn legacy_pending_zero_effect_recovers_exact_missing_points() {
    exercise_incremental(Some((0,false)));
}
#[test]
fn legacy_pending_partial_effect_recovers_only_missing_points() {
    exercise_incremental(Some((1,false)));
}
#[test]
fn legacy_completed_partial_effect_cannot_be_adopted() {
    exercise_incremental(Some((1,true)));
}
fn exercise_incremental(legacy_mode:Option<(usize,bool)>) {
    use std::{collections::BTreeMap, sync::{Arc, Mutex, atomic::{AtomicBool,AtomicUsize,Ordering}},thread::JoinHandle};
    let f=Fixture::new("codex");
    let qdrant=TcpListener::bind("127.0.0.1:0").unwrap();
    let embeddings=TcpListener::bind("127.0.0.1:0").unwrap();
    qdrant.set_nonblocking(true).unwrap();
    embeddings.set_nonblocking(true).unwrap();
    let qurl=format!("http://{}",qdrant.local_addr().unwrap());
    let eurl=format!("http://{}/v1/embeddings",embeddings.local_addr().unwrap());
    let done=Arc::new(AtomicBool::new(false));
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {fn drop(&mut self){self.0.store(true,Ordering::SeqCst);}}
    let _stop=Stop(done.clone());
    let store=Arc::new(Mutex::new(BTreeMap::<String,Value>::new()));
    let writes=Arc::new(AtomicUsize::new(0));
    let embedded=Arc::new(AtomicUsize::new(0));
    let lose=Arc::new(AtomicBool::new(false));
    let drop_before_effect=Arc::new(AtomicBool::new(false));
    let partial_effect_limit=Arc::new(AtomicUsize::new(usize::MAX));
    let qthread:JoinHandle<()> = {
        let (done,store,writes,lose,drop_before_effect,partial_effect_limit)=(done.clone(),store.clone(),writes.clone(),lose.clone(),drop_before_effect.clone(),partial_effect_limit.clone());
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let mut stream=match qdrant.accept(){
                    Ok((s,_))=>s,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(5));continue;}
                    Err(e)=>panic!("{e}"),
                };
                let (line,body)=request(&mut stream);
                if line==format!("GET /collections/{COLLECTION} HTTP/1.1") {
                    respond(&mut stream,"200 OK",json!({"status":"ok","result":{"config":{"params":{"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}}}}));
                } else if line==format!("POST /collections/{COLLECTION}/points/count HTTP/1.1") {
                    let must=body["filter"]["must"].as_array().unwrap();
                    assert!(must.iter().any(|v|v["key"]=="owner_scope"));
                    let count=store.lock().unwrap().values().filter(|r|must.iter().all(|m|r["payload"][m["key"].as_str().unwrap()]==m["match"]["value"])).count();
                    respond(&mut stream,"200 OK",json!({"status":"ok","result":{"count":count}}));
                } else if line==format!("POST /collections/{COLLECTION}/points?consistency=all HTTP/1.1") {
                    let data=store.lock().unwrap();
                    let found:Vec<_>=body["ids"].as_array().unwrap().iter().filter_map(|id|data.get(id.as_str().unwrap()).map(|r|json!({"id":r["id"],"payload":r["payload"]}))).collect();
                    respond(&mut stream,"200 OK",json!({"status":"ok","result":found}));
                } else if line==format!("PUT /collections/{COLLECTION}/points?wait=true HTTP/1.1") {
                    if drop_before_effect.swap(false,Ordering::SeqCst) {continue;}
                    let mut data=store.lock().unwrap();
                    let limit=partial_effect_limit.swap(usize::MAX,Ordering::SeqCst);
                    for row in body["points"].as_array().unwrap().iter().take(limit) {
                        assert!(data.insert(row["id"].as_str().unwrap().into(),row.clone()).is_none(),"duplicate write");
                        writes.fetch_add(1,Ordering::SeqCst);
                    }
                    if !lose.swap(false,Ordering::SeqCst) {
                        respond(&mut stream,"200 OK",json!({"status":"ok","result":{"status":"completed"}}));
                    }
                    // Dropping response after accept simulates provider-side
                    // effect with a lost ACK, not an injected fake success.
                } else {panic!("unexpected {line}");}
            }
        })
    };
    let ethread= {
        let (done,embedded)=(done.clone(),embedded.clone());
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let mut stream=match embeddings.accept(){
                    Ok((s,_))=>s,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(5));continue;}
                    Err(e)=>panic!("{e}"),
                };
                let (line,body)=request(&mut stream);
                assert_eq!(line,"POST /v1/embeddings HTTP/1.1");
                assert_eq!(body["model"],MODEL);
                assert_eq!(body["dimensions"],DIMENSIONS);
                let inputs=body["input"].as_array().unwrap();
                embedded.fetch_add(inputs.len(),Ordering::SeqCst);
                let data:Vec<_>=inputs.iter().enumerate().map(|(i,_)|json!({"index":i,"embedding":vec![0.25f32;DIMENSIONS]})).collect();
                respond(&mut stream,"200 OK",json!({"model":MODEL,"data":data}));
            }
        })
    };
    let run=||f.cli().env("AGENT_HERDER_QDRANT_URL",&qurl).env("AGENT_HERDER_EMBEDDING_URL",&eurl).output().unwrap();
    let indexed=|out:Output| {
        assert!(out.status.success(),"{}",String::from_utf8_lossy(&out.stderr));
        child_json(&out)["indexed"].as_u64().unwrap()
    };
    let append=|text:&str,ts:&str| {
        let mut file=OpenOptions::new().append(true).open(&f.source).unwrap();
        writeln!(file,"{}",json!({"type":"response_item","timestamp":ts,"payload":{"type":"message","role":"assistant","content":[{"text":text}]}})).unwrap();
    };
    if let Some((persisted,complete_marker))=legacy_mode {
        append("A second synthetic message for a legacy marker.","2026-01-01T00:01:00Z");
        partial_effect_limit.store(persisted,Ordering::SeqCst);
        lose.store(true,Ordering::SeqCst);
        assert_failure(run(),"upsert outcome unknown");
        assert_eq!(writes.load(Ordering::SeqCst),persisted);
        // Replace only our synthetic V2 pending fixture with the old format.
        // Old and new initial-round fingerprint algorithms are the same:
        // identical full point payload (before source_fingerprint), model/dim.
        let dir=f.profile.parent().unwrap().join("rag-qwen1024-v1.receipts");
        let checkpoint=fs::read_dir(&dir).unwrap().map(|e|e.unwrap().path())
            .find(|p|p.file_name().unwrap().to_string_lossy().ends_with(".v2.json")).unwrap();
        let state:Value=serde_json::from_slice(&fs::read(&checkpoint).unwrap()).unwrap();
        assert_eq!(state["pending"]["entries"].as_array().unwrap().len(),2);
        let fingerprint=state["pending"]["fingerprint"].as_str().unwrap();
        let key=checkpoint.file_name().unwrap().to_str().unwrap().strip_suffix(".v2.json").unwrap();
        let mut marker=format!("{}\n",json!({"state":"pending","source_fingerprint":fingerprint,"points":2}));
        if complete_marker {marker.push_str(&format!("{}\n",json!({"state":"completed","points":2})));}
        let legacy=dir.join(format!("{key}.jsonl"));
        private(&legacy,&marker);
        fs::remove_file(&checkpoint).unwrap();
        let existing=store.lock().unwrap().clone();
        if complete_marker {
            assert_failure(run(),"reconciliation required");
            assert_eq!(writes.load(Ordering::SeqCst),persisted);
            assert_eq!(embedded.load(Ordering::SeqCst),2);
            assert!(!checkpoint.exists(),"completed inconsistent claim was adopted");
        } else {
            assert_eq!(indexed(run()),(2-persisted) as u64);
            assert_eq!(indexed(run()),0);
            assert_eq!(writes.load(Ordering::SeqCst),2);
            assert_eq!(embedded.load(Ordering::SeqCst),4-persisted);
            let actual=store.lock().unwrap();
            assert_eq!(actual.len(),2);
            for (id,row) in existing {assert_eq!(actual.get(&id),Some(&row));}
            assert!(checkpoint.exists());
        }
        assert_eq!(fs::read_to_string(&legacy).unwrap(),marker);
        done.store(true,Ordering::SeqCst);
        qthread.join().unwrap();
        ethread.join().unwrap();
        return;
    }
    assert_eq!(indexed(run()),1);
    let initial=store.lock().unwrap().clone();
    assert_eq!(indexed(run()),0);
    assert_eq!(writes.load(Ordering::SeqCst),1);
    assert_eq!(embedded.load(Ordering::SeqCst),1);
    const GROWTH:&str="A newly appended synthetic message uniquely searchable.";
    append(GROWTH,"2026-01-01T00:01:00Z");
    assert_eq!(indexed(run()),1);
    {
        let data=store.lock().unwrap();
        assert_eq!(data.len(),2);
        for (id,row) in &initial {assert_eq!(data.get(id),Some(row));}
        assert!(data.values().any(|r|r["payload"]["text"]==GROWTH));
    }
    const LOST:&str="A third synthetic message written before a lost response.";
    append(LOST,"2026-01-01T00:02:00Z");
    lose.store(true,Ordering::SeqCst);
    assert_failure(run(),"upsert outcome unknown");
    assert_eq!(writes.load(Ordering::SeqCst),3);
    assert_eq!(indexed(run()),0); // recipient readback resolves pending
    assert_eq!(indexed(run()),0);
    assert_eq!(writes.load(Ordering::SeqCst),3);
    assert_eq!(embedded.load(Ordering::SeqCst),3);
    assert!(store.lock().unwrap().values().any(|r|r["payload"]["text"]==LOST));
    const MISSING:&str="A fourth synthetic message whose first PUT never took effect.";
    append(MISSING,"2026-01-01T00:03:00Z");
    drop_before_effect.store(true,Ordering::SeqCst);
    assert_failure(run(),"upsert outcome unknown");
    assert_eq!(writes.load(Ordering::SeqCst),3);
    assert_eq!(indexed(run()),1); // exact missing ID + count, not blind whole-session retry
    assert_eq!(indexed(run()),0);
    assert_eq!(writes.load(Ordering::SeqCst),4);
    assert_eq!(embedded.load(Ordering::SeqCst),5);
    assert!(store.lock().unwrap().values().any(|r|r["payload"]["text"]==MISSING));
    done.store(true,Ordering::SeqCst);
    qthread.join().unwrap();
    ethread.join().unwrap();
}
