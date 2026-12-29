# Cursor BYOK 接口与协议标准

**结论先行**：系统对外暴露两套隔离接口面——面向 Cursor 客户端的 **49 条 Connect/Protobuf RPC 路由**与面向本机桌面 UI 的 **Control Plane HTTP JSON API（`/__byok-api__/api/*`）**，辅以 **4 个零业务镜像的 Tauri 原生 IPC 命令**、**内存诊断 Zip + Cloudflare Relay 契约**及 **两套独立签名更新清单**。

---

## 1. Cursor 协议面

协议路由单一事实源：`server/src/cursor/routes.rs`；HTTP 接线：`server/src/api/cursor/`。

### 1.1 49 条本地处理 Cursor RPC 分类表

> 另含内部探针 `GET /__byok-api__/healthz`（返回 `204 No Content`，不计入 49 条 RPC）；所有未注册路径由 `fallback_proxy` 经出站代理转发至官方上游并记录单次 INFO 日志。

| 分类 (`RouteCategory`) | 数量 | 路径列表 | 处理策略 |
| --- | ---: | --- | --- |
| `Agent` | 2 | `POST /agent.v1.AgentService/RunSSE`<br>`POST /aiserver.v1.BidiService/BidiAppend` | 按首包 `model_id` 查本地 `Store`：命中走本地 `TransportRegistry` / `RunEngine`；未命中标记 `Upstream` 透传官方 |
| `Compatibility` | 4 | `POST /aiserver.v1.AiService/AvailableDocs`<br>`POST /aiserver.v1.DashboardService/GetEffectiveUserPlugins`<br>`POST /aiserver.v1.DashboardService/GetUserPrivacyMode`<br>`POST /agent.v1.AgentService/UpdateConversationMetadata` | 本地鉴权（`LocalCursorAuth`）时排空请求体返回空 protobuf；官方登录态原样转发上游 |
| `ServerConfig` | 2 | `POST /aiserver.v1.AiService/GetServerConfig`<br>`POST /aiserver.v1.ServerConfigService/GetServerConfig` | 本地编码 `ServerConfig`（注入当前绑定 loopback 地址） |
| `ModelCatalog` | 10 | `POST /aiserver.v1.AiService/AvailableModels`<br>`POST /agent.v1.AgentService/GetUsableModels`<br>`POST /aiserver.v1.AiService/GetUsableModels`<br>`POST /aiserver.v1.CppService/AvailableModels`<br>`POST /aiserver.v1.AiService/GetModelLabels`<br>`POST /aiserver.v1.AiService/GetLastDefaultModelNudge`<br>`POST /agent.v1.AgentService/GetDefaultModelForCli`<br>`POST /aiserver.v1.AiService/GetDefaultModelForCli`<br>`POST /aiserver.v1.AiService/GetDefaultModel`<br>`POST /aiserver.v1.AiService/GetDefaultModelNudgeData` | `AvailableModels`：剥离官方策略字段 + 拼接本地模型 + 完整目录缓存回放（详见 §1.4）；`UsableModels`/`CppAvailableModels`/`ModelLabels`：合并上游并容错降级；其余 6 条由本地配置直接返回 |
| `CommitMessage` | 1 | `POST /aiserver.v1.AiService/WriteGitCommitMessage` | 若设置 `commit.model_id` 非空则走本地 `ProviderRouter` 流式生成；为空（直连）则转发上游 |
| `Network` | 1 | `POST /aiserver.v1.NetworkService/IsConnected` | 始终本地返回空 `IsConnectedResponse`（防止 10s 探活失败误杀慢模型生成） |
| `Account` | 9 | `POST /aiserver.v1.AuthService/GetEmail`<br>`POST /aiserver.v1.AuthService/GetUserMeta`<br>`POST /aiserver.v1.DashboardService/GetMe`<br>`POST /aiserver.v1.DashboardService/GetTeams`<br>`POST /aiserver.v1.DashboardService/GetUserProfile`<br>`POST /aiserver.v1.DashboardService/GetCurrentPeriodUsage`<br>`POST /aiserver.v1.DashboardService/GetUsageLimitStatusAndActiveGrants`<br>`GET /auth/full_stripe_profile`<br>`GET /auth/stripe_profile` | 本地 token 返回本地账号/权益；官方 token 转发上游（`CurrentPeriodUsage`、`UsageLimitStatus`、`StripeProfile` 对已确认 Free 账号在上游异常时回退缓存 Free 权益） |
| `Knowledge` | 4 | `POST /aiserver.v1.AiService/KnowledgeBaseAdd`<br>`POST /aiserver.v1.AiService/KnowledgeBaseList`<br>`POST /aiserver.v1.AiService/KnowledgeBaseUpdate`<br>`POST /aiserver.v1.AiService/KnowledgeBaseRemove` | 读写本地 `~/.cursor-byok-v3/rules/` 持久化规则集 |
| `Analytics` | 1 | `POST /aiserver.v1.AnalyticsService/BootstrapStatsig` | 合并本地特性门控（Statsig）后返回 |
| `Tab` | 15 | `POST /aiserver.v1.AiService/{StreamCpp,StreamNextCursorPrediction,GetCppEditClassification,RefreshTabContext,CppConfig,CppEditHistoryStatus,CppAppend,CppEditHistoryAppend,ReportAiCodeChangeMetrics,WriteGitBranchName}`<br>`POST /aiserver.v1.CppService/RecordCppFate`<br>`POST /aiserver.v1.FileSyncService/{FSSyncFile,FSIsEnabledForUser,FSConfig,FSUploadFile}` | 受 `TabMode` 控制：`Direct` 在 MITM 代理层直连官方；`Public` / `Custom` 路由至本地后端并按配置转至目标 Tab 服务 URL |

### 1.2 代理路由、`TabMode` 与主机白名单安全校验

| 规则项 | 精确实现与安全边界 | 代码位置 |
| --- | --- | --- |
| 受管主机白名单 `is_managed_host` | 仅允许 `cursor.sh`、`*.cursor.sh`、`cursorapi.com`、`*.cursorapi.com`；忽略大小写、末尾根点 `.` 与合法 `u16` 端口；拒绝空标签、`..`、非法字符、IPv6 字面量与外部域名 | `server/src/cursor/routes.rs` |
| MITM 拦截判断 | `CONNECT` 阶段与 TLS `ClientHello` SNI 阶段双重校验 `is_managed_host`，非受管域名直接透传不解包 | `server/src/local_app/proxy.rs` |
| 本地路由判定 `should_route_locally` | 仅 `(Some(RouteCategory::Tab), TabMode::Direct)` 绕过本地后端；其余 34 条已注册 RPC 与全部未注册路径均走本地后端以复用出站代理 | `server/src/cursor/routes.rs` |
| `x-server-upstream-url` SSRF 校验 | `upstream_url()` 强制要求 `scheme == "https"` 且 `is_managed_host(host)`，否则返回 `400 Error::Protocol`；缺省回退 `https://api2.cursor.sh`；转发前移除 `x-server-upstream-url`、`Host` 与全部 hop-by-hop 头 | `server/src/api/cursor/proxy.rs` |
| Buffered 上游控制调用 | 超时 `30s`；仅在首跳 `is_connect()` 失败时退避 `200ms` 重试 1 次；强制 `Accept-Encoding: identity` 与 `connect-accept-encoding: identity` 防止压缩体破坏线级拼接 | `server/src/api/cursor/proxy.rs` |
| 请求体上限 | 控制/元数据/RunSSE RPC：`MAX_CONTROL_BODY_BYTES = 8 MiB`；`BidiAppend`：`MAX_BIDI_BODY_BYTES = 64 MiB`（兼容内联图片与预取 Blob） | `server/src/api/cursor/http.rs` |

### 1.3 Connect 5 字节帧与 `BidiAppend` / `RunSSE` 契约

- **Connect 帧封装**（`server/src/cursor/protocol/connect.rs`）：
  ```text
  ┌────────────┬───────────────────────────┬──────────────────────────┐
  │ flags (1B) │ length (4B, Big-Endian)   │ payload (length bytes)   │
  └────────────┴───────────────────────────┴──────────────────────────┘
  flags = 0x00 : 未压缩 protobuf 消息帧
  flags = 0x02 : END_STREAM_FLAG，payload 为 JSON `{}` 或 `{"error":{"code","message","details"}}`
  ```
  - `ConnectCode` 错误码映射：`canceled` | `invalid_argument` | `not_found` | `unavailable` | `internal`。
  - `unary_payload()` 严格拒绝 `flags != 0`（压缩帧 `0x01` 或终态帧 `0x02`），防止调用方对不透明字节做 wire 拼接。
- **`BidiAppend` 双编码规则**（`server/src/api/cursor/bidi.rs`）：
  - 兼容 Cursor 灰度开关 `bidi_append_binary_encoding_disabled`：同时存在时**优先解析 `data_binary`（原始 protobuf）**，否则解析 `data`（hex 字符串）；均为空则返回 `Error::Protocol`。
  - 解码失败时，若单包 `≤ 8 MiB`，将原始负载落盘到 `~/.cursor-byok-v3/logs/bidi-decode-failures/<ts>-<req>-seq<n>.bin`（仅本地排障，绝不自动上传）。
  - Subagent 父链路请求头：`x-parent-request-id` 与 `x-parent-agent-tool-call-id`；若缺失 `x-parent-request-id` 但存在 `x-parent-agent-tool-call-id`，以 `tool_call_id` 补齐 `request_id`；反之若无 `tool_call_id` 则按根 Run 处理。
- **`RunSSE` 流式契约**（`server/src/api/cursor/run_sse.rs`）：
  - 等待首条 `BidiAppend` 确定路由超时：`60s`。
  - 响应头固定：`Content-Type: text/event-stream`、`Cache-Control: no-cache`、`connect-protocol-version: 1`。
  - 订阅者断连宽限：`RUN_DISCONNECT_GRACE = 30s`；宽限内重连通过 `OutputHub` 重放，超时且无活跃订阅者才向 `ConversationActor` 发送 `Disconnect`。

### 1.4 `AvailableModels` 线级剥离与完整目录缓存回放契约

1. **线级剥离与拼接**（`server/src/cursor/protocol/wire_patch.rs`）：
   - `merge_response()` 在不解码未知字段的前提下保留原始 Connect 封装（framed / unframed）。
   - 当存在至少 1 个本地 BYOK 模型时，剥离上游顶层策略字段 `CATALOG_POLICY_FIELDS = [12, 13, 15]`（`disable_unused_models_after_n_hours`、`upgrade_unchanged_models_after_n_hours`、`display_configuration`），避免 Cursor 自动隐藏本地模型；再追加编码后的 `AvailableModelsAddition`。
   - 目录完整性以 repeated `models`（field 2）非空判定（真实 Cursor 响应中 field 1 `model_names` 为空）。
2. **完整目录缓存与严禁降级契约**（`server/src/cursor/services/catalog_cache.rs`）：
   - 每次成功合并且 `has_upstream_models == true` 时，更新内存缓存并经唯一临时文件（含 PID + 实例地址 + 自增序号）原子 rename 落盘至 `~/.cursor-byok-v3/cache/cursor-available-models.pb`。
   - 当上游不可达、返回非 2xx、返回空模型列表或合并失败时，**仅允许回放最近一次完整缓存**；若尚无完整缓存则直接返回错误（`Error::Protocol`）。
   - **禁止对 `AvailableModels` 返回仅含本地模型的 200**：Cursor 会把成功响应中缺失的模型从 `aiSettings.modelOverrideDisabled` 静默裁掉，导致用户的官方模型隐藏偏好被重置。

---

## 2. 控制面 HTTP API

基路径：`/__byok-api__/api`；路由定义：`server/src/control/mod.rs`。本接口面仅服务于同机桌面 UI，无多用户鉴权，严禁直接暴露至不可信网络。

### 2.1 完整端点清单

#### 模型配置（`control/models.rs`）

| 方法与路径 | 请求参数 / Body | 响应状态与载荷 |
| --- | --- | --- |
| `GET /__byok-api__/api/models` | — | `200` `ModelConfig[]` |
| `POST /__byok-api__/api/models` | `{ "models": ModelConfigInput[] }` | `201` `ModelConfig[]`（并尽力触发 Cursor 目录同步） |
| `POST /__byok-api__/api/models/discover` | `ModelDiscoveryInput` | `200` `DiscoveredModels` |
| `PUT /__byok-api__/api/models/order` | `{ "model_hashes": string[] }` | `200` `ModelConfig[]` |
| `GET /__byok-api__/api/models/default` | — | `200` `{ "model_id": string \| null }`（无保存值时回退首个配置模型） |
| `PUT /__byok-api__/api/models/default` | `{ "model_id"?: string \| null }` | `200` `{ "model_id": string \| null }`（未配置模型返回 `400`） |
| `PUT /__byok-api__/api/models/{model_hash}` | `ModelConfigInput` | `200` `ModelConfig` |
| `DELETE /__byok-api__/api/models/{model_hash}` | — | `204 No Content` |
| `POST /__byok-api__/api/models/{model_hash}/test/{test_id}` | — | `200` `ModelConnectivityResult`（耗时/首字/吞吐/输出） |
| `DELETE /__byok-api__/api/models/{model_hash}/test/{test_id}` | — | `204 No Content`（取消指定 `test_id` 探测） |

#### 统计总览与调用观测（`control/overview.rs`、`control/calls.rs`）

| 方法与路径 | 请求参数 / Body | 响应状态与载荷 |
| --- | --- | --- |
| `GET /__byok-api__/api/overview` | Query: `start_ms?`、`end_ms?`、`bucket_ms?`、`model_hashes?`（**必须是合法 JSON 字符串数组**，如 `["hash-a"]`，空数组 `[]` 等价全选；非法 JSON 或非字符串数组元素严格返回 `400 Error::Config`） | `200` `Overview`（指标聚合 + 时序） |
| `GET /__byok-api__/api/llm-calls` | Query: `limit?`（默认 `100`） | `200` `CallSummary[]` |
| `GET /__byok-api__/api/llm-calls/{call_id}` | Path: `call_id` | `200` `CallDetail`（不存在返回 `404`） |

#### Cursor 宿主机接管（`control/harness.rs`）

| 方法与路径 | 请求参数 / Body | 响应状态与载荷 |
| --- | --- | --- |
| `GET /__byok-api__/api/harness/cursor/status` | — | `200` `CursorHarnessStatus`（只读快照：platform/ca/models/integration/settings_applied/proxy_url/ca_install_command） |
| `POST /__byok-api__/api/harness/cursor/ca/initialize` | — | `200` `CursorHarnessStatus`（生成本地 CA，若已开启接管则顺带拉起代理） |
| `PUT /__byok-api__/api/harness/cursor/enabled` | `{ "enabled": boolean }` | `200` `CursorHarnessStatus` |
| `POST /__byok-api__/api/harness/cursor/model-cache/sync` | — | `200` `CursorCatalogSync` |
| `POST /__byok-api__/api/harness/cursor/restart` | — | `200` `CursorHarnessStatus`（停止 → 同步 → 重启 Cursor） |

#### 设置管理（`control/settings.rs`）

| 方法与路径 | 请求参数 / Body | 响应状态与载荷 |
| --- | --- | --- |
| `GET` / `PUT /__byok-api__/api/settings/observability` | `{ "detailed": boolean }` | `200` `ObservabilitySettings` |
| `GET` / `PUT /__byok-api__/api/settings/ports` | `{ "proxy_port": number, "service_port": number }` | `200` `PortSettings` |
| `GET /__byok-api__/api/settings/storage/statistics` | — | `200` `StatisticsStorage`（`call_count` / `trace_count`） |
| `DELETE /__byok-api__/api/settings/storage/statistics` | 可选 `{ "scope": "details" \| "all" }`（默认 `"details"`） | `200` `StatisticsStorage` |
| `GET` / `PUT /__byok-api__/api/settings/proxy` | `ProxySettingsInput`（`custom` 模式经 `reject_self_proxy` 拒绝指向本地代理端口防自环；更新后失效客户端缓存） | `200` `ProxySettings`（不回传明文密码，仅 `has_password`） |
| `GET` / `PUT /__byok-api__/api/settings/tab` | `TabSettings` | `200` `TabSettings`（同步热更新 MITM 代理 `TabMode`） |
| `GET` / `PUT /__byok-api__/api/settings/desktop` | `DesktopSettings`（`silent_start` / `show_dock_icon` 等） | `200` `DesktopSettings` |
| `GET` / `PUT /__byok-api__/api/settings/commit` | `GET` 读取 `Accept-Language` 决定 `default_prompt` 语种；`PUT` 提交 `CommitSettings` | `200` `CommitSettingsView` |
| `GET` / `PUT /__byok-api__/api/settings/pricing` | `TokenPricingSettings` | `200` `TokenPricingSettings` |

#### 诊断管理（`control/diagnostics.rs`）

| 方法与路径 | 请求参数 / Body | 响应状态与载荷 |
| --- | --- | --- |
| `GET /__byok-api__/api/diagnostics/reports` | — | `200` `ReportSummary[]`（诊断未初始化时返回 `[]`） |
| `GET /__byok-api__/api/diagnostics/reports/{report_id}` | Path: `report_id` | `200` `ReportDetail`（`summary` / `issueBody` / `diagnosticJson` / `uploadAvailable`） |
| `POST /__byok-api__/api/diagnostics/reports/{report_id}/issue` | Path: `report_id`（用户显式确认后触发打包并上传 Relay，同时隐藏该报告防轮询复活） | `200` `IssuePreview`（`title` / `body` / `labels` / `issueUrl` / `bundleUrl` / `expiresAt`） |
| `POST /__byok-api__/api/diagnostics/reports/{report_id}/dismiss` | Path: `report_id` | `204 No Content` |
| `POST /__byok-api__/api/diagnostics/frontend` | `{ "code": string, "message": string, "stack"?: string }`（`CB-UI-001` → `UiBoundary`，其余 → `UiUnhandled`） | `202 Accepted` |

### 2.2 CORS 本地来源约束（`control/mod.rs::desktop_cors`）

- **允许来源**（`local_origin`）：
  - `tauri://localhost`（大小写不敏感）；或
  - 满足 `scheme ∈ {http, https}`、无 `username`/`password`/`query`/`fragment`、`path == "/"`，且 Host 为 `localhost` / `tauri.localhost` / IPv4 loopback・private・link-local / IPv6 loopback・ULA・link-local。
- **允许方法**：`GET`、`POST`、`PUT`、`DELETE`。
- **允许请求头**：`Content-Type`、`Accept-Language`。

### 2.3 统一错误格式与状态码映射（`server/src/error.rs`）

所有控制面失败统一返回 JSON：`{"code": "<slug>", "message": "<Display>"}`，并同步记录 `tracing::warn!`。

| HTTP 状态码 | JSON `code` | 对应 `Error` 变体 |
| --- | --- | --- |
| `400 Bad Request` | `invalid_argument` | `Config`、`Protocol`、`Decode`、`Json` |
| `404 Not Found` | `not_found` | `NotFound` |
| `409 Conflict` | `aborted` | `Cancelled` |
| `502 Bad Gateway` | `unavailable` | `Provider`、`Http` |
| `500 Internal Server Error` | `internal` | `Process`、`Store`、`Database`、`Migration`、`MigrationTimeout`、`Encode`、`Io` |

---

## 3. Tauri 原生 IPC 与能力边界

### 3.1 最小权限集（`apps/desktop/src-tauri/capabilities/default.json`）

- **作用窗口**：仅 `["main"]`；**远程页面白名单**：仅 `http://127.0.0.1:*`、`http://localhost:*`。
- **授予能力**：
  - 窗口控制：`core:default`、`allow-start-dragging`、`allow-minimize`、`allow-toggle-maximize`、`allow-is-maximized`、`allow-close`、`core:app:allow-set-dock-visibility`；
  - 系统插件：`clipboard-manager:allow-write-text`（只写不读）、`autostart:default`、`process:allow-restart`、`updater:default`；
  - 外链打开：`opener:allow-open-url` **仅放行 `http://*` 与 `https://*`**（阻止 `file://`、`javascript:` 等危险协议）；
  - 4 个自定义命令权限：`allow-open-ca-install-terminal`、`allow-check-portable-update`、`allow-install-portable-update`、`allow-set-tray-locale`。

### 3.2 4 个自定义 IPC 命令契约（`apps/desktop/src-tauri/src/`）

> **铁律**：IPC 仅承载 OS 原生能力，绝不为 `/__byok-api__/api/*` 业务接口建立 IPC 镜像。

| 命令名 | 参数与返回 | 实现文件 | 安全与平台约束 |
| --- | --- | --- | --- |
| `open_ca_install_terminal` | **无参** → `Result<(), String>` | `src/desktop.rs` | **零前端输入防命令注入**：Rust 侧自查 CA 状态与 `~/.cursor-byok-v3/ca/ca.crt`；macOS 写 `0700` 单引号转义 `.command` 脚本交 Terminal；Windows 拒绝路径中 `"`/`\r`/`\n`/`\0` 并通过环境变量 `CURSOR_BYOK_CA_CERT` 传给 `certutil`；Linux 用 `bash -c ... "$1" "$2"` 位置参数零插值 |
| `set_tray_locale` | `(locale: String)` → `Result<(), String>` | `src/desktop.rs` / `src/tray.rs` | 仅更新托盘菜单文案，支持 `zh-CN` / `en-US` / `pt-BR` |
| `check_portable_update` | 无参 → `Result<Option<{ version }>, String>` | `src/update/mod.rs` | 仅 Windows 生效，查 `portable-latest.json`；非 Windows 返回错误 |
| `install_portable_update` | `(expectedVersion: String)` → `Result<(), String>` | `src/update/{mod,replacement}.rs` | 仅 Windows 生效：二次核验远端版本等于 `expectedVersion`、目录可写、验签下载 zip、验证包内仅有单文件 `cursor-byok-desktop.exe`、暂存至 temp 目录后拉起自替换进程并在就绪后清理旧 staging 目录 |

### 3.3 CSP 策略（`apps/desktop/src-tauri/tauri.conf.json`）

```text
default-src 'self';
img-src 'self' asset: http://asset.localhost data: https:;
font-src 'self' data:;
style-src 'self' 'unsafe-inline';
connect-src 'self' http://127.0.0.1:*
```

---

## 4. 诊断包、Relay 与发布更新契约

### 4.1 内存诊断包 Zip 结构（`server/src/diagnostics/bundle.rs`）

- **生成方式**：全程在内存 `Cursor<Vec<u8>>` 内构建与哈希，上传结束后立即释放，**绝不落盘**。
- **硬上限与裁剪**：`MAX_BUNDLE_BYTES = 8 MiB`，`BUNDLE_SCHEMA_VERSION = 1`。超限时按半数裁剪保留最新日志（最多 16 轮）并标记 `logsTruncated: true`；若非日志主体仍超 8 MiB 则拒绝打包返回 `Error::Protocol`。
- **5 个 Zip 条目（去重引用设计）**：

```text
diagnostic-bundle.zip (≤ 8 MiB, Deflate)
├── manifest.json               # schemaVersion(1)、reportId、createdAt、files[{path,bytes,sha256}]、entries、logsTruncated
│                               # 注：故意不内嵌整包 zip SHA-256 防自引用，由 X-Report-SHA256 独立传递
├── report.json                 # 紧凑报告元数据与去重指针：
│                               #   logs: { file: "logs/tail.log", lineCount, truncated, error? }
│                               #   database: { cursorByokFile: "evidence/database.json", cursorStateFile: "evidence/cursor-state.json" }
├── logs/tail.log               # 经 Redactor 脱敏的近 120s 日志尾部
├── evidence/database.json      # cursor-byok.db 只读白名单查询结果（每类数组上限 20 条 + 文件/页统计，绝不含正文/密钥/整库）
└── evidence/cursor-state.json  # Cursor state.vscdb 只读白名单摘要
```

### 4.2 Diagnostics Relay 上传与下载契约

客户端：`server/src/diagnostics/upload.rs`；服务端：`support/diagnostics-relay/src/index.js`（Cloudflare Worker + R2）。

- **上传端点**：`POST /v1/reports`（无硬编码默认域名，必须配置 `CURSOR_DIAGNOSTICS_UPLOAD_URL`；客户端超时 `30s`，响应体读取上限 `64 KiB`，返回 `url` 强制校验 `http(s)` 且含 host）。
- **请求头契约**：

| Header | 必选 | 约束 |
| --- | :---: | --- |
| `Content-Type` | 是 | 必须为 `application/zip`（否则 `415`） |
| `X-Report-Id` | 是 | 通过 `validateReportId` 校验（否则 `400`） |
| `X-Report-SHA256` | 是 | 64 位小写 hex，须与流式读入字节的实际 SHA-256 一致（否则 `400`） |
| `X-Schema-Version` | 是 | 必须为 `"1"`（否则 `400`） |
| `X-App-Version` | 否 | 剥离控制字符并截断至 64 字符写入 R2 `customMetadata` |
| `X-Platform` | 否 | 剥离控制字符并截断至 64 字符写入 R2 `customMetadata` |

- **Relay 防护与状态码**：
  - **流式体积熔断（`413`）**：先校验声明的 `Content-Length`，再用 `readBoundedBody` 分块累加；无论是否携带 `Content-Length`，超过 `MAX_BUNDLE_BYTES`（默认 8 MiB）立即 `reader.cancel()` 并返回 `413`。
  - **魔数校验（`415`）**：校验 zip 文件头，非 zip 拒绝。
  - **R2 条件写防覆盖（`409`）**：先 `head(key)` 预检，再通过 `put(key, bytes, { onlyIf: { etagDoesNotMatch: "*" } })` 原子写入，并发重复上传同一 `reportId` 返回 `409`。
  - **成功响应（`201`）**：`{"id": "<reportId>", "url": "<base>/r/<reportId>", "expiresAt": "<RFC3339>"}`（默认保留 `30` 天）。
- **下载端点**：`GET /r/{reportId}` → `200 application/zip`（附件下载），附带 `Cache-Control: private, max-age=0`、`X-Robots-Tag: noindex`、`X-Content-Type-Options: nosniff`。

### 4.3 两套现役签名更新清单契约（`.github/workflows/release.yml`）

两套清单均通过 GitHub Releases `/releases/latest/download/` 路径分发，**严格隔离、禁止混用**：

| 清单文件 | 适用平台与客户端 | 配对资产与签名 | 生成/规范化脚本 |
| --- | --- | --- | --- |
| `latest.json` | macOS (`aarch64` / `x86_64`)、Linux (`x86_64`)，由 `tauri-plugin-updater` 消费 | Tauri 标准更新包与 `.sig`（`tauri-action@v1` + `uploadUpdaterJson: true`） | `.github/scripts/normalize-tauri-update.mjs` |
| `portable-latest.json` | Windows (`x86_64`) 便携版，由 `src-tauri/src/update/` 自定义命令消费 | 单文件压缩包 `cursor-byok-<version>-windows-amd64.zip`（包内仅允许包含 `cursor-byok-desktop.exe`）+ `.zip.sig` | `.github/scripts/generate-portable-update.mjs` |
