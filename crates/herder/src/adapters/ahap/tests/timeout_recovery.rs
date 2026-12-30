use super::*;
use super::super::decide::should_restart;

#[test]
fn closed_transport_only_restarts_for_safe_reads() {
    for (closed, reaped, method, expected) in [
        (true, false, "listSessions", true),
        (true, false, "getSessionMessages", true),
        (false, false, "listSessions", false),
        (false, true, "listSessions", true),
        (false, true, "getSessionMessages", true),
        (false, true, "getSession", true),
        (true, false, "getRawTranscript", true),
        (false, true, "a method nobody declared", false),
        (true, false, "sendMessage", false),
        (false, true, "sendMessage", false),
        (false, true, "createSession", false),
        (false, true, "init", false),
    ] {
        assert_eq!(should_restart(closed, reaped, method), expected, "{method}");
    }
}

#[test]
fn history_distinguishes_queue_and_rpc_timeouts() {
    let script = SCRIPT.replace("else:v=[]", "else:time.sleep(2);v=[]");
    let (_f, mut client) = fixture(&script, Duration::from_secs(2));
    client.timeout = Duration::from_millis(100);
    let lease = client
        .checkout(Instant::now() + Duration::from_secs(1))
        .unwrap();
    let read = || {
        client
            .call("getSessionMessages", json!({"id":"ses"}))
            .unwrap_err()
    };
    assert!(matches!(read(), AhapError::Read(ReadFailure::QueueTimeout)));
    drop(lease);
    assert!(matches!(read(), AhapError::Read(ReadFailure::RpcTimeout)));
}

#[test]
fn timeout_never_replays_a_possibly_sent_mutation() {
    let (f, mut c) = fixture(SCRIPT, Duration::from_secs(2));
    c.timeout = Duration::from_millis(100);
    assert!(matches!(
        c.call("sendMessage", json!({"id":"ses","options":{"message":"x"}})),
        Err(AhapError::OutcomeUnknown)
    ));
    assert!(matches!(
        c.call("sendMessage", json!({})),
        Err(AhapError::Unavailable)
    ));
    c.timeout = Duration::from_secs(2);
    assert_eq!(
        c.call("getSessionMessages", json!({"id":"ses"})).unwrap(),
        json!([])
    );
    drop(c);
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "sendMessage").count(), 1);
}

/// Live 25.12 17:26: a background read of an old chat hung until its deadline, herder ended the runner, and
/// the sends that waited behind the read were refused with "runner unavailable" although nothing was sent.
#[test]
fn a_send_waiting_behind_a_read_that_times_out_goes_to_a_new_runner_once() {
    let script = SCRIPT
        .replace("else:v=[]", "else:sys.stdin.readline();v=[]")
        .replace("elif m=='sendMessage':time.sleep(1);", "elif m=='sendMessage':");
    let (f, mut client) = fixture(&script, Duration::from_secs(5));
    client.timeout = Duration::from_millis(300);
    let read = client.call("getSessionMessages", json!({"id":"old"}));
    assert!(matches!(read, Err(AhapError::Read(ReadFailure::RpcTimeout))));
    client.timeout = Duration::from_secs(5);
    let sent = client.call("sendMessage", json!({"id":"ses","options":{"message":"x"}}));
    assert_eq!(sent.unwrap()["nativeInputMessageId"], "msg");
    drop(client);
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert_eq!(
        trace.lines().collect::<Vec<_>>(),
        ["initialize", "init", "getSessionMessages", "initialize", "init", "sendMessage"]
    );
}

/// Live 25.12 23:18: a search read the raw text of a long chat until its deadline, herder ended the runner, and for
/// minutes every status of that instance was refused, because neither method counted as a read.
#[test]
fn any_read_starts_a_new_runner_after_any_read_that_timed_out() {
    let script = SCRIPT
        .replace("'getSessionMessages'", "'getSessionMessages','getSession','getRawTranscript'")
        .replace("elif m=='createSession'", "elif m=='getRawTranscript':sys.stdin.readline();v=None\n elif m=='createSession'")
        .replace("elif m=='sendMessage':time.sleep(1);", "elif m=='sendMessage':");
    for next in ["getSession", "sendMessage"] {
        let (_f, mut client) = fixture(&script, Duration::from_secs(5));
        client.timeout = Duration::from_millis(300);
        assert!(client.call("getRawTranscript", json!({"id":"long"})).is_err());
        client.timeout = Duration::from_secs(5);
        let answer = client.call(next, json!({"id":"ses","options":{"message":"x"}}));
        assert!(answer.is_ok(), "{next}: {answer:?}");
    }
}

/// Live 30.12 03:51: on a busy server a read of chatgpt-maha-srv ran out of time, the next call had half a second left
/// for the new runner, its handshake did not finish, and herder refused every later call until it was reconnected by hand.
#[test]
fn a_new_runner_that_did_not_start_in_time_is_tried_again_by_the_next_call() {
    for next in ["getSessionMessages", "sendMessage"] {
        let flag = "os.path.exists(os.path.dirname(os.environ['TRACE'])+'/";
        let script = SCRIPT
            .replace("elif m=='sendMessage':time.sleep(1);", "elif m=='sendMessage':")
            .replace(" if m=='initialize':", &format!(" if {flag}slow'):sys.stdin.readline()\n if m=='initialize':"))
            .replace(" else:v=[]", &format!(" elif {flag}healthy'):v=[]\n else:sys.stdin.readline();v=[]"));
        let (f, mut client) = fixture(&script, Duration::from_secs(5));
        client.timeout = Duration::from_millis(300);
        assert!(client.call("getSessionMessages", json!({"id":"old"})).is_err());
        fs::write(f.0.join("slow"), "").unwrap();
        assert!(client.call("getSessionMessages", json!({"id":"old"})).is_err());
        fs::remove_file(f.0.join("slow")).unwrap();
        fs::write(f.0.join("healthy"), "").unwrap();
        client.timeout = Duration::from_secs(5);
        let answer = client.call(next, json!({"id":"ses","options":{"message":"x"}}));
        assert!(answer.is_ok(), "{next}: {answer:?}");
    }
}
