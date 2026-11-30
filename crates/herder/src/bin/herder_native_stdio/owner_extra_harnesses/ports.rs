//! Read ports for explicitly selected additional harness profiles.
#[path = "../../../adapters/acp/mod.rs"]
pub mod acp;
#[path = "../../../adapters/external/mod.rs"]
pub mod external;
#[path = "../../../adapters/fast_agent/mod.rs"]
pub mod fast_agent;
#[path = "../../../adapters/hermes/mod.rs"]
pub mod hermes;
#[path = "../../../adapters/minimax_code/mod.rs"]
pub mod minimax_code;
#[path = "../../../adapters/qoder/mod.rs"]
pub mod qoder;
#[path = "../../../adapters/acp/stdio.rs"]
mod stdio;

use herder::{
    application::scoped_stop::mcp_read::ScopedMessageReader,
    domain::address::{InstanceRef, SessionAddress},
};
use serde_json::Value;
use std::{path::PathBuf, process::Command, time::Duration};

/// Trusted owner selects the executable, cwd, environment and profile once.
/// Request arguments never choose the account, command or filesystem root.
pub enum Profile {
    Acp {
        profile: String,
        cwd: PathBuf,
        command: Command,
    },
    QoderArchive {
        directory: PathBuf,
    },
    FastAgent {
        home: PathBuf,
    },
    Hermes {
        command: Command,
    },
    MiniMaxStore {
        sessions: PathBuf,
    },
    External(herder::adapters::ahap::AhapConfig),
}

pub struct BoundMessages(Box<dyn ScopedMessageReader>);

impl BoundMessages {
    pub fn open(
        instance: InstanceRef,
        selected: Option<Profile>,
        timeout: Duration,
    ) -> Result<Option<Self>, ()> {
        let Some(profile) = selected else {
            return Ok(None);
        };
        let reader: Box<dyn ScopedMessageReader> = match profile {
            Profile::Acp {
                profile,
                cwd,
                command,
            } => Box::new(acp::AcpReader::open(
                instance, profile, cwd, command, timeout,
            )?),
            Profile::QoderArchive { directory } if directory.is_dir() => {
                Box::new(qoder::QoderReader {
                    instance,
                    profile: directory,
                })
            }
            Profile::FastAgent { home } if home.is_dir() => {
                Box::new(fast_agent::FastAgentReader { instance, home })
            }
            Profile::Hermes { command } => {
                Box::new(hermes::HermesReader::open(instance, command, timeout)?)
            }
            Profile::MiniMaxStore { sessions } if sessions.is_dir() => {
                Box::new(minimax_code::StoredMessages { instance, sessions })
            }
            Profile::External(config) => {
                let Some(reader) = external::ExternalMessages::configured(instance, Some(config))
                    .map_err(|_| ())?
                else {
                    return Ok(None);
                };
                Box::new(reader)
            }
            _ => return Err(()),
        };
        Ok(Some(Self(reader)))
    }
}

impl ScopedMessageReader for BoundMessages {
    fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
        self.0.read_messages(address)
    }
}
