//! Every subscribed device of every channel that is on gets every notice
//! that rings; an answer on one device closes it on the others. The plan is
//! pure; [`deliver`] is the thin shell that claims, sends and records.
//! A channel that fails holds up only itself.
use super::model::{Notice, Settings, State};
use super::store::{key, Data, Store};
use std::io;

pub const RING: &str = "ring";
pub const CLOSE: &str = "close";

/// A channel: Web Push, Telegram, whatever comes next. The source never
/// asks which one it is.
pub trait Channel {
    fn name(&self) -> &str;
    /// The devices subscribed now.
    fn devices(&self) -> Result<Vec<String>, String>;
    fn send(&self, device: &str, message: &Message) -> Result<(), String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    Ring(Notice),
    /// Take the notice off the device; a later tap says «Уже отвечено».
    Close {
        id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Send {
    pub key: String,
    pub channel: String,
    pub device: String,
    pub message: Message,
}

/// What is due now on one channel's devices. Rings for open notices whose
/// time came; closes for settled notices that rang on that device.
pub fn plan(
    data: &Data,
    channel: &str,
    devices: &[String],
    settings: &Settings,
    now: i64,
) -> Vec<Send> {
    if !settings.channel_on(channel) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for n in &data.notices {
        let rings = n.state == State::Open && n.ring_at.is_some_and(|t| t <= now);
        for device in devices {
            let rang = key(RING, &n.id, channel, device);
            let send = |what: &str, message: Message| Send {
                key: key(what, &n.id, channel, device),
                channel: channel.to_owned(),
                device: device.clone(),
                message,
            };
            if rings && !data.sent.contains(&rang) {
                out.push(send(RING, Message::Ring(n.clone())));
            } else if n.state != State::Open
                && data.sent.contains(&rang)
                && !data.sent.contains(&key(CLOSE, &n.id, channel, device))
            {
                out.push(send(CLOSE, Message::Close { id: n.id.clone() }));
            }
        }
    }
    out
}

/// What happened on one look, per channel: sent, and the failure if any.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub sent: Vec<String>,
    pub failed: Vec<(String, String)>,
}

pub fn deliver(
    store: &mut Store,
    channels: &[&dyn Channel],
    settings: &Settings,
    now: i64,
) -> io::Result<Report> {
    let mut report = Report::default();
    for channel in channels {
        let devices = match channel.devices() {
            Ok(devices) => devices,
            Err(e) => {
                report.failed.push((channel.name().to_owned(), e));
                continue;
            }
        };
        for send in plan(store.data(), channel.name(), &devices, settings, now) {
            if !store.claim(&send.key)? {
                continue;
            }
            match channel.send(&send.device, &send.message) {
                Ok(()) => report.sent.push(send.key),
                Err(e) => {
                    store.release(&send.key)?;
                    report.failed.push((send.channel, e));
                }
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::super::model::{Kind, Whose};
    use super::*;
    use std::cell::RefCell;

    struct Fake {
        name: &'static str,
        devices: Vec<String>,
        down: RefCell<bool>,
        log: RefCell<Vec<(String, String)>>,
    }
    impl Fake {
        fn new(name: &'static str, devices: &[&str]) -> Self {
            Self {
                name,
                devices: devices.iter().map(|d| (*d).to_owned()).collect(),
                down: RefCell::new(false),
                log: RefCell::new(Vec::new()),
            }
        }
        fn log(&self) -> Vec<(String, String)> {
            self.log.borrow().clone()
        }
    }
    impl Channel for Fake {
        fn name(&self) -> &str {
            self.name
        }
        fn devices(&self) -> Result<Vec<String>, String> {
            Ok(self.devices.clone())
        }
        fn send(&self, device: &str, message: &Message) -> Result<(), String> {
            if *self.down.borrow() {
                return Err("down".into());
            }
            let what = match message {
                Message::Ring(n) => format!("ring {}", n.id),
                Message::Close { id } => format!("close {id}"),
            };
            self.log.borrow_mut().push((device.to_owned(), what));
            Ok(())
        }
    }
    fn notice(id: &str, ring_at: Option<i64>) -> Notice {
        Notice {
            id: id.into(),
            kind: Kind::Question,
            session: "s".into(),
            title: "Release".into(),
            text: "Ship it?".into(),
            address: "/?page=questions".into(),
            at: 100,
            state: State::Open,
            whose: Whose::Owner,
            project: Some("agent-herder".into()),
            ring_at,
            options: vec![],
            chosen: None,
        }
    }
    fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(a, b)| ((*a).to_owned(), (*b).to_owned()))
            .collect()
    }

    #[test]
    fn every_device_rings_once_and_an_answer_closes_the_others() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("n.json");
        let mut store = Store::open(&file).unwrap();
        let web = Fake::new("web_push", &["phone", "laptop"]);
        let s = Settings::default();
        store.publish(notice("q1", Some(100))).unwrap();
        store.publish(notice("later", Some(5000))).unwrap();
        store.publish(notice("page-only", None)).unwrap();
        deliver(&mut store, &[&web], &s, 200).unwrap();
        deliver(&mut store, &[&web], &s, 300).unwrap();
        assert_eq!(
            web.log(),
            pairs(&[("phone", "ring q1"), ("laptop", "ring q1")])
        );
        // Answered on the phone: both devices get the close, once.
        store.settle("q1", State::Answered).unwrap();
        drop(store);
        let mut store = Store::open(&file).unwrap();
        deliver(&mut store, &[&web], &s, 400).unwrap();
        deliver(&mut store, &[&web], &s, 500).unwrap();
        assert_eq!(
            web.log()[2..],
            pairs(&[("phone", "close q1"), ("laptop", "close q1")])[..]
        );
        // The agent's question rings when its time comes.
        deliver(&mut store, &[&web], &s, 5000).unwrap();
        assert_eq!(
            web.log()[4..],
            pairs(&[("phone", "ring later"), ("laptop", "ring later")])[..]
        );
    }

    #[test]
    fn a_failing_channel_does_not_stop_the_other_and_retries_later() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("n.json")).unwrap();
        let web = Fake::new("web_push", &["phone"]);
        let tg = Fake::new("telegram", &["chat"]);
        *web.down.borrow_mut() = true;
        let s = Settings::default();
        store.publish(notice("q1", Some(100))).unwrap();
        let report = deliver(&mut store, &[&web, &tg], &s, 200).unwrap();
        assert_eq!(tg.log(), pairs(&[("chat", "ring q1")]));
        assert_eq!(report.failed, pairs(&[("web_push", "down")]));
        *web.down.borrow_mut() = false;
        deliver(&mut store, &[&web, &tg], &s, 300).unwrap();
        assert_eq!(web.log(), pairs(&[("phone", "ring q1")]));
        assert_eq!(
            tg.log().len(),
            1,
            "nothing twice on the channel that worked"
        );
    }

    #[test]
    fn a_channel_turned_off_gets_nothing() {
        let mut data = Data::default();
        data.notices.push(notice("q1", Some(0)));
        let s = Settings::parse(r#"{"channels":{"telegram":false}}"#);
        assert!(plan(&data, "telegram", &["chat".into()], &s, 10).is_empty());
        assert_eq!(plan(&data, "web_push", &["phone".into()], &s, 10).len(), 1);
    }
}
