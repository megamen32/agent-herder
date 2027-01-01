use super::*;
use herder::application::owner_notices::model::{TITLE_CHARS, first_line};
use sha2::{Digest, Sha256};
type Answers = BTreeMap<String, Vec<String>>;

pub(super) fn digest(value: Value) -> String {
    Sha256::digest(value.to_string())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn goal(task: &Value) -> Option<Value> {
    let ask = &task["question"];
    let text = ask["text"].as_str()?;
    let topic = task["topic"].as_str()?;
    let item = task["id"].as_str()?;
    let id = digest(json!([topic, item, ask, task["at"]]));
    let title = [task["title"].as_str(), task["text"].as_str(), Some(topic)]
        .into_iter().flatten().map(|t| first_line(t, TITLE_CHARS))
        .find(|t| !t.is_empty()).unwrap_or_default();
    Some(
        json!({"id":format!("goal:{id}"),"source":"goal","title":title,
        "kind":"user","status":"pending","read_only":false,"project":topic,"question":text,"options":ask["options"],
        "asked_at":task["at"],"reminder":task["remind"]==true,"_topic":topic,"_item":item}),
    )
}

// Project only display values. Native option values and routing keys stay server-side.
pub(super) fn project(row: &mut Value) {
    if !row["asked_at"].is_string() && row["created_at"].is_string() {
        row["asked_at"] = row["created_at"].clone();
    }
    if row["title"].as_str().is_none_or(|title| title.trim().is_empty()) {
        row["title"] = Value::from(row["session"]["title"]
            .as_str()
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(if row["source"] == "workflow" { "Процесс" } else { "Вопрос агента" }));
    }
    if !row["fields"].is_array() {
        row["fields"] = if row["kind"] == "secret" {
            json!([])
        } else {
            json!([{"id":"answer","question":row["question"].as_str().unwrap_or("Вопрос"),"options":row["options"],"allow_free_text":row["read_only"]==false}])
        };
    }
    for f in row["fields"].as_array_mut().unwrap() {
        f["multi"] = json!(f["multi"] == true || f["multi_select"] == true);
        f["options"] = Value::Array(
            f["options"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, o)| {
                    let mut option = json!({"label":o.as_str().or_else(||o["label"].as_str())});
                    if let Some(desc) = o["description"]
                        .as_str()
                        .or_else(|| f["descriptions"][i].as_str())
                        .filter(|s| !s.is_empty())
                    {
                        option["description"] = json!(desc);
                    }
                    option
                })
                .collect(),
        );
        f.as_object_mut().unwrap().remove("descriptions");
    }
    row.as_object_mut()
        .unwrap()
        .retain(|k, _| !k.starts_with('_'));
}

fn native(fields: &Value, answers: &Answers) -> Option<Value> {
    let mut result = json!({});
    for field in fields.as_array()? {
        let key = field["id"].as_str()?;
        let visible = field["when"].as_array().into_iter().flatten().all(|c| {
            let selected = c["key"].as_str().and_then(|k| answers.get(k));
            let matches =
                selected.is_some_and(|values| values.iter().any(|v| c["value"] == v.as_str()));
            matches == (c["op"] == "eq")
        });
        if !visible {
            continue;
        }
        let Some(values) = answers.get(key) else {
            if field["required"] == false {
                continue;
            }
            return None;
        };
        if values.is_empty()
            || values.len() > 64
            || values.iter().collect::<BTreeSet<_>>().len() != values.len()
        {
            return None;
        }
        let selected = values
            .iter()
            .map(|v| {
                if v.trim().is_empty() || v.len() > 4096 {
                    return None;
                }
                field["options"]
                    .as_array()?
                    .iter()
                    .find(|o| o["label"] == v.as_str())
                    .map(|o| o["_value"].clone())
                    .or_else(|| (field["allow_free_text"] == true).then(|| json!(v)))
            })
            .collect::<Option<Vec<_>>>()?;
        result[key] = if field["multi"] == true {
            json!(selected)
        } else if selected.len() == 1 {
            selected[0].clone()
        } else {
            return None;
        };
    }
    (result.as_object()?.len() == answers.len() && !answers.is_empty()).then_some(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Reply {
    id: String,
    answers: Answers,
}

pub(super) async fn reply(
    State(panel): State<Panel>,
    Json(input): Json<Reply>,
) -> Result<Json<Value>, Error> {
    // A snapshot read started before the answer must not put the question
    // back in the inbox after we remove it.
    let _refresh = shared::serialize_refresh().await;
    let status = super::answer(&panel, &input.id, input.answers).await;
    if let Some(scope) = input.id.strip_prefix("opencode:").and_then(|id| id.split(':').next()) {
        for source in panel.sources().iter().filter(|s| digest(json!([s.host,s.instance])) == scope) {
            source.forms_cache.lock().await.forget_forms();
        }
    }
    match &status {
        Ok("answered" | "already_closed") => super::shared::close(&input.id),
        _ => super::shared::stale(),
    }
    let status = status?;
    Ok(Json(json!({"ok":status=="answered","status":status})))
}

pub(crate) async fn answer(
    panel: &Panel,
    id: &str,
    answers: Answers,
) -> Result<&'static str, Error> {
    let invalid = || error(StatusCode::BAD_REQUEST, "invalid_question_answer");
    if !bounded(id, 1024) || answers.is_empty() {
        return Err(invalid());
    }
    // Serialize competing phone/web replies through the fresh source read.
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = LOCK.lock().await;
    let data = snapshot(panel, std::time::Duration::from_secs(super::SOURCE_SECONDS), None).await?;
    let Some(row) = data["questions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|q| q["id"] == id)
    else {
        let unavailable = data["failed_sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .any(|name| {
                if let Some(scope) = name
                    .strip_prefix("opencode:")
                    .and_then(|s| s.split_once(':'))
                {
                    id.starts_with(&format!("opencode:{}:", digest(json!([scope.0, scope.1]))))
                } else {
                    id.split(':').next() == name.split(':').next()
                }
            });
        return Ok(if unavailable {
            "unconfirmed"
        } else {
            "already_closed"
        });
    };
    if row["read_only"] != false {
        return Err(invalid());
    }
    let single = || {
        let [text] = answers.get("answer")?.as_slice() else {
            return None;
        };
        (answers.len() == 1 && !text.trim().is_empty() && text.len() <= 4096)
            .then_some(text.clone())
    };
    let session =
        || serde_json::from_value::<CodexSession>(row["session"].clone()).map_err(|_| invalid());
    let result=match row["source"].as_str(){
        Some("opencode")=>{
            let body=native(&row["fields"],&answers).ok_or_else(invalid)?;
            let target=session()?;
            let sources=panel.sources();
            let Some(reader)=sources.iter().find(|s|s.host==target.host_id&&row["_instance"]==s.instance.as_str()).and_then(|s|s.server.panel_forms()) else{return Ok("unconfirmed")};
            return Ok(match reader.reply_owner_form(&target.native_session_id,row["_form"].as_str().ok_or_else(invalid)?,body).await{
                Some(204)=>"answered",Some(404|409)=>"already_closed",_=>"unconfirmed"
            });
        }
        Some("human_request")=>{
            let Some((field,values))=answers.iter().next().filter(|_|answers.len()==1) else {return Err(invalid())};
            if field!="answer" || values.is_empty() || values.len()>6 || values.iter().any(|v|!bounded(v,4096)) {return Err(invalid());}
            let target=session()?;
            let local=id.rsplit_once(':').map(|(_,request)|request).filter(|r|!r.is_empty()).ok_or_else(invalid)?;
            let (panel,mapping)=panel.target(&target.harness,Some(&target.host_id),&target.native_session_id).await
                .map_err(|_|error(StatusCode::CONFLICT,"human_request_unavailable"))?;
            let (Some(session_ref),Some(instance_ref))=(mapping["session_ref"].as_str(),mapping["owner"]["instance_ref"].as_str()) else {return Ok("unconfirmed")};
            if id!=format!("human_request:{instance_ref}:{local}") {return Err(invalid());}
            let Some(result)=panel.server.now().panel_human_answer(instance_ref.into(),target.host_id,target.harness,session_ref.into(),
                target.native_session_id,local.into(),values.clone()).await else {return Ok("unconfirmed")};
            let data=result.structured_content.unwrap_or_default();
            return Ok(match (result.is_error==Some(true),data["status"].as_str()) {
                (false,Some("resolved"))=>"answered",
                (false,Some("already_closed"))=>"already_closed",
                (true,_) if matches!(data["code"].as_str(),Some("empty_answer"|"single_choice"|"duplicate_answer"|"unknown_option"))=>return Err(invalid()),
                _=>"unconfirmed",
            });
        }
        Some("goal")=>{
            let choice=json!({"answer":single().ok_or_else(invalid)?,"question":row["question"]});
            let args=json!({"topic":row["_topic"],"id":row["_item"],"me":"owner","choice":choice});
            match panel.call("goal_set",args).await {
                Ok(v) if v["changed"]==false=>return Ok("already_closed"),
                other=>other.map(|v|v["changed"]==true && v["task"]["question"].is_null()),
            }
        }
        Some("workflow")=>panel.call("workflow_resume",json!({"run_id":row["run_id"],"question_id":row["question_id"],"answer":single().ok_or_else(invalid)?})).await.map(|_|true),
        Some("codex")=>{
            let answers=answers.into_iter().map(|(k,v)|if v.len()==1{Ok((k,v[0].clone()))}else{Err(invalid())}).collect::<Result<_,_>>()?;
            codex_answer(State(panel.clone()),Json(CodexAnswer{id:id.into(),session:session()?,answers})).await.map(|(code,_)|code==StatusCode::OK)
        }
        Some("claude")=>claude_answer(State(panel.clone()),Json(ClaudeAnswer{id:id.into(),session:session()?,answers})).await.map(|(code,_)|code==StatusCode::OK),
        _=>return Err(invalid()),
    };
    match result {
        Ok(true) => Ok("answered"),
        Err(e) if e.0 == StatusCode::BAD_REQUEST => Err(e),
        _ => Ok("unconfirmed"),
    }
}

#[test]
fn question_titles_do_not_fall_back_to_routing_ids() {
    for (mut row, title) in [
        (json!({"source":"workflow","run_id":"internal-run"}), "Процесс"),
        (json!({"source":"human_request","session":{"nativeSessionId":"internal-session"}}), "Вопрос агента"),
        (json!({"title":" ","session":{"title":"Сверка отчёта"}}), "Сверка отчёта"),
        (json!({"title":"Заголовок вопроса","session":{"title":"Чат"}}), "Заголовок вопроса"),
    ] {
        project(&mut row);
        assert_eq!(row["title"], title);
    }
}

#[test]
fn answers_use_current_values_only() {
    let fields = json!([{"id":"a","options":[{"label":"Yes","_value":"y"}]}]);
    for (values, expected) in [
        (vec!["Yes"], Some(json!({"a":"y"}))),
        (vec!["y"], None),
        (vec!["Yes", "Yes"], None),
    ] {
        assert_eq!(
            native(
                &fields,
                &BTreeMap::from([("a".into(), values.into_iter().map(String::from).collect())])
            ),
            expected
        );
    }
    let mut row =
        goal(&json!({"id":"pick","topic":"test","question":{"text":"Which?","options":["Blue"]}}))
            .unwrap();
    project(&mut row);
    assert_eq!(row["fields"][0]["options"][0]["label"], "Blue");
    assert!(row.get("_item").is_none());
}
