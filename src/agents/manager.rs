use super::{
    backend::{AgentBackend, Command, Emitter, Handle, Launch},
    codex::{CodexBackend, CodexMode},
    events::Event,
    protocol::AcpBackend,
};
use anyhow::{Result, bail};
use std::{collections::HashMap, sync::Arc};
use tokio::{runtime::Handle as Runtime, sync::mpsc, task::JoinHandle};
use tokio_util::sync::CancellationToken;

struct Connection {
    commands: mpsc::Sender<Command>,
    profile: String,
    stop: CancellationToken,
    task: JoinHandle<()>,
}

pub struct AgentManager {
    runtime: Runtime,
    wake: Arc<dyn Fn() + Send + Sync>,
    events: mpsc::Sender<(u64, Event)>,
    pub rx: mpsc::Receiver<(u64, Event)>,
    connections: HashMap<u64, Connection>,
}

impl AgentManager {
    pub fn new(runtime: Runtime, wake: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (events, rx) = mpsc::channel(128);
        Self {
            runtime,
            wake,
            events,
            rx,
            connections: HashMap::new(),
        }
    }

    pub fn start(&mut self, id: u64, launch: Launch) -> Result<()> {
        self.start_backend(id, launch, false, None)
    }

    pub fn start_backend(
        &mut self,
        id: u64,
        launch: Launch,
        codex: bool,
        lease: Option<std::fs::File>,
    ) -> Result<()> {
        let backend: &dyn AgentBackend = if codex {
            &CodexBackend(CodexMode::Conversation, Vec::new())
        } else {
            &AcpBackend
        };
        self.start_with(id, launch, backend, lease)
    }

    pub fn start_codex_account(
        &mut self,
        id: u64,
        launch: Launch,
        mode: CodexMode,
        lease: Option<std::fs::File>,
    ) -> Result<()> {
        self.start_with(id, launch, &CodexBackend(mode, Vec::new()), lease)
    }

    pub fn start_codex_conversation(
        &mut self,
        id: u64,
        launch: Launch,
        initial_settings: Vec<(String, serde_json::Value)>,
        lease: Option<std::fs::File>,
    ) -> Result<()> {
        self.start_with(
            id,
            launch,
            &CodexBackend(CodexMode::Conversation, initial_settings),
            lease,
        )
    }

    fn start_with(
        &mut self,
        id: u64,
        launch: Launch,
        backend: &dyn AgentBackend,
        lease: Option<std::fs::File>,
    ) -> Result<()> {
        self.connections
            .retain(|_, connection| !connection.task.is_finished());
        if self.connections.contains_key(&id) {
            bail!("The agent is still closing");
        }
        if self.connections.len() >= 4 {
            bail!("Close an idle conversation before starting another agent");
        }
        let (commands, receiver) = mpsc::channel(12);
        let stop = CancellationToken::new();
        let events = Emitter {
            id,
            tx: self.events.clone(),
            wake: self.wake.clone(),
        };
        let profile = launch.spec.id.clone();
        let run = backend.run(
            launch,
            Handle {
                commands: receiver,
                cancel: stop.clone(),
                events,
            },
        );
        let task = self.runtime.spawn(async move {
            let _lease = lease;
            run.await;
        });
        self.connections.insert(
            id,
            Connection {
                profile,
                commands,
                stop,
                task,
            },
        );
        Ok(())
    }

    pub fn send(&self, id: u64, command: Command) -> Result<()> {
        let Some(connection) = self.connections.get(&id) else {
            bail!("Agent is disconnected");
        };
        connection
            .commands
            .try_send(command)
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => {
                    anyhow::anyhow!("Agent command queue is full")
                }
                mpsc::error::TrySendError::Closed(_) => anyhow::anyhow!("Agent is disconnected"),
            })
    }

    pub fn close(&self, id: u64) {
        if let Some(connection) = self.connections.get(&id) {
            connection.stop.cancel();
        }
    }

    pub fn connection_running(&self, id: u64) -> bool {
        self.connections
            .get(&id)
            .is_some_and(|connection| !connection.task.is_finished())
    }

    pub fn profile_running(&self, profile: &str) -> bool {
        self.connections
            .values()
            .any(|connection| connection.profile == profile && !connection.task.is_finished())
    }

    pub fn close_profile(&self, profile: &str) {
        for connection in self
            .connections
            .values()
            .filter(|connection| connection.profile == profile)
        {
            connection.stop.cancel();
        }
    }

    pub fn close_all(&self) {
        for connection in self.connections.values() {
            connection.stop.cancel();
        }
    }

    pub fn shutdown(&mut self) {
        self.close_all();
        self.rx.close();
        self.runtime.block_on(async {
            for (_, connection) in self.connections.drain() {
                let mut task = connection.task;
                if tokio::time::timeout(std::time::Duration::from_secs(3), &mut task)
                    .await
                    .is_err()
                {
                    task.abort();
                    let _ = task.await;
                }
            }
        });
    }
}

impl Drop for AgentManager {
    fn drop(&mut self) {
        self.close_all();
    }
}
