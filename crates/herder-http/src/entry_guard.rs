//! Portable request boundary of the actual owner HTTP entry, before
//! dispatch. This only checks host/origin and caller header syntax; the
//! native owner must still independently authenticate the caller binding.
use axum::http::{HeaderMap,header};

#[derive(Debug,PartialEq,Eq)]
pub struct OriginCheck{
    pub host_allowed:bool,
    pub rejected_origin:Option<String>,
}
impl OriginCheck{
    pub fn allowed(&self)->bool{self.host_allowed&&self.rejected_origin.is_none()}
}

pub fn check_origin(headers:&HeaderMap,host:&str,origin:&str)->OriginCheck{
    let host_allowed=headers.get(header::HOST).and_then(|v|v.to_str().ok())
        .is_some_and(|s|s.eq_ignore_ascii_case(host));
    let rejected_origin=headers.get_all(header::ORIGIN).iter()
        .find(|value|*value!=origin)
        .map(|value|value.to_str().unwrap_or("none").to_owned());
    OriginCheck{host_allowed,rejected_origin}
}

/// A syntactically valid ID is not an authenticated caller. The production
/// composition only calls this after its own same-owner check.
pub fn opencode_session(headers:&HeaderMap)->Option<&str>{
    headers.get("x-opencode-session").and_then(|value|value.to_str().ok())
        .filter(|session|!session.is_empty()&&session.len()<=128&&!session.chars().any(char::is_control))
}

pub fn same_local_opencode_owner(owner_node:&str,owner_principal:&str,kind:&str,node:&str,principal:&str)->bool{
    kind=="opencode"&&node==owner_node&&principal==owner_principal
}

/// A profile list may grow while running; require owner sign-in from the
/// start. OIDC's outer authentication gate remains unchanged.
pub fn guards_sessions(auth_mode:&str,readers:usize)->bool{
    auth_mode=="oauth"||(auth_mode=="none"&&readers>0)
}

#[cfg(test)]
mod tests{
    use super::*;
    use axum::http::HeaderValue;

    #[test]
    fn host_and_every_origin_are_checked_before_dispatch(){
        let mut headers=HeaderMap::new();
        assert!(!check_origin(&headers,"owner.test","https://owner.test").allowed());
        headers.insert(header::HOST,HeaderValue::from_static("OWNER.test"));
        assert!(check_origin(&headers,"owner.test","https://owner.test").allowed());
        headers.append(header::ORIGIN,HeaderValue::from_static("https://owner.test"));
        assert!(check_origin(&headers,"owner.test","https://owner.test").allowed());
        headers.append(header::ORIGIN,HeaderValue::from_static("https://foreign.test"));
        let denied=check_origin(&headers,"owner.test","https://owner.test");
        assert!(!denied.allowed());
        assert_eq!(denied.rejected_origin.as_deref(),Some("https://foreign.test"));
        headers.remove(header::ORIGIN);
        headers.insert(header::HOST,HeaderValue::from_static("foreign.test"));
        assert!(!check_origin(&headers,"owner.test","https://owner.test").allowed());
        headers.insert(header::HOST,HeaderValue::from_static("owner.test:9443"));
        assert!(check_origin(&headers,"owner.test:9443","https://owner.test:9443").allowed());
        assert!(!check_origin(&headers,"owner.test","https://owner.test").allowed());
    }

    #[test]
    fn caller_syntax_does_not_choose_owner_or_node(){
        let mut headers=HeaderMap::new();
        assert_eq!(opencode_session(&headers),None);
        headers.insert("x-opencode-session",HeaderValue::from_static("session-123"));
        assert_eq!(opencode_session(&headers),Some("session-123"));
        headers.insert("x-opencode-session",HeaderValue::from_str(&"x".repeat(129)).unwrap());
        assert_eq!(opencode_session(&headers),None);
        headers.insert("x-opencode-session",HeaderValue::from_static(""));
        assert_eq!(opencode_session(&headers),None);
        for (kind,node,principal,want) in [
            ("opencode","local","owner",true),
            ("opencode","local","other",false),
            ("opencode","remote","owner",false),
            ("codex","local","owner",false),
        ]{
            assert_eq!(same_local_opencode_owner("local","owner",kind,node,principal),want);
        }
    }

    #[test]
    fn session_pages_are_guarded_wherever_owners_may_join(){
        for (mode,readers,want) in [
            ("oauth",0,true),("none",0,false),("none",1,true),("none",2,true),("oidc",2,false),
        ]{
            assert_eq!(guards_sessions(mode,readers),want);
        }
    }
}
