use super::*;

#[test]
fn actual_sqlite_reader_reconciles_growth_edit_delete_and_lost_ack_by_exact_message_id() {
    use std::{collections::BTreeMap, sync::{Arc, Mutex, atomic::{AtomicBool,AtomicUsize,Ordering}},thread::JoinHandle};
    let f=Fixture::new("opencode");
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
    let deletes=Arc::new(AtomicUsize::new(0));
    let lose_delete=Arc::new(AtomicBool::new(false));
    let embedded=Arc::new(AtomicUsize::new(0));
    let requests=Arc::new(AtomicUsize::new(0));
    let lose=Arc::new(AtomicBool::new(false));
    let drop_before_effect=Arc::new(AtomicBool::new(false));
    let drop_at=Arc::new(AtomicUsize::new(usize::MAX));
    let delayed=Arc::new(Mutex::new(None::<Value>));
    let qthread:JoinHandle<()> = {
        let (done,store,writes,lose,drop_before_effect,deletes,lose_delete,drop_at,delayed)=(done.clone(),store.clone(),writes.clone(),lose.clone(),drop_before_effect.clone(),deletes.clone(),lose_delete.clone(),drop_at.clone(),delayed.clone());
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
                    if drop_before_effect.swap(false,Ordering::SeqCst) || drop_at.compare_exchange(writes.load(Ordering::SeqCst),usize::MAX,Ordering::SeqCst,Ordering::SeqCst).is_ok() {
                        *delayed.lock().unwrap()=Some(body.clone());
                        continue;
                    }
                    let mut data=store.lock().unwrap();
                    for row in body["points"].as_array().unwrap() {
                        if let Some(old)=data.insert(row["id"].as_str().unwrap().into(),row.clone()) {
                            assert_ne!(old,row.clone(),"duplicate write of unchanged point");
                            assert_eq!(old["payload"]["message_id"],row["payload"]["message_id"],"replacement crossed message identity");
                            assert_eq!(old["payload"]["owner_scope"],row["payload"]["owner_scope"]);
                        }
                        writes.fetch_add(1,Ordering::SeqCst);
                    }
                    if !lose.swap(false,Ordering::SeqCst) {
                        respond(&mut stream,"200 OK",json!({"status":"ok","result":{"status":"completed"}}));
                    }
                    // Dropping response after accept simulates provider-side
                    // effect with a lost ACK, not an injected fake success.
                } else if line==format!("POST /collections/{COLLECTION}/points/delete?wait=true HTTP/1.1") {
                    assert!(body.get("filter").is_none(),"broad deletion forbidden");
                    let mut data=store.lock().unwrap();
                    for id in body["points"].as_array().unwrap() {
                        assert_ne!(id,"foreign-point");
                        assert!(data.remove(id.as_str().unwrap()).is_some(),"duplicate deletion");
                        deletes.fetch_add(1,Ordering::SeqCst);
                    }
                    if !lose_delete.swap(false,Ordering::SeqCst) {
                        respond(&mut stream,"200 OK",json!({"status":"ok","result":{"status":"completed"}}));
                    }
                } else {panic!("unexpected {line}");}
            }
        })
    };
    let ethread= {
        let (done,embedded,requests)=(done.clone(),embedded.clone(),requests.clone());
        thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                let mut stream=match embeddings.accept(){
                    Ok((s,_))=>s,
                    Err(e) if e.kind()==std::io::ErrorKind::WouldBlock=>{thread::sleep(Duration::from_millis(5));continue;}
                    Err(e)=>panic!("{e}"),
                };
                let (line,body)=request(&mut stream);
                assert_eq!(line,"POST /v1/embeddings HTTP/1.1");
                requests.fetch_add(1,Ordering::SeqCst);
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
    assert_eq!(indexed(run()),1);
    let (initial_id,initial)={
        let data=store.lock().unwrap();
        let (id,row)=data.iter().next().unwrap();
        (id.clone(),row.clone())
    };
    let mut foreign=initial.clone();
    foreign["id"]=json!("foreign-point");
    foreign["payload"]["owner_scope"]=json!("foreign-owner");
    foreign["payload"]["source_scope"]=json!("foreign-source");
    store.lock().unwrap().insert("foreign-point".into(),foreign.clone());
    // Actual second child, not a pure planner: no model request or persisted
    // application write. Exclude access time (the expected read-only effect).
    let dir=f.profile.parent().unwrap().join("rag-qwen1024-v1.checkpoints");
    let disk=|| {
        let stamp=|m:fs::Metadata|(m.dev(),m.ino(),m.len(),m.mtime(),m.mtime_nsec(),m.ctime(),m.ctime_nsec());
        let mut entries:Vec<_>=fs::read_dir(&dir).unwrap().map(|e| {
            let e=e.unwrap();
            (e.file_name(),stamp(e.metadata().unwrap()),fs::read(e.path()).unwrap())
        }).collect();
        entries.sort();
        assert_eq!(entries.len(),2); // checkpoint plus its durable lock
        (stamp(fs::metadata(&dir).unwrap()),entries)
    };
    let before_disk=disk();
    let before_requests=requests.load(Ordering::SeqCst);
    assert_eq!(indexed(run()),0);
    assert_eq!(requests.load(Ordering::SeqCst)-before_requests,0);
    assert_eq!(disk(),before_disk);
    assert_eq!(writes.load(Ordering::SeqCst),1);
    assert_eq!(deletes.load(Ordering::SeqCst),0);
    let db=rusqlite::Connection::open(&f.source).unwrap();
    let insert=|i:i32,role:&str,text:&str| {
        let msg=format!("m{i}");
        db.execute("INSERT INTO message VALUES(?1,?2,?3,?4,?4)",rusqlite::params![msg,NATIVE,json!({"role":role}).to_string(),i]).unwrap();
        db.execute("INSERT INTO part VALUES(?1,?2,?3,?4,?5)",rusqlite::params![format!("p{i}"),NATIVE,msg,json!({"type":"text","text":text}).to_string(),i]).unwrap();
    };
    let edit=|part:&str,text:&str| db.execute("UPDATE part SET data=?1 WHERE id=?2",rusqlite::params![json!({"type":"text","text":text}).to_string(),part]).unwrap();
    const GROWTH:&str="New synthetic message added by the genuine SQLite reader.";
    insert(2,"assistant",GROWTH);
    assert_eq!(indexed(run()),1);
    assert_eq!(indexed(run()),0);
    let growth_id={
        let data=store.lock().unwrap();
        assert_eq!(data.get(&initial_id),Some(&initial));
        data.iter().find(|(_,v)|v["payload"]["message_id"]=="m2").unwrap().0.clone()
    };
    const EDIT:&str="Edited synthetic original text now replaces the same point.";
    edit("p",EDIT);
    assert_eq!(indexed(run()),1);
    assert_eq!(indexed(run()),0);
    {
        let data=store.lock().unwrap();
        assert_eq!(data[&initial_id]["payload"]["text"],EDIT);
        assert_eq!(data[&growth_id]["payload"]["text"],GROWTH);
        assert_eq!(data["foreign-point"],foreign);
    }
    db.execute("DELETE FROM part WHERE id='p2'",[]).unwrap();
    db.execute("DELETE FROM message WHERE id='m2'",[]).unwrap();
    assert_eq!(indexed(run()),1);
    assert_eq!(indexed(run()),0);
    assert!(!store.lock().unwrap().contains_key(&growth_id));
    assert_eq!(deletes.load(Ordering::SeqCst),1);
    // Recipient applies exact deletion then drops ACK. Fresh complete empty
    // SQLite snapshot and exact absence resolve the pending state.
    db.execute("DELETE FROM part WHERE id='p'",[]).unwrap();
    db.execute("DELETE FROM message WHERE id='m'",[]).unwrap();
    lose_delete.store(true,Ordering::SeqCst);
    assert_failure(run(),"delete outcome unknown");
    assert_eq!(indexed(run()),0);
    assert_eq!(indexed(run()),0);
    assert_eq!(deletes.load(Ordering::SeqCst),2);
    assert_eq!(store.lock().unwrap().len(),1);
    assert_eq!(store.lock().unwrap()["foreign-point"],foreign);
    // Missing effect and lost upsert ACK: exact absence permits only the
    // same point ID on retry, never another full source write.
    insert(3,"user","Synthetic missing point retry witness.");
    drop_before_effect.store(true,Ordering::SeqCst);
    assert_failure(run(),"upsert outcome unknown");
    assert_eq!(indexed(run()),1);
    assert_eq!(writes.load(Ordering::SeqCst),4);
    assert_eq!(embedded.load(Ordering::SeqCst),5);

    // First 16-point batch is acknowledged; the next batch is unresolved.
    // An unrelated newer edit must not make the old pending batch unrecoverable.
    for i in 4..=20 {insert(i,"user",&format!("Synthetic native growth message {i} with enough text."));}
    drop_at.store(20,Ordering::SeqCst);
    assert_failure(run(),"upsert outcome unknown");
    assert_eq!(writes.load(Ordering::SeqCst),20);
    assert_eq!(delayed.lock().unwrap().as_ref().unwrap()["points"].as_array().unwrap().len(),1);
    edit("p3","Unrelated native message now edited while last growth batch is pending.");
    assert_eq!(indexed(run()),1); // finish only the old missing batch
    assert_eq!(indexed(run()),1); // now apply the unrelated edit
    assert_eq!(indexed(run()),0);

    // A newer edit to an affected ID cannot overwrite an indeterminate old
    // request. If that old request later becomes visible, the next round resolves
    // its exact receipt and replaces the same ID with current source text.
    drop_before_effect.store(true,Ordering::SeqCst);
    edit("p20","Synthetic prior revision whose upsert response was lost.");
    assert_failure(run(),"upsert outcome unknown");
    edit("p20","Latest synthetic revision after the previous outcome became unknown.");
    let before=store.lock().unwrap().clone();
    let embeds=embedded.load(Ordering::SeqCst);
    assert_failure(run(),"reconciliation required");
    assert_eq!(*store.lock().unwrap(),before);
    assert_eq!(embedded.load(Ordering::SeqCst),embeds);
    let late=delayed.lock().unwrap().take().unwrap()["points"][0].clone();
    let late_id=late["id"].as_str().unwrap().to_owned();
    store.lock().unwrap().insert(late_id.clone(),late);
    assert_eq!(indexed(run()),1);
    assert_eq!(store.lock().unwrap()[&late_id]["payload"]["text"],"Latest synthetic revision after the previous outcome became unknown.");
    assert_eq!(indexed(run()),0);

    // No checkpoint cannot adopt any existing source point even if the
    // recipient's hash matches the current source.
    let checkpoint=fs::read_dir(&dir).unwrap().map(|e|e.unwrap().path()).find(|p|p.file_name().unwrap().to_string_lossy().ends_with(".checkpoint.json")).unwrap();
    fs::remove_file(checkpoint).unwrap(); // synthetic fixture only
    let before=store.lock().unwrap().clone();
    assert_failure(run(),"reconciliation required");
    assert_eq!(*store.lock().unwrap(),before);
    done.store(true,Ordering::SeqCst);
    qthread.join().unwrap();
    ethread.join().unwrap();
}
