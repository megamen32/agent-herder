//! One ordered stream per provider connection. Discard the stream (including
//! its event sender) on disconnect; a new connection starts unsubscribed.
use super::super::ahap_contract::HarnessEvent;
use super::*;
use std::collections::VecDeque;

const LIMIT: usize = 256;

#[derive(Debug, PartialEq, Clone, Copy)]
pub enum Delivery {
    Push,
    Poll,
}

impl Delivery {
    pub fn from_setting(setting: Option<&str>) -> Self {
        match setting {
            Some("poll") => Self::Poll,
            _ => Self::Push,
        }
    }
}

pub enum Input {
    Request(Vec<u8>),
    Event(HarnessEvent),
}

pub enum Observation {
    Reply(Result<Value, Fault>),
    Disconnected,
}

struct Events {
    mode: Delivery,
    subscribed: bool,
    queue: VecDeque<HarnessEvent>,
    dropped: u64,
    bytes: usize,
}

impl Events {
    fn new(mode: Delivery) -> Self {
        Self {
            mode,
            subscribed: false,
            queue: VecDeque::new(),
            dropped: 0,
            bytes: 0,
        }
    }

    fn accept(&mut self, event: HarnessEvent) -> Option<Value> {
        if !self.subscribed {
            return None;
        }
        if self.mode == Delivery::Push {
            return Some(json!({"jsonrpc":"2.0","method":"event","params":event}));
        }
        // Reserve half a frame for the envelope, escaped request ID and separators.
        let budget = stdio::MAX as usize / 2;
        let size = serde_json::to_vec(&event).unwrap().len();
        if size > budget {
            self.dropped = self.dropped.saturating_add(1);
            return None;
        }
        while self.queue.len() >= LIMIT || self.bytes + size > budget {
            let oldest = self.queue.pop_front().unwrap();
            self.bytes -= serde_json::to_vec(&oldest).unwrap().len();
            self.dropped = self.dropped.saturating_add(1);
        }
        self.bytes += size;
        self.queue.push_back(event);
        None
    }

    fn drain(&mut self) -> Result<Value, Fault> {
        if !self.subscribed {
            return Err(fault(-32000, "Subscribe first"));
        }
        self.bytes = 0;
        Ok(
            json!({"events":std::mem::take(&mut self.queue),"dropped":std::mem::take(&mut self.dropped)}),
        )
    }
}

pub(crate) struct Connection {
    phase: Phase,
    events: Events,
}

pub(crate) enum Step {
    Emit(Value),
    Invoke(Value, Call),
    Ignore,
}

impl Connection {
    pub(crate) fn new(mode: Delivery) -> Self {
        Self {
            phase: Phase::New,
            events: Events::new(mode),
        }
    }

    pub(crate) fn mcp(profile: &Profile<'_>) -> Self {
        Self {
            phase: profile.advance(Phase::New, &Action::Initialized(Value::Null), true),
            events: Events::new(Delivery::Poll),
        }
    }

    // Only the native Claude worker uses the separate private owner stream.
    // The ordinary profile decoder never accepts its private methods.
    pub(crate) fn private_owner_ready(&self)->bool {
        self.phase==Phase::Ready && self.events.subscribed
    }

    pub(crate) fn closed(&self) -> bool {
        self.phase == Phase::Failed
    }

    pub(crate) fn step(&mut self, profile: &Profile<'_>, input: Input) -> Step {
        if self.closed() {
            return Step::Ignore;
        }
        let line = match input {
            Input::Event(e) if e.harness == profile.harness => {
                return self.events.accept(e).map_or(Step::Ignore, Step::Emit);
            }
            Input::Event(_) => return Step::Ignore,
            Input::Request(line) => line,
        };
        let (id, action) = profile.dispatch(self.phase, &line);
        self.action(profile, id, action)
    }

    pub(crate) fn request(&mut self, profile: &Profile<'_>, id: Value, method: &str, args: Value) -> Step {
        self.action(profile, id, profile.route(self.phase, method, args))
    }

    fn action(&mut self, profile: &Profile<'_>, id: Value, action: Result<Action, Fault>) -> Step {
        let result = match action {
            Err(e) => Err(e),
            Ok(a @ Action::Initialized(_)) => {
                self.phase = profile.advance(self.phase, &a, true);
                let Action::Initialized(value) = a else {
                    unreachable!()
                };
                Ok(value)
            }
            Ok(Action::Shutdown) => {
                self.phase = Phase::Failed;
                Ok(Value::Null)
            }
            Ok(Action::Invoke(call)) => match call.method() {
                "subscribeEvents" if self.events.subscribed => Ok(Value::Null),
                "pollEvents" => self.events.drain(),
                _ => return Step::Invoke(id, call),
            },
        };
        Step::Emit(reply(id, result))
    }

    pub(crate) fn complete(
        &mut self,
        profile: &Profile<'_>,
        id: Value,
        call: Call,
        observation: Observation,
    ) -> Value {
        let result = match observation {
            Observation::Reply(result) => {
                let result = call.finish(result);
                if call.method() == "subscribeEvents" {
                    self.events.subscribed = result.is_ok();
                }
                self.phase = profile.advance(self.phase, &Action::Invoke(call), result.is_ok());
                result
            }
            Observation::Disconnected => {
                self.phase = Phase::Failed;
                let mut error = fault(-32000, "Provider disconnected");
                if call.spec.effect == Effect::Mutation {
                    error.data = Some(json!({"outcome":"unknown","retryable":false}));
                }
                Err(error)
            }
        };
        reply(id, result)
    }
}

#[cfg(test)]
mod tests;
