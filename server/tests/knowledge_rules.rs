//! Verifies KnowledgeBase rules CRUD falls back to local markdown storage
//! when the Cursor upstream is unreachable or rejects the request.
#[path = "support/fake_provider.rs"]
mod fake_provider;
#[path = "support/fixtures.rs"]
mod fixtures;

use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

use axum::{
    body::{to_bytes, Body},
    http::{header, Request, Response, StatusCode},
};
use bytes::Bytes;
use cursor_server::{
    api::cursor::{self, proxy::CursorProxy, CursorApiState},
    cursor::{
        prompting::{PromptAssets, PromptCompiler},
        routes,
        services::{
            auth::DefaultCursorAuthInspector,
            catalog_cache::CatalogCache,
            knowledge::{
                KnowledgeBaseAddRequest, KnowledgeBaseListRequest, KnowledgeBaseRemoveRequest,
                KnowledgeBaseUpdateRequest, KnowledgeOutcome, KnowledgeService, KnowledgeUpstream,
            },
        },
        transport::TransportRegistry,
    },
    network::NetworkClients,
};
use prost::Message;
use tower::ServiceExt;

// 测试侧的镜像消息定义,同时充当 wire 兼容性检查。
#[derive(Clone, PartialEq, Message)]
struct AddRequest {
    #[prost(string, tag = "1")]
    knowledge: String,
    #[prost(string, tag = "2")]
    title: String,
    #[prost(string, tag = "3")]
    git_origin: String,
}

#[derive(Clone, PartialEq, Message)]
struct AddResponse {
    #[prost(bool, tag = "1")]
    success: bool,
    #[prost(string, tag = "2")]
    id: String,
}

#[derive(Clone, PartialEq, Message)]
struct ListRequest {
    #[prost(int32, optional, tag = "1")]
    limit: Option<i32>,
}

#[derive(Clone, PartialEq, Message)]
struct ListResponse {
    #[prost(bool, tag = "1")]
    success: bool,
    #[prost(message, repeated, tag = "2")]
    all_results: Vec<ListItem>,
}

#[derive(Clone, PartialEq, Message)]
struct ListItem {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    knowledge: String,
    #[prost(string, tag = "3")]
    title: String,
    #[prost(string, tag = "4")]
    created_at: String,
    #[prost(bool, tag = "5")]
    is_generated: bool,
}

#[derive(Clone, PartialEq, Message)]
struct UpdateRequest {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    knowledge: String,
    #[prost(string, tag = "3")]
    title: String,
}

#[derive(Clone, PartialEq, Message)]
struct UpdateResponse {
    #[prost(bool, tag = "1")]
    success: bool,
}

#[derive(Clone, PartialEq, Message)]
struct RemoveRequest {
    #[prost(string, tag = "1")]
    id: String,
}

#[derive(Clone, PartialEq, Message)]
struct RemoveResponse {
    #[prost(bool, tag = "1")]
    success: bool,
}

fn proto_request(path: &str, message: &impl Message) -> Request<Body> {
    Request::post(path)
        .header(header::CONTENT_TYPE, "application/proto")
        .body(Body::from(message.encode_to_vec()))
        .unwrap()
}

async fn decode<M: Message + Default>(response: Response<Body>) -> M {
    assert_eq!(response.status(), StatusCode::OK);
    let body = to_bytes(response.into_body(), 64 * 1024).await.unwrap();
    M::decode(body.as_ref()).unwrap()
}

fn knowledge_router(store: cursor_server::store::Store, rules_root: PathBuf) -> axum::Router {
    let assets = PromptAssets::load(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("prompt/cursor")
            .as_path(),
    )
    .unwrap();
    let clients = NetworkClients::new(store.clone());
    let registry = TransportRegistry::new(
        store,
        Arc::new(fake_provider::FakeProvider::default()),
        PromptCompiler::new(assets),
    );
    let state = CursorApiState::new(
        registry,
        CursorProxy::cursor(clients),
        KnowledgeService::with_root(rules_root).unwrap(),
        CatalogCache::in_memory(),
        Arc::new(DefaultCursorAuthInspector),
    );
    cursor::router(state)
}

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

/// 无凭据请求上游必然失败(网络错误或 401),四个接口全部走本地降级,
/// 覆盖路由接线、wire 编解码、md 持久化、离线日志压缩与增删改查闭环。
#[tokio::test]
async fn offline_crud_round_trip_persists_markdown() {
    let (_store_dir, store) = fixtures::temp_store().await;
    let rules_dir = tempfile::tempdir().unwrap();
    let rules_root = rules_dir.path().join("rules");
    let router = knowledge_router(store, rules_root.clone());

    // Add:得到本地临时 id,md 文件落盘。
    let response = router
        .clone()
        .oneshot(proto_request(
            routes::KNOWLEDGE_BASE_ADD_PATH,
            &AddRequest {
                knowledge: "always answer in haiku".into(),
                title: "haiku rule".into(),
                git_origin: String::new(),
            },
        ))
        .await
        .unwrap();
    let added: AddResponse = decode(response).await;
    assert!(added.success);
    assert!(
        added.id.starts_with("local-"),
        "offline add uses a local id"
    );
    let markdown = rules_root.join(format!("{}.md", added.id));
    assert_eq!(
        std::fs::read_to_string(&markdown).unwrap(),
        "always answer in haiku"
    );

    // List:本地缓存返回刚写入的规则。
    let response = router
        .clone()
        .oneshot(proto_request(
            routes::KNOWLEDGE_BASE_LIST_PATH,
            &ListRequest { limit: Some(100) },
        ))
        .await
        .unwrap();
    let listed: ListResponse = decode(response).await;
    assert!(listed.success);
    assert_eq!(listed.all_results.len(), 1);
    assert_eq!(listed.all_results[0].id, added.id);
    assert_eq!(listed.all_results[0].title, "haiku rule");

    // Update:内容与标题都更新到 md 与元数据。
    let response = router
        .clone()
        .oneshot(proto_request(
            routes::KNOWLEDGE_BASE_UPDATE_PATH,
            &UpdateRequest {
                id: added.id.clone(),
                knowledge: "always answer in sonnets".into(),
                title: "sonnet rule".into(),
            },
        ))
        .await
        .unwrap();
    let updated: UpdateResponse = decode(response).await;
    assert!(updated.success);
    assert_eq!(
        std::fs::read_to_string(&markdown).unwrap(),
        "always answer in sonnets"
    );

    // Remove:文件删除,列表为空。
    let response = router
        .clone()
        .oneshot(proto_request(
            routes::KNOWLEDGE_BASE_REMOVE_PATH,
            &RemoveRequest {
                id: added.id.clone(),
            },
        ))
        .await
        .unwrap();
    let removed: RemoveResponse = decode(response).await;
    assert!(removed.success);
    assert!(!markdown.exists());

    let response = router
        .oneshot(proto_request(
            routes::KNOWLEDGE_BASE_LIST_PATH,
            &ListRequest { limit: Some(100) },
        ))
        .await
        .unwrap();
    let listed: ListResponse = decode(response).await;
    assert!(listed.all_results.is_empty());
}

#[tokio::test]
async fn updating_missing_rule_reports_failure() {
    let (_store_dir, store) = fixtures::temp_store().await;
    let rules_dir = tempfile::tempdir().unwrap();
    let router = knowledge_router(store, rules_dir.path().join("rules"));

    let response = router
        .oneshot(proto_request(
            routes::KNOWLEDGE_BASE_UPDATE_PATH,
            &UpdateRequest {
                id: "17353272".into(),
                knowledge: "anything".into(),
                title: "anything".into(),
            },
        ))
        .await
        .unwrap();
    let updated: UpdateResponse = decode(response).await;
    assert!(!updated.success);
}

/// 通过 mock `KnowledgeUpstream` 直接验证领域服务 CRUD 与降级语义,不依赖任何网络状态。
#[tokio::test]
async fn mock_upstream_crud_persists_markdown_and_reports_missing_update() {
    let rules_dir = tempfile::tempdir().unwrap();
    let rules_root = rules_dir.path().join("rules");
    let service = KnowledgeService::with_root(rules_root.clone()).unwrap();

    let KnowledgeOutcome::Local(added) = service
        .add(
            &OfflineUpstream,
            KnowledgeBaseAddRequest {
                knowledge: "always answer in haiku".into(),
                title: "haiku rule".into(),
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
    assert!(added.id.starts_with("local-"));
    let markdown = rules_root.join(format!("{}.md", added.id));
    assert_eq!(
        std::fs::read_to_string(&markdown).unwrap(),
        "always answer in haiku"
    );

    let KnowledgeOutcome::Local(listed) = service
        .list(
            &OfflineUpstream,
            KnowledgeBaseListRequest {
                limit: Some(100),
                git_origin: None,
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected local fallback list");
    };
    assert!(listed.success);
    assert_eq!(listed.all_results.len(), 1);
    assert_eq!(listed.all_results[0].id, added.id);
    assert_eq!(listed.all_results[0].title, "haiku rule");

    let KnowledgeOutcome::Local(updated) = service
        .update(
            &OfflineUpstream,
            KnowledgeBaseUpdateRequest {
                id: added.id.clone(),
                knowledge: "always answer in sonnets".into(),
                title: "sonnet rule".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected local fallback update");
    };
    assert!(updated.success);
    assert_eq!(
        std::fs::read_to_string(&markdown).unwrap(),
        "always answer in sonnets"
    );

    let KnowledgeOutcome::Local(missing) = service
        .update(
            &OfflineUpstream,
            KnowledgeBaseUpdateRequest {
                id: "17353272".into(),
                knowledge: "anything".into(),
                title: "anything".into(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected local fallback update for missing rule");
    };
    assert!(!missing.success);

    let KnowledgeOutcome::Local(removed) = service
        .remove(
            &OfflineUpstream,
            KnowledgeBaseRemoveRequest {
                id: added.id.clone(),
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected local fallback remove");
    };
    assert!(removed.success);
    assert!(!markdown.exists());

    let KnowledgeOutcome::Local(listed) = service
        .list(
            &OfflineUpstream,
            KnowledgeBaseListRequest {
                limit: Some(100),
                git_origin: None,
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected local fallback list after remove");
    };
    assert!(listed.all_results.is_empty());
}
