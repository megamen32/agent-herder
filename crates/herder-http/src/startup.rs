//! Portable argument and origin contract of the actual owner HTTP service.
//! Parsing and policy decisions never open a profile, bind a listener, or
//! authorize an owner. The native runtime must do those separately.
use reqwest::Url;
use std::{net::SocketAddr,path::PathBuf};

#[derive(Debug,PartialEq,Eq)]
pub struct Options {
    pub addr:SocketAddr,
    pub auth_config:Option<PathBuf>,
    pub web:Option<PathBuf>,
    pub insecure:bool,
    pub profiles:Vec<PathBuf>,
    pub profile_list:Option<PathBuf>,
    pub public_origin:Option<String>,
    pub issue_token:Option<PathBuf>,
}

impl Options {
    pub fn parse(args:&[&str])->Result<Self,&'static str>{
        let mut result=Self{
            addr:SocketAddr::from(([127,0,0,1],8787)),
            auth_config:None,web:None,insecure:false,profiles:Vec::new(),
            profile_list:None,public_origin:None,issue_token:None,
        };
        let mut args=args.iter().copied().skip(1);
        while let Some(flag)=args.next(){
            if flag=="--insecure-no-auth"{
                result.insecure=true;
                continue;
            }
            let value=args.next().ok_or("missing argument")?;
            match flag{
                "--listen"=>result.addr=value.parse().map_err(|_|"invalid socket address syntax")?,
                "--trusted-owner-profile"=>result.profiles.push(value.into()),
                "--owner-profile-list"=>{
                    if result.profile_list.replace(value.into()).is_some(){
                        return Err("--owner-profile-list given twice");
                    }
                }
                "--auth-config"=>result.auth_config=Some(value.into()),
                "--web-root"=>result.web=Some(value.into()),
                "--public-origin"=>result.public_origin=Some(value.into()),
                "--issue-oauth-token"=>result.issue_token=Some(value.into()),
                _=>return Err("unknown option"),
            }
        }
        if result.issue_token.is_some(){
            if result.auth_config.is_some(){
                return Err("--issue-oauth-token cannot be combined with --auth-config");
            }
            if result.public_origin.as_deref().is_none_or(|value|!value.starts_with("https://")){
                return Err("--issue-oauth-token requires an HTTPS --public-origin");
            }
            result.addr=SocketAddr::from(([127,0,0,1],0));
        }
        if result.profiles.is_empty(){return Err("--trusted-owner-profile required");}
        Ok(result)
    }
}

/// The same endpoint validation used by OIDC and the production public origin.
pub fn endpoint(raw:&str)->Option<Url>{
    let url=Url::parse(raw).ok()?;
    let loopback=url.host_str().is_some_and(|s|{
        s.trim_matches(['[',']']).parse::<std::net::IpAddr>().is_ok_and(|ip|ip.is_loopback())
    });
    if !(url.scheme()=="https"||url.scheme()=="http"&&loopback)
        ||url.host().is_none()||!url.username().is_empty()||url.password().is_some()
        ||url.fragment().is_some()||url.query().is_some(){
        return None;
    }
    Some(url)
}

/// Resolve only after the native caller knows its actual bound address, which
/// may differ from the requested port (port 0 and token issuance).
pub fn origin_for(public_origin:Option<&str>,address:SocketAddr)->Result<String,&'static str>{
    let origin=match public_origin{
        Some(value)=>endpoint(value).ok_or("invalid public origin")?,
        None=>Url::parse(&format!("http://{address}")).map_err(|_|"invalid public origin")?,
    };
    if origin.path()!="/"{return Err("public origin must have an empty path");}
    Ok(origin.origin().ascii_serialization())
}

/// Caller still has to verify auth mode. An explicitly configured mode is
/// never silently replaced by a default.
pub fn permits_mode_none(address:SocketAddr,insecure:bool)->bool{
    address.ip().is_loopback()||insecure
}

pub fn default_oauth(auth_config_supplied:bool,origin:&str)->bool{
    !auth_config_supplied&&origin.starts_with("https://")
}

#[cfg(test)]
mod tests{
    use super::*;

    #[test]
    fn actual_service_grammar_keeps_trusted_profiles_and_native_paths(){
        let args=["herder-http","--listen","[::1]:18787","--trusted-owner-profile",r"C:\Owner files\codex.json",
            "--trusted-owner-profile",r"C:\Owner files\opencode.json","--owner-profile-list",r"C:\Owner files\owners.list",
            "--web-root",r"C:\Web assets","--auth-config",r"C:\Owner files\auth.json"];
        let plan=Options::parse(&args).unwrap();
        assert_eq!(plan.addr,"[::1]:18787".parse::<SocketAddr>().unwrap());
        assert_eq!(plan.profiles,vec![PathBuf::from(args[4]),PathBuf::from(args[6])]);
        assert_eq!(plan.profile_list.as_deref(),Some(std::path::Path::new(args[8])));
        assert_eq!(plan.web.as_deref(),Some(std::path::Path::new(args[10])));
        assert_eq!(plan.auth_config.as_deref(),Some(std::path::Path::new(args[12])));
        assert!(!plan.insecure);
        assert_eq!(crate::profile_paths(&args).unwrap(),plan.profiles);
        let default=Options::parse(&["herder-http","--trusted-owner-profile","owner.json"]).unwrap();
        assert_eq!(default.addr,SocketAddr::from(([127,0,0,1],8787)));
    }

    #[test]
    fn invalid_options_are_not_a_route_to_an_unowned_listener(){
        for (args,message) in [
            (vec!["herder-http"],"--trusted-owner-profile required"),
            (vec!["herder-http","--trusted-owner-profile"],"missing argument"),
            (vec!["herder-http","--trusted-owner-profile","p","--listen","bad"],"invalid socket address syntax"),
            (vec!["herder-http","--trusted-owner-profile","p","--unknown","value"],"unknown option"),
            (vec!["herder-http","--trusted-owner-profile","p","--owner-profile-list","a","--owner-profile-list","b"],"--owner-profile-list given twice"),
            (vec!["herder-http","--trusted-owner-profile","p","--issue-oauth-token","token","--auth-config","auth"],"--issue-oauth-token cannot be combined with --auth-config"),
            (vec!["herder-http","--trusted-owner-profile","p","--issue-oauth-token","token"],"--issue-oauth-token requires an HTTPS --public-origin"),
        ]{
            assert_eq!(Options::parse(&args).unwrap_err(),message);
        }
        let token=Options::parse(&["herder-http","--trusted-owner-profile","p","--listen","0.0.0.0:8787",
            "--issue-oauth-token","token","--public-origin","https://owner.test"]).unwrap();
        assert_eq!(token.addr,SocketAddr::from(([127,0,0,1],0)));
    }

    #[test]
    fn origin_and_no_auth_policy_are_the_real_startup_boundaries(){
        let local="127.0.0.1:23456".parse::<SocketAddr>().unwrap();
        let remote="0.0.0.0:8787".parse::<SocketAddr>().unwrap();
        assert_eq!(origin_for(None,local).unwrap(),"http://127.0.0.1:23456");
        assert_eq!(origin_for(Some("https://OWNER.test/"),local).unwrap(),"https://owner.test");
        assert_eq!(origin_for(Some("https://owner.test/api"),local),Err("public origin must have an empty path"));
        for origin in ["http://owner.test","https://user@owner.test","https://owner.test/?query","https://owner.test/#hash"]{
            assert_eq!(origin_for(Some(origin),local),Err("invalid public origin"));
        }
        assert!(permits_mode_none(local,false));
        assert!(!permits_mode_none(remote,false));
        assert!(permits_mode_none(remote,true));
        assert!(default_oauth(false,"https://owner.test"));
        assert!(!default_oauth(true,"https://owner.test"));
        assert!(!default_oauth(false,"http://127.0.0.1:23456"));
    }
}
