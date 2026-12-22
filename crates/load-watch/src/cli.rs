//! Command line to a decision. Pure.

use crate::permit::{parse_duration, DEFAULT_TTL_MS};

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Who,
    Status,
    Start,
    Stop,
    Install,
    Run,
    /// One record of 10 seconds, or of the time until standard input ends.
    Sample { until_eof: bool },
    /// `ttl_ms: None`: no end date, only when asked for in words.
    Allow { pattern: String, ttl_ms: Option<i64>, why: String },
    Deny { pattern: String },
    Allowed,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target<'a> {
    Here,
    All,
    One(&'a str),
}

pub const HELP: &str = "loadwatch: кто грузит машину

  loadwatch who                    кто превышает пороги за час и сутки
  loadwatch status                 работает ли надзор и сколько ест сам
  loadwatch start | stop           включить или выключить (переживает перезагрузку)
  loadwatch allow ИМЯ [--for 6h] [--why ТЕКСТ]
                                   разрешить на срок: 90m, 6h, 3d, 2w; без срока сутки
  loadwatch allow ИМЯ --forever    разрешить без срока
  loadwatch deny ИМЯ               отозвать разрешение
  loadwatch allowed                список разрешений
  loadwatch install                поставить службу на эту машину

  --all                            на всех машинах из ~/.config/loadwatch/machines
  --host ИМЯ                       на одной из них

ИМЯ это часть названия сервиса, сессии, сборки или проекта из who.
";

/// Splits off `--all` and `--host`; the rest is sent to the machine as it is.
pub fn target(args: &[String]) -> Result<(Target<'_>, Vec<String>), String> {
    let mut target = Target::Here;
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--all" => target = Target::All,
            "--host" => target = Target::One(it.next().ok_or("--host: не названа машина")?),
            _ => rest.push(a.clone()),
        }
    }
    Ok((target, rest))
}

pub fn action(args: &[String]) -> Result<Action, String> {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["who"] => Ok(Action::Who),
        ["status"] => Ok(Action::Status),
        ["start"] => Ok(Action::Start),
        ["stop"] => Ok(Action::Stop),
        ["install"] => Ok(Action::Install),
        ["run"] => Ok(Action::Run),
        ["sample"] => Ok(Action::Sample { until_eof: false }),
        ["sample", "--until-eof"] => Ok(Action::Sample { until_eof: true }),
        ["allowed"] => Ok(Action::Allowed),
        ["deny", pattern] => Ok(Action::Deny { pattern: pattern.to_string() }),
        ["allow", pattern, options @ ..] if pattern.trim().len() >= 2 && !pattern.starts_with("--") => {
            let (mut ttl_ms, mut why) = (Some(DEFAULT_TTL_MS), String::new());
            let mut it = options.iter();
            while let Some(option) = it.next() {
                match (*option, it.as_slice().first()) {
                    ("--forever", _) => ttl_ms = None,
                    ("--for", Some(text)) => {
                        ttl_ms = Some(parse_duration(text).ok_or(format!("непонятный срок: {text}"))?);
                        it.next();
                    }
                    ("--why", Some(text)) => {
                        why = text.to_string();
                        it.next();
                    }
                    _ => return Err(format!("непонятно: {option}")),
                }
            }
            Ok(Action::Allow { pattern: pattern.to_string(), ttl_ms, why })
        }
        _ => Err(HELP.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn act(line: &[&str]) -> Result<Action, String> {
        action(&line.iter().map(|w| w.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn a_permit_always_ends_unless_told_otherwise() {
        let allow = |ttl_ms, why: &str| Ok(Action::Allow { pattern: "falco".into(), ttl_ms, why: why.into() });
        assert_eq!(act(&["allow", "falco"]), allow(Some(DEFAULT_TTL_MS), ""));
        assert_eq!(act(&["allow", "falco", "--for", "6h", "--why", "пока чиним"]), allow(Some(21_600_000), "пока чиним"));
        assert_eq!(act(&["allow", "falco", "--forever"]), allow(None, ""));
        for bad in [vec!["allow"], vec!["allow", ""], vec!["allow", "falco", "--for"], vec!["allow", "falco", "--for", "x"]] {
            assert!(act(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn who_is_the_default_and_unknown_words_give_help() {
        assert_eq!(act(&[]), Ok(Action::Who));
        assert!(act(&["kill", "falco"]).unwrap_err().contains("loadwatch who"));
    }

    #[test]
    fn machines_are_split_off_the_command() {
        let args: Vec<String> = ["stop", "--host", "server-44"].iter().map(|s| s.to_string()).collect();
        assert_eq!(target(&args), Ok((Target::One("server-44"), vec!["stop".into()])));
        assert!(target(&["--host".to_string()]).is_err());
    }
}
