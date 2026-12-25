//! Serves Cursor user rules: upstream-first with an offline markdown cache.
//!
//! 每个请求先回放离线日志再尝试上游;上游成功时把结果写穿到本地镜像,
//! 上游不可达时降级为本地 md 存储并记录日志等待回放。
mod store;
mod sync;

use std::{future::Future, pin::Pin, sync::Arc};

use bytes::Bytes;
use prost::Message;

use crate::{config, cursor::protocol::connect, Result};

pub(crate) use store::{RuleRecord, RuleStore};

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseAddRequest {
    #[prost(string, tag = "1")]
    pub knowledge: String,
    #[prost(string, tag = "2")]
    pub title: String,
    #[prost(string, tag = "3")]
    pub git_origin: String,
    #[prost(string, optional, tag = "4")]
    pub composer_id: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseAddResponse {
    #[prost(bool, tag = "1")]
    pub success: bool,
    #[prost(string, tag = "2")]
    pub id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseListRequest {
    #[prost(int32, optional, tag = "1")]
    pub limit: Option<i32>,
    #[prost(string, optional, tag = "2")]
    pub git_origin: Option<String>,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseListResponse {
    #[prost(bool, tag = "1")]
    pub success: bool,
    #[prost(message, repeated, tag = "2")]
    pub all_results: Vec<KnowledgeBaseListItem>,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseListItem {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub knowledge: String,
    #[prost(string, tag = "3")]
    pub title: String,
    #[prost(string, tag = "4")]
    pub created_at: String,
    #[prost(bool, tag = "5")]
    pub is_generated: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseUpdateRequest {
    #[prost(string, tag = "1")]
    pub id: String,
    #[prost(string, tag = "2")]
    pub knowledge: String,
    #[prost(string, tag = "3")]
    pub title: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseUpdateResponse {
    #[prost(bool, tag = "1")]
    pub success: bool,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseRemoveRequest {
    #[prost(string, tag = "1")]
    pub id: String,
}

#[derive(Clone, PartialEq, Message)]
pub struct KnowledgeBaseRemoveResponse {
    #[prost(bool, tag = "1")]
    pub success: bool,
}

/// Result of a `KnowledgeService` operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KnowledgeOutcome<T> {
    /// Upstream handled the RPC and its 2xx body was mirrored into local state.
    Upstream(Bytes),
    /// Upstream was unavailable or rejected the call; served from local cache.
    Local(T),
}

/// Abstracts upstream RPC forwarding and offline journal replay so
/// `KnowledgeService` stays independent of HTTP/proxy transport details.
pub trait KnowledgeUpstream: Send + Sync {
    /// Forwards the current KnowledgeBase RPC to upstream.
    /// Returns `Some(body)` on 2xx, or `None` when unreachable or rejected.
    fn forward_current(&self) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + '_>>;

    /// Replays a queued offline mutation to `path` with raw protobuf `payload`.
    /// Returns `Some(body)` on 2xx, or `None` when unreachable or rejected.
    fn replay_unary<'a>(
        &'a self,
        path: &'static str,
        payload: Vec<u8>,
    ) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + 'a>>;
}

/// 规则存储与并发锁;串行化离线日志回放与本地 markdown 缓存读写。
#[derive(Clone)]
pub struct KnowledgeService {
    inner: Arc<Inner>,
}

struct Inner {
    store: RuleStore,
    lock: tokio::sync::Mutex<()>,
}

impl KnowledgeService {
    pub fn managed() -> Result<Self> {
        Self::with_root(config::managed_data_dir()?.join("rules"))
    }

    /// 指定存储根目录构造;managed() 与集成测试共用。
    pub fn with_root(root: std::path::PathBuf) -> Result<Self> {
        Ok(Self {
            inner: Arc::new(Inner {
                store: RuleStore::open(root)?,
                lock: tokio::sync::Mutex::new(()),
            }),
        })
    }

    pub async fn add(
        &self,
        upstream: &dyn KnowledgeUpstream,
        message: KnowledgeBaseAddRequest,
    ) -> Result<KnowledgeOutcome<KnowledgeBaseAddResponse>> {
        let _guard = self.inner.lock.lock().await;
        let store = &self.inner.store;

        if sync::replay(upstream, store).await? {
            if let Some(body) = upstream.forward_current().await {
                if let Ok(reply) = connect::decode_unary::<KnowledgeBaseAddResponse>(&body) {
                    if reply.success && !reply.id.is_empty() {
                        store.upsert(&RuleRecord {
                            id: reply.id,
                            knowledge: message.knowledge,
                            title: message.title,
                            created_at: now(),
                            is_generated: false,
                            git_origin: message.git_origin,
                        })?;
                    }
                }
                return Ok(KnowledgeOutcome::Upstream(body));
            }
        }

        let id = format!("{}{}", store::LOCAL_ID_PREFIX, uuid::Uuid::new_v4());
        store.upsert(&RuleRecord {
            id: id.clone(),
            knowledge: message.knowledge,
            title: message.title,
            created_at: now(),
            is_generated: false,
            git_origin: message.git_origin,
        })?;
        store.record_add(&id)?;
        Ok(KnowledgeOutcome::Local(KnowledgeBaseAddResponse {
            success: true,
            id,
        }))
    }

    pub async fn list(
        &self,
        upstream: &dyn KnowledgeUpstream,
        message: KnowledgeBaseListRequest,
    ) -> Result<KnowledgeOutcome<KnowledgeBaseListResponse>> {
        let _guard = self.inner.lock.lock().await;
        let store = &self.inner.store;
        let git_origin = message.git_origin.unwrap_or_default();

        if sync::replay(upstream, store).await? {
            if let Some(body) = upstream.forward_current().await {
                if let Ok(reply) = connect::decode_unary::<KnowledgeBaseListResponse>(&body) {
                    // 带 git_origin 过滤的列表只是子集,整体覆盖会误删其他规则。
                    if reply.success && git_origin.is_empty() {
                        sync::mirror(store, reply.all_results)?;
                    }
                }
                return Ok(KnowledgeOutcome::Upstream(body));
            }
        }

        let mut records = store.list()?;
        if !git_origin.is_empty() {
            records.retain(|record| record.git_origin == git_origin);
        }
        if let Some(limit) = message.limit {
            if limit >= 0 {
                records.truncate(limit as usize);
            }
        }
        Ok(KnowledgeOutcome::Local(KnowledgeBaseListResponse {
            success: true,
            all_results: records
                .into_iter()
                .map(|record| KnowledgeBaseListItem {
                    id: record.id,
                    knowledge: record.knowledge,
                    title: record.title,
                    created_at: record.created_at,
                    is_generated: record.is_generated,
                })
                .collect(),
        }))
    }

    pub async fn update(
        &self,
        upstream: &dyn KnowledgeUpstream,
        message: KnowledgeBaseUpdateRequest,
    ) -> Result<KnowledgeOutcome<KnowledgeBaseUpdateResponse>> {
        let _guard = self.inner.lock.lock().await;
        let store = &self.inner.store;

        if sync::replay(upstream, store).await? {
            if let Some(body) = upstream.forward_current().await {
                if let Ok(reply) = connect::decode_unary::<KnowledgeBaseUpdateResponse>(&body) {
                    if reply.success {
                        let existing = store.get(&message.id)?;
                        store.upsert(&RuleRecord {
                            id: message.id,
                            knowledge: message.knowledge,
                            title: message.title,
                            created_at: existing
                                .as_ref()
                                .map_or_else(now, |record| record.created_at.clone()),
                            is_generated: existing
                                .as_ref()
                                .is_some_and(|record| record.is_generated),
                            git_origin: existing
                                .map(|record| record.git_origin)
                                .unwrap_or_default(),
                        })?;
                    }
                }
                return Ok(KnowledgeOutcome::Upstream(body));
            }
        }

        let Some(mut record) = store.get(&message.id)? else {
            return Ok(KnowledgeOutcome::Local(KnowledgeBaseUpdateResponse {
                success: false,
            }));
        };
        record.knowledge = message.knowledge;
        record.title = message.title;
        store.upsert(&record)?;
        store.record_update(&message.id)?;
        Ok(KnowledgeOutcome::Local(KnowledgeBaseUpdateResponse {
            success: true,
        }))
    }

    pub async fn remove(
        &self,
        upstream: &dyn KnowledgeUpstream,
        message: KnowledgeBaseRemoveRequest,
    ) -> Result<KnowledgeOutcome<KnowledgeBaseRemoveResponse>> {
        let _guard = self.inner.lock.lock().await;
        let store = &self.inner.store;

        if sync::replay(upstream, store).await? {
            if let Some(body) = upstream.forward_current().await {
                if let Ok(reply) = connect::decode_unary::<KnowledgeBaseRemoveResponse>(&body) {
                    if reply.success {
                        store.remove(&message.id)?;
                    }
                }
                return Ok(KnowledgeOutcome::Upstream(body));
            }
        }

        store.remove(&message.id)?;
        store.record_remove(&message.id)?;
        Ok(KnowledgeOutcome::Local(KnowledgeBaseRemoveResponse {
            success: true,
        }))
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[cfg(test)]
mod tests {
    use parking_lot::Mutex;

    use super::*;
    use crate::cursor::routes::KNOWLEDGE_BASE_ADD_PATH;

    struct OfflineUpstream;

    impl KnowledgeUpstream for OfflineUpstream {
        fn forward_current(&self) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + '_>> {
            Box::pin(async { None })
        }

        fn replay_unary<'a>(
            &'a self,
            _path: &'static str,
            _payload: Vec<u8>,
        ) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + 'a>> {
            Box::pin(async { None })
        }
    }

    struct ReplayingUpstream {
        replayed_paths: Mutex<Vec<&'static str>>,
        replay_reply: Bytes,
        forward_reply: Bytes,
    }

    impl KnowledgeUpstream for ReplayingUpstream {
        fn forward_current(&self) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + '_>> {
            let reply = self.forward_reply.clone();
            Box::pin(async move { Some(reply) })
        }

        fn replay_unary<'a>(
            &'a self,
            path: &'static str,
            _payload: Vec<u8>,
        ) -> Pin<Box<dyn Future<Output = Option<Bytes>> + Send + 'a>> {
            self.replayed_paths.lock().push(path);
            let reply = self.replay_reply.clone();
            Box::pin(async move { Some(reply) })
        }
    }

    #[tokio::test]
    async fn offline_crud_and_online_replay_promote_local_rules() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("rules");
        let service = KnowledgeService::with_root(root.clone()).unwrap();

        let KnowledgeOutcome::Local(added) = service
            .add(
                &OfflineUpstream,
                KnowledgeBaseAddRequest {
                    knowledge: "write concise rust".into(),
                    title: "rust style".into(),
                    git_origin: String::new(),
                    composer_id: None,
                },
            )
            .await
            .unwrap()
        else {
            panic!("expected local fallback add");
        };
        assert!(added.success);
        assert!(added.id.starts_with(store::LOCAL_ID_PREFIX));

        let upstream = ReplayingUpstream {
            replayed_paths: Mutex::new(Vec::new()),
            replay_reply: Bytes::from(
                KnowledgeBaseAddResponse {
                    success: true,
                    id: "42".into(),
                }
                .encode_to_vec(),
            ),
            forward_reply: Bytes::from(
                KnowledgeBaseListResponse {
                    success: true,
                    all_results: vec![KnowledgeBaseListItem {
                        id: "42".into(),
                        knowledge: "write concise rust".into(),
                        title: "rust style".into(),
                        created_at: now(),
                        is_generated: false,
                    }],
                }
                .encode_to_vec(),
            ),
        };

        let outcome = service
            .list(
                &upstream,
                KnowledgeBaseListRequest {
                    limit: Some(10),
                    git_origin: None,
                },
            )
            .await
            .unwrap();
        assert!(matches!(outcome, KnowledgeOutcome::Upstream(_)));
        assert_eq!(
            *upstream.replayed_paths.lock(),
            vec![KNOWLEDGE_BASE_ADD_PATH]
        );
        assert!(root.join("42.md").exists());
        assert!(!root.join(format!("{}.md", added.id)).exists());
    }
}
