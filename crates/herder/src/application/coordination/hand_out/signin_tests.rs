use super::*;
use super::super::channel::fold;

#[test]
fn exhausted_auth_route_frees_same_size_without_returning_to_the_author() {
    let c = fold(r#"{"type":"task","id":"a","text":"do it","from":"lead","state":"active","assignee":"herder-hands-test","size":"M","tries":2}"#);
    for result in [
        r#"Error: {"kind":"auth","message":"worker start refused: 401"}"#,
        "Error: {\"kind\":\"auth\",\"message\":\"Provider sign-in refused\"}\nPlaces tried:\n- instance/model: failure",
        r#"turn reported an error: {"cause":"auth","httpStatus":403}"#,
    ] {
        let answer = Answer { outcome: Ended::Lost, result:result.into(), again:0, gpt_refused:false, until:None };
        let got = change(&c.tasks["a"], &answer, 1000);
        assert_eq!((got.state, got.size, got.assignee.as_deref(), got.tries), (GoalState::Open, None, Some(""), None));
        assert!(got.note.contains("sign-in was refused"));
    }
    for result in ["delivery outcome unknown", "accepted but unreachable",
        r#"{"kind":"auth","effect":"unknown","message":"401"}"#] {
        let answer = Answer { outcome:Ended::Lost,result:result.into(),again:0,gpt_refused:false,until:None };
        let got = change(&c.tasks["a"], &answer, 1000);
        assert_eq!((got.state,got.assignee.as_deref()), (GoalState::Blocked,Some("lead")));
    }
}
