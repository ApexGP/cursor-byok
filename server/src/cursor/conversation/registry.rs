//! Maps conversation IDs to active conversation runtimes.

use std::{collections::HashMap, sync::Arc};

use tokio::sync::{mpsc, Mutex, Notify};
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        goal::{ComposerGoalReader, NoopComposerGoalReader},
        prompting::PromptCompiler,
        tools::subagent_models::SubagentModelRegistry,
        transport::TransportHandle,
    },
    model::{ConversationId, RunId},
    network::NetworkClients,
    provider::Provider,
    run::{CommandResult, RunHandle},
    search::WebCache,
    store::Store,
};

use super::{CompiledMessages, MessageDelivery, PendingMessages, TransportCommand};

#[derive(Clone)]
pub struct ConversationRegistry {
    inner: Arc<RegistryInner>,
}

#[derive(Clone)]
pub(crate) struct ConversationDependencies {
    pub store: Store,
    pub provider: Arc<dyn Provider>,
    pub compiler: PromptCompiler,
    pub web_cache: WebCache,
    /// 本地 rules 服务的 md 存储目录;编译请求上下文时合并其中的规则。
    pub local_rules_dir: Option<std::path::PathBuf>,
    /// Task call id -> parent-selected subagent model variant.
    pub subagent_models: SubagentModelRegistry,
    /// Reads persisted goal edits/clears from Cursor's composer cache.
    pub composer_goals: Arc<dyn ComposerGoalReader>,
    pub clients: NetworkClients,
}

struct RegistryInner {
    current: Mutex<HashMap<ConversationId, ActiveRun>>,
    pending: Mutex<HashMap<ConversationId, PendingMessages>>,
    changed: Notify,
    pub dependencies: ConversationDependencies,
}

#[derive(Clone)]
struct ActiveRun {
    run_id: RunId,
    handle: RunHandle,
    superseded: CancellationToken,
    finished: CancellationToken,
}

impl ConversationRegistry {
    pub fn new(
        store: Store,
        provider: Arc<dyn Provider>,
        compiler: PromptCompiler,
        web_cache: WebCache,
        local_rules_dir: Option<std::path::PathBuf>,
    ) -> Self {
        let clients = NetworkClients::new(store.clone());
        Self::with_composer_goals(
            store,
            provider,
            compiler,
            web_cache,
            local_rules_dir,
            Arc::new(NoopComposerGoalReader),
            clients,
        )
    }

    pub fn with_composer_goals(
        store: Store,
        provider: Arc<dyn Provider>,
        compiler: PromptCompiler,
        web_cache: WebCache,
        local_rules_dir: Option<std::path::PathBuf>,
        composer_goals: Arc<dyn ComposerGoalReader>,
        clients: NetworkClients,
    ) -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                current: Mutex::new(HashMap::new()),
                pending: Mutex::new(HashMap::new()),
                changed: Notify::new(),
                dependencies: ConversationDependencies {
                    store,
                    provider,
                    compiler,
                    web_cache,
                    local_rules_dir,
                    subagent_models: SubagentModelRegistry::default(),
                    composer_goals,
                    clients,
                },
            }),
        }
    }

    pub(crate) fn dependencies(&self) -> &ConversationDependencies {
        &self.inner.dependencies
    }

    pub(crate) fn bind_transport(
        &self,
        handle: TransportHandle,
        receiver: mpsc::Receiver<TransportCommand>,
    ) {
        super::ConversationRuntime::spawn(self.clone(), handle, receiver);
    }

    /// Claims active conversation ownership for `run_id` across all transports.
    ///
    /// If another run currently owns `conversation_id`, this cancels it and
    /// waits for its `finished` token before returning so at most one
    /// `RunEngine` can ever own SQLite conversation state at a time.
    /// Waiting on `previous.finished` unconditionally also preserves
    /// transitivity across chained replacements (`A -> B -> C`): `B` does not
    /// signal its own `finished` until `A` has exited.
    pub(crate) async fn activate(
        &self,
        conversation_id: ConversationId,
        run_id: RunId,
        handle: RunHandle,
        superseded: CancellationToken,
        finished: CancellationToken,
    ) -> bool {
        let previous = {
            let mut current = self.inner.current.lock().await;
            if superseded.is_cancelled() {
                return false;
            }
            current.insert(
                conversation_id.clone(),
                ActiveRun {
                    run_id: run_id.clone(),
                    handle,
                    superseded: superseded.clone(),
                    finished,
                },
            )
        };
        if let Some(previous) = previous.filter(|previous| previous.run_id != run_id) {
            previous.superseded.cancel();
            previous.handle.cancel();
            previous.finished.cancelled().await;
        }
        if superseded.is_cancelled() {
            self.release(&conversation_id, &run_id).await;
            return false;
        }
        true
    }

    /// Atomically activates a run for queued pending messages only when no
    /// other run currently owns `conversation_id`.
    ///
    /// Used by `BackgroundTaskCompletionAction` so concurrent background
    /// completions waking from `RunClosing` / `RunEnded` coalesce into one
    /// run instead of superseding each other.
    pub(crate) async fn activate_if_idle_with_pending(
        &self,
        conversation_id: ConversationId,
        run_id: RunId,
        handle: RunHandle,
        superseded: CancellationToken,
        finished: CancellationToken,
    ) -> Option<Vec<CompiledMessages>> {
        loop {
            let changed = self.inner.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            {
                let mut current = self.inner.current.lock().await;
                let mut pending = self.inner.pending.lock().await;
                if superseded.is_cancelled() {
                    return None;
                }
                if !pending.contains_key(&conversation_id) {
                    return None;
                }
                if let std::collections::hash_map::Entry::Vacant(slot) =
                    current.entry(conversation_id.clone())
                {
                    let messages = pending
                        .remove(&conversation_id)
                        .map(|mut queue| queue.drain().collect::<Vec<_>>())
                        .unwrap_or_default();
                    if messages.is_empty() {
                        return None;
                    }
                    slot.insert(ActiveRun {
                        run_id,
                        handle,
                        superseded,
                        finished,
                    });
                    drop(pending);
                    drop(current);
                    self.inner.changed.notify_waiters();
                    return Some(messages);
                }
            }
            tokio::select! {
                biased;
                _ = superseded.cancelled() => return None,
                _ = changed => {}
            }
        }
    }

    pub async fn deliver(
        &self,
        conversation_id: &ConversationId,
        compiled: CompiledMessages,
    ) -> CommandResult {
        if compiled.delivery == MessageDelivery::Ignore {
            return CommandResult::Applied;
        }
        let active = {
            let current = self.inner.current.lock().await;
            match current.get(conversation_id).cloned() {
                Some(active) => active,
                None => {
                    self.inner
                        .pending
                        .lock()
                        .await
                        .entry(conversation_id.clone())
                        .or_default()
                        .push(compiled);
                    return CommandResult::RunEnded;
                }
            }
        };
        if compiled
            .target_run_id
            .as_ref()
            .is_some_and(|target| target != &active.run_id)
        {
            return CommandResult::StaleTarget;
        }
        let pending = compiled.clone();
        let result = match compiled.delivery {
            MessageDelivery::Ignore => CommandResult::Applied,
            MessageDelivery::InsertMessages => {
                active
                    .handle
                    .insert_messages(compiled.event_id, compiled.messages)
                    .await
            }
            MessageDelivery::BreakMessages => {
                active
                    .handle
                    .break_messages(compiled.event_id, compiled.messages)
                    .await
            }
        };
        if matches!(result, CommandResult::RunClosing | CommandResult::RunEnded) {
            self.inner
                .pending
                .lock()
                .await
                .entry(conversation_id.clone())
                .or_default()
                .push(pending);
        }
        result
    }

    pub(crate) async fn release(&self, conversation_id: &ConversationId, run_id: &RunId) {
        let mut current = self.inner.current.lock().await;
        if current
            .get(conversation_id)
            .is_some_and(|run| &run.run_id == run_id)
        {
            current.remove(conversation_id);
            self.inner.changed.notify_waiters();
        }
    }

    pub(crate) async fn wait_until_idle(&self, conversation_id: &ConversationId) {
        loop {
            let changed = self.inner.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if !self
                .inner
                .current
                .lock()
                .await
                .contains_key(conversation_id)
            {
                return;
            }
            changed.await;
        }
    }

    pub(crate) async fn take_pending(
        &self,
        conversation_id: &ConversationId,
    ) -> Vec<CompiledMessages> {
        let drained = self
            .inner
            .pending
            .lock()
            .await
            .remove(conversation_id)
            .map(|mut pending| pending.drain().collect::<Vec<_>>())
            .unwrap_or_default();
        if !drained.is_empty() {
            self.inner.changed.notify_waiters();
        }
        drained
    }

    pub async fn shutdown(&self) {
        let current = std::mem::take(&mut *self.inner.current.lock().await);
        for active in current.into_values() {
            active.superseded.cancel();
            active.handle.cancel();
        }
        self.inner.changed.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cursor::prompting::{PromptAssets, PromptCompiler},
        model::ModelInvocation,
        provider::{Provider, ProviderStream},
        run,
    };

    struct NoopProvider;
    impl Provider for NoopProvider {
        fn stream(
            &self,
            _invocation: ModelInvocation,
            _cancellation: CancellationToken,
        ) -> ProviderStream {
            Box::pin(futures_util::stream::pending())
        }
    }

    async fn test_registry() -> (ConversationRegistry, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!("sqlite://{}", dir.path().join("reg.db").display()))
            .await
            .unwrap();
        let assets = PromptAssets::load(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("prompt/cursor")
                .as_path(),
        )
        .unwrap();
        let registry = ConversationRegistry::new(
            store,
            Arc::new(NoopProvider),
            PromptCompiler::new(assets),
            WebCache::default(),
            None,
        );
        (registry, dir)
    }

    #[tokio::test]
    async fn chained_activate_waits_for_original_owner_before_releasing_final_owner() {
        let (registry, _dir) = test_registry().await;
        let conv = ConversationId::new("chain-conv");

        let (_port_a, _sess_a, handle_a) = run::channel(RunId::new("run-a"), 8);
        let sup_a = CancellationToken::new();
        let fin_a = CancellationToken::new();
        assert!(
            registry
                .activate(
                    conv.clone(),
                    RunId::new("run-a"),
                    handle_a.clone(),
                    sup_a.clone(),
                    fin_a.clone(),
                )
                .await
        );

        let (_port_b, _sess_b, handle_b) = run::channel(RunId::new("run-b"), 8);
        let sup_b = CancellationToken::new();
        let fin_b = CancellationToken::new();
        let reg_b = registry.clone();
        let conv_b = conv.clone();
        let fin_b_task = fin_b.clone();
        let sup_b_task = sup_b.clone();
        let task_b = tokio::spawn(async move {
            let acquired = reg_b
                .activate(
                    conv_b,
                    RunId::new("run-b"),
                    handle_b,
                    sup_b_task,
                    fin_b_task.clone(),
                )
                .await;
            fin_b_task.cancel();
            acquired
        });
        // Wait until B has superseded A.
        sup_a.cancelled().await;
        assert!(handle_a.cancellation().is_cancelled());

        let (_port_c, _sess_c, handle_c) = run::channel(RunId::new("run-c"), 8);
        let sup_c = CancellationToken::new();
        let fin_c = CancellationToken::new();
        let reg_c = registry.clone();
        let conv_c = conv.clone();
        let task_c = tokio::spawn(async move {
            reg_c
                .activate(conv_c, RunId::new("run-c"), handle_c, sup_c, fin_c)
                .await
        });
        // Wait until C has superseded B.
        sup_b.cancelled().await;

        // While A has NOT finished yet, neither B nor C may finish activating!
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        assert!(
            !fin_b.is_cancelled(),
            "B must not signal finished while A is live"
        );
        assert!(
            !task_c.is_finished(),
            "C must not acquire ownership while A is live"
        );

        // Now A finishes -> B exits with false (never running), then C acquires ownership.
        fin_a.cancel();
        assert!(!task_b.await.unwrap());
        assert!(task_c.await.unwrap());
    }
}
