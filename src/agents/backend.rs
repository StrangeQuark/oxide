use super::events::Event;
use crate::{config::AgentSpec, workspace::Workspace};
use futures::future::BoxFuture;
use std::{path::PathBuf, sync::Arc, time::Duration};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

#[derive(Clone)]
pub enum Attachment {
    Text {
        label: String,
        path: Option<PathBuf>,
        text: String,
    },
    Image {
        label: String,
        mime: String,
        data: Vec<u8>,
    },
}

pub enum Command {
    Prompt {
        text: String,
        attachments: Vec<Attachment>,
    },
    Stop,
    CodexCommand(String),
    CodexFeedback {
        text: String,
        classification: &'static str,
        include_logs: bool,
    },
    Authenticate(String),
    SignOut,
    Fork,
    Setting {
        id: String,
        value: serde_json::Value,
    },
    History(Option<String>),
    Delete(String),
}

pub struct Launch {
    pub spec: AgentSpec,
    pub workspace: Workspace,
    pub restore: Option<String>,
    pub idle: Option<Duration>,
    pub terminal_auth: bool,
}

pub struct Handle {
    pub commands: mpsc::Receiver<Command>,
    pub cancel: CancellationToken,
    pub events: Emitter,
}

#[derive(Clone)]
pub struct Emitter {
    pub id: u64,
    pub tx: mpsc::Sender<(u64, Event)>,
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

impl Emitter {
    pub async fn send(&self, event: Event) {
        let queued = self.tx.send((self.id, event)).await.is_ok();
        if queued {
            (self.wake)();
        }
    }
}

pub trait AgentBackend: Send + Sync {
    fn run(&self, launch: Launch, handle: Handle) -> BoxFuture<'static, ()>;
}
