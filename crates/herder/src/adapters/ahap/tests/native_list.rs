const SLOW_NATIVE_LIST: &str = r##"#!/usr/bin/python3
import json,os,sys
trace=os.environ['TRACE']
def record(s):
 with open(trace,'a') as f: f.write(s+'\n')
def reply(i,v): print(json.dumps({'jsonrpc':'2.0','id':i,'result':v}),flush=True)
pending=None
count=0
for line in sys.stdin:
 r=json.loads(line); m=r['method']; i=r['id']
 if m=='initialize':
  record('start '+str(os.getpid()))
  reply(i,{'harness':'opencode','name':'fixture','capabilities':{'concurrentReads':True,'methods':['init','listSessions','getSessionMessages']}})
 elif m=='init': reply(i,None)
 elif m=='listSessions':
  count+=1; record('list')
  if count==1: pending=i
  elif pending is None: reply(i,{'count':count,'pid':os.getpid()})
 elif m=='getSessionMessages':
  if pending is not None: reply(pending,{'late':True}); pending=None
  reply(i,{'count':count,'pid':os.getpid()})
"##;

/// The runner is past its first list, which may take longer.
fn listed_before(client: &AhapClient) {
    client.live().listed.store(true, std::sync::atomic::Ordering::Release);
}

#[test]
fn slow_native_list_releases_checkout_without_restarting_or_resending() {
    let (fixture, client) = fixture(SLOW_NATIVE_LIST, Duration::from_secs(12));
    listed_before(&client);
    let trace = fixture.0.join("trace");
    let started = fs::read_to_string(&trace).unwrap();
    let pid: u64 = started.lines().next().unwrap().strip_prefix("start ").unwrap().parse().unwrap();
    let client = std::sync::Arc::new(client);
    let first = {
        let client = client.clone();
        thread::spawn(move || client.call_bounded_listing(json!({})))
    };
    let marker_deadline = Instant::now() + Duration::from_secs(3);
    while !fs::read_to_string(&trace).unwrap().lines().any(|line| line == "list") {
        assert!(Instant::now() < marker_deadline, "native list never reached the fixture");
        thread::sleep(Duration::from_millis(2));
    }
    // The first observation is still unanswered. Neither a concurrent caller
    // nor one arriving after the deadline may submit another native inventory.
    let concurrent = client.call_bounded_listing(json!({}));
    let initial = first.join().unwrap();
    assert!(matches!(&initial, Err(AhapError::Read(ReadFailure::RpcTimeout))), "{initial:?}");
    assert!(matches!(&concurrent, Err(AhapError::Read(ReadFailure::QueueTimeout))), "{concurrent:?}");
    let after_timeout = client.call_bounded_listing(json!({}));
    assert!(matches!(&after_timeout, Err(AhapError::Read(ReadFailure::QueueTimeout))), "{after_timeout:?}");
    assert_eq!(fs::read_to_string(&trace).unwrap().lines().filter(|line| *line == "list").count(), 1);
    // This read releases the fixture's late list response first, then replies
    // under its own ID. No restart and no blocking checkout may have survived the deadline.
    let next = client.call("getSessionMessages", json!({"id":"fixture"})).unwrap();
    assert_eq!(next, json!({"count":1,"pid":pid}));
    let fresh = client.call_bounded_listing(json!({})).unwrap();
    assert_eq!(fresh, json!({"count":2,"pid":pid}));
    assert_eq!(fs::read_to_string(&trace).unwrap().lines().filter(|line| line.starts_with("start ")).count(), 1);
}

#[test]
fn public_native_list_wait_is_capped_below_the_configured_runner_timeout() {
    let (fixture, client) = fixture(SLOW_NATIVE_LIST, Duration::from_secs(12));
    listed_before(&client);
    let trace = fixture.0.join("trace");
    let started = Instant::now();
    let failure = client.call_bounded_listing(json!({}));
    assert!(matches!(&failure, Err(AhapError::Read(ReadFailure::RpcTimeout))), "{failure:?}");
    assert!(started.elapsed() < Duration::from_secs(8), "bounded list exceeded its three-second policy");
    assert_eq!(fs::read_to_string(&trace).unwrap().lines().filter(|line| *line == "list").count(), 1);
    assert!(client.call("getSessionMessages", json!({"id":"fixture"})).is_ok());
}

#[test]
fn healthy_public_lists_wait_for_the_first_then_get_their_own_result() {
    let (fixture, client) = fixture(SLOW_NATIVE_LIST, Duration::from_secs(12));
    let trace = fixture.0.join("trace");
    let client = std::sync::Arc::new(client);
    let first = {
        let client = client.clone();
        thread::spawn(move || client.call_bounded_listing(json!({})))
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    while !fs::read_to_string(&trace).unwrap().lines().any(|line| line == "list") {
        assert!(Instant::now() < deadline, "first list did not reach the fixture");
        thread::yield_now();
    }
    let (done, result) = std::sync::mpsc::sync_channel(1);
    let second = {
        let client = client.clone();
        thread::spawn(move || done.send(client.call_bounded_listing(json!({}))).unwrap())
    };
    while !second.is_finished() && client.live().side.in_flight() < 2 {
        assert!(Instant::now() < deadline, "second list never entered the side read");
        thread::yield_now();
    }
    // Withhold the first reply until the second is pending. An immediate
    // refusal is observably wrong, not a successful shared result.
    assert!(matches!(result.recv_timeout(Duration::from_millis(100)), Err(RecvTimeoutError::Timeout)));
    // The fixture releases the first list only after this independent history read.
    let history = client.call("getSessionMessages", json!({"id":"fixture"})).unwrap();
    assert_eq!(history["count"], 1);
    assert_eq!(first.join().unwrap().unwrap(), json!({"late":true}));
    assert_eq!(result.recv_timeout(Duration::from_secs(3)).unwrap().unwrap()["count"], 2);
    second.join().unwrap();
}

#[test]
fn public_list_that_never_replies_expires_at_runner_timeout() {
    let script = SLOW_NATIVE_LIST.replace("elif pending is None: reply(i,", "else: reply(i,");
    let (fixture, client) = fixture(&script, Duration::from_secs(4));
    let trace = fixture.0.join("trace");
    let first = client.call_bounded_listing(json!({}));
    assert!(matches!(&first, Err(AhapError::Read(ReadFailure::RpcTimeout))), "{first:?}");
    // No history call or late reply releases the old id. A new call waits for
    // its expiry, then reaches the same runner within its own public budget.
    let second = client.call_bounded_listing(json!({})).unwrap();
    assert_eq!(second["count"], 2);
    let log = fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|line| *line == "list").count(), 2);
    assert_eq!(log.lines().filter(|line| line.starts_with("start ")).count(), 1);
}

#[test]
fn each_runner_has_one_long_wait_for_its_first_list() {
    let script = SLOW_NATIVE_LIST.replace("if count==1: pending=i\n  elif pending is None: reply(i,", "reply(i,");
    let (_fixture, client) = fixture(&script, Duration::from_secs(12));
    let listed = || client.live().listed.load(std::sync::atomic::Ordering::Acquire);
    assert!(!listed(), "a new runner");
    let first = client.call_bounded_listing(json!({})).unwrap();
    assert!(listed());
    let pid = i32::try_from(first["pid"].as_i64().unwrap()).unwrap();
    unsafe { libc::kill(pid, libc::SIGKILL) };
    let deadline = Instant::now() + Duration::from_secs(3);
    while client.call("getSessionMessages", json!({"id":"fixture"})).map_or(true, |read| read["pid"] == first["pid"]) {
        assert!(Instant::now() < deadline, "no new runner");
        thread::yield_now();
    }
    assert!(!listed(), "the runner that came for a read has not listed yet");
}
