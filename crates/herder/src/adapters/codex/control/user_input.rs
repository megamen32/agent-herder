use super::*;
use std::collections::BTreeMap;

impl CodexControl {
    /// Only the connection which receives the actual server request can answer
    /// it. Do not reconnect or try another reader/control instance.
    pub fn pending_user_input(&self)->Result<Vec<Value>,&'static str> {
        let mut state=self.state.try_lock().map_err(|_|"codex_question_source_busy")?;
        state.connection.pending_user_input()
    }

    pub fn answer_user_input(&self,target:&SessionAddress,token:&str,answers:&BTreeMap<String,String>)->Result<bool,&'static str> {
        if target.instance!=self.instance {return Err("unauthorized");}
        let mut state=self.state.try_lock().map_err(|_|"codex_question_source_busy")?;
        state.connection.answer_user_input(token,&target.native_session_id,answers,self.timeout.min(std::time::Duration::from_secs(2)))
    }
}
