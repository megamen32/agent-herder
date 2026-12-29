//! Private owner-runner question RPC. These names are intentionally absent
//! from public AHAP MethodSpec and cannot be called through AhapClient::call.
use serde::{Deserialize,Serialize};
use std::collections::BTreeMap;

pub(crate) const LIST:&str="herder.private.claude.questions.list";
pub(crate) const ANSWER:&str="herder.private.claude.questions.answer";
pub(crate) const RECEIPT:&str="herder.private.claude.questions.receipt";
pub(crate) const CAPABILITY:&str="nativeQuestionInvalidationV1";
pub(crate) const PRIVATE_CAPABILITY:&str="privateClaudeQuestionsV1";
pub(crate) fn is_private(method:&str)->bool{
    matches!(method,LIST|ANSWER|RECEIPT)
}
#[derive(Deserialize,Serialize)]
#[serde(deny_unknown_fields,rename_all="camelCase")]
pub(crate) struct Target {
    pub native_session_id:String,
    pub id:String,
}
#[derive(Deserialize,Serialize)]
#[serde(deny_unknown_fields,rename_all="camelCase")]
pub(crate) struct Answer {
    pub native_session_id:String,
    pub id:String,
    pub answers:BTreeMap<String,Vec<String>>,
}
pub(crate) fn valid_id(id:&str)->bool{
    id.strip_prefix("claude:").is_some_and(|s|s.len()==64&&s.bytes().all(|b|b.is_ascii_hexdigit()))
}
pub(crate) fn valid_session(id:&str)->bool{
    !id.is_empty()&&id.len()<=256&&!id.chars().any(char::is_control)
}
pub(crate) fn valid_answer(answers:&BTreeMap<String,Vec<String>>)->bool{
    (1..=4).contains(&answers.len())&&answers.iter().all(|(key,values)|
        !key.is_empty()&&key.len()<=32&&(1..=4).contains(&values.len())
        &&values.iter().all(|v|!v.is_empty()&&v.len()<=256)&&values.iter().collect::<std::collections::BTreeSet<_>>().len()==values.len())
}
