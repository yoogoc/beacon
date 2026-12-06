//! Connections outlive tabs and windows. One in-flight connection per context;
//! disconnect/reconnect notifications reach every workspace.
use crate::bridge::Bridge;
use beacon_kube::{ClusterId, ClusterSession, connection::ConnectionOptions};
use gpui_kit::*;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

pub(crate) struct SharedConnections(pub Entity<Connections>);
impl Global for SharedConnections {}

#[derive(Clone)]
pub(crate) struct Changed(pub ClusterId);

#[derive(Default)]
pub(crate) struct Connections {
    pub sessions: HashMap<ClusterId, Arc<ClusterSession>>,
    pub disconnected: HashSet<ClusterId>,
    pub errors: HashMap<ClusterId, String>,
    next_attempt: u64,
    pending: HashMap<ClusterId, (u64, Task<()>)>,
}
impl EventEmitter<Changed> for Connections {}

impl Connections {
    pub fn connecting(&self, id: &ClusterId) -> bool {
        self.pending.contains_key(id)
    }

    pub fn pending_attempt(&self, id: &ClusterId) -> Option<u64> {
        self.pending.get(id).map(|(attempt, _)| *attempt)
    }

    pub fn disconnect(&mut self, id: &ClusterId, cx: &mut Context<Self>) {
        self.pending.remove(id);
        self.errors.remove(id);
        self.disconnected.insert(id.clone());
        if let Some(session) = self.sessions.remove(id) {
            session.disconnect();
        }
        tracing::info!(context = %id, "manually disconnected cluster in all workspaces");
        cx.emit(Changed(id.clone()));
        cx.notify();
    }

    pub fn connect(&mut self, id: ClusterId, options: ConnectionOptions, cx: &mut Context<Self>) {
        if self.sessions.contains_key(&id)
            || self.pending.contains_key(&id)
            || self.disconnected.contains(&id)
        {
            return;
        }
        self.errors.remove(&id);
        let config = crate::sources::store(cx)
            .read(cx)
            .catalog
            .targets
            .get(&id)
            .cloned();
        let Some(config) = config else {
            self.errors.insert(id.clone(), "This context is no longer available from an enabled kubeconfig source. Check Kubeconfig sources before reconnecting.".into());
            cx.emit(Changed(id));
            cx.notify();
            return;
        };
        tracing::info!(context = %id, "connecting shared cluster session");
        let attempt = self.next_attempt;
        self.next_attempt += 1;
        let target = id.clone();
        let connecting = Bridge::global(cx).run_cancellable(async move {
            ClusterSession::connect_config(
                target,
                config.context,
                (*config.config).clone(),
                options,
            )
            .await
        });
        let task_id = id.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = connecting.result().await;
            let _ = this.update(cx, |state, cx| {
                if state.pending_attempt(&task_id) != Some(attempt) {
                    return;
                }
                state.pending.remove(&task_id);
                match result {
                    Ok(Ok(session)) => {
                        state.sessions.insert(task_id.clone(), Arc::new(session));
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(context = %task_id, %error, "could not connect");
                        state.errors.insert(task_id.clone(), error.to_string());
                    }
                    Err(error) => {
                        tracing::error!(context = %task_id, %error, "the connect task failed");
                        state.errors.insert(task_id.clone(), error.to_string());
                    }
                }
                cx.emit(Changed(task_id.clone()));
                cx.notify();
            });
        });
        self.pending.insert(id.clone(), (attempt, task));
        cx.emit(Changed(id));
        cx.notify();
    }
}
