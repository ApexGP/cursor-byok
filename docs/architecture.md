# Cursor BYOK 架构设计

**结论先行**：`cursor-byok` 是一个面向本机 Cursor 的分层模型网关与桌面控制台。目录即架构——后端以 `server/src/app.rs` 为唯一装配根，将 Cursor 协议适配、通用 Agent 循环、Provider 路由、SQLite 持久化与宿主机接管解耦为严格无环 DAG；桌面端以单一起源 `http://127.0.0.1:<port>/__byok-api__/` 隔离 React UI 与原生 Tauri 壳。

---

## 1. 工作区目录即架构

> **行数口径说明**：下表所有行数为当前仓库物理源码实测行数（含内联 `#[cfg(test)]` 单测与空行，不含 `target/`、`node_modules/`、`dist/`、`gen/`、`i18n/generated/catalog.json` 及字体/图片二进制资源）。旧版 `cursor-capture` 与 `v0.0.49` 导入路径已彻底移除。

```text
cursor-byok/
├── server/                                   # 本地核心网关与控制面（239 个 .rs，65,016 行）
│   ├── src/
│   │   ├── app.rs                            # Composition Root：装配全部依赖、路由与优雅关闭（298 行）
│   │   ├── config.rs                         # 环境变量与桌面配置、~/.cursor-byok-v3/ 管理（160 行）
│   │   ├── error.rs                          # 统一错误枚举与 HTTP 状态码映射（155 行）
│   │   ├── network.rs                        # 出站代理配置、自环检测与 reqwest 客户端池（710 行）
│   │   ├── api/
│   │   │   ├── router.rs                     # 顶层 Cursor 路由装配入口（7 行）
│   │   │   └── cursor/                       # Cursor Connect/Protobuf HTTP 表面（12 文件，2,521 行）
│   │   ├── cursor/                           # Cursor 协议与对话域（无 HTTP/axum 依赖）
│   │   │   ├── routes.rs                     # 49 条 RPC 路由分类、受管主机白名单与 TabMode 判定（416 行）
│   │   │   ├── transport/                    # request_id 路由、OrderedInbox、TransportLifecycle、OutputHub
│   │   │   ├── conversation/                 # ConversationActor、ConversationRegistry、RunGeneration、Output
│   │   │   ├── compile/                      # Action 分类、Insert/Break 编译、RequestContext/Rules/Skills
│   │   │   ├── checkpoint/                   # CheckpointBuilder、Blob 编解码、CheckpointWorker 串行提交
│   │   │   ├── goal/                         # Goal 状态机、续跑提示词与 ComposerGoalReader trait
│   │   │   ├── tools/                        # 客户端 Exec/Interaction 分发、编解码、完成门控与子代理模型
│   │   │   ├── protocol/                     # Connect 5 字节帧、wire_patch 剥离拼接、目录与事件编码
│   │   │   ├── prompting/                    # 嵌入 Prompt 资产加载与确定性编译
│   │   │   └── services/                     # Account/Auth/Analytics/CatalogCache/Commit/Knowledge/Observability
│   │   ├── run/                              # 协议无关的通用 Agent Loop（14 文件，4,394 行）
│   │   ├── provider/                         # OpenAI Responses / Chat / Anthropic 适配器与 Recorder（11 文件，3,685 行）
│   │   ├── model/                            # 领域类型、CanonicalMessage、Projection 与 Token 估算（11 文件，1,911 行）
│   │   ├── store/                            # SQLite 仓库、WriteCoordinator、0001..0013 迁移器（18 文件，5,375 行）
│   │   ├── control/                          # /__byok-api__/api/* 管理接口与开发期前端反代（11 文件，1,923 行）
│   │   ├── local_app/                        # MITM 代理、CA、Cursor 进程/配置/state.vscdb 接管（17 文件，4,940 行）
│   │   ├── diagnostics/                      # 终态捕获、脱敏、只读 DB 证据、内存 Zip 打包与上传（15 文件，6,999 行）
│   │   └── search/                           # Web 抓取缓存与本地 Semble 联邦检索（7 文件，2,027 行）
│   ├── prompt/cursor/                        # 嵌入二进制的各模式提示词模板与静态 tools.json
│   ├── migrations/                           # 前向 SQLite 迁移（0001_initial.sql .. 0013_add_traces_and_runs_indexes.sql）
│   └── tests/integration/                    # 跨模块集成测试套件（生命周期、投递、前缀稳定性、压缩、诊断等）
├── crates/semble-core/                       # 独立本地代码索引与 BM25+语义混合检索引擎（29 个 .rs，4,209 行）
│   └── src/                                  # cache / chunk(tree-sitter) / embedding / index / language / search / source(安全路径校验)
├── apps/desktop/                             # React 控制台 + Tauri 2 桌面壳
│   ├── plugins/static-i18n-plugin.ts         # 构建期静态 t() 扫描、注入与三语种完整性门禁（467 行）
│   ├── src/                                  # React 19 前端源码（154 文件，13,722 行，不含生成目录）
│   │   ├── App.tsx                           # 路由装配根、全局错误上报与 6h 自动更新检查（120 行）
│   │   ├── shell/                            # 窗口边框、macOS 红绿灯安全区、固定侧栏与 PageLayout/VirtualPage
│   │   ├── features/                         # home / calls / models / settings / diagnostics 页面域
│   │   ├── shared/                           # api / store(appStore,updateStore) / ui / scrollable / virtual / native / theme
│   │   ├── i18n/                             # 运行时与 zh-CN / en-US / pt-BR 三语种词库
│   │   └── styles/                           # 主题、字号 Token(_typography.scss)与 z-index 层级
│   └── src-tauri/                            # Tauri 原生壳（9 个 .rs，1,618 行）
│       ├── capabilities/default.json         # 主窗口最小权限集
│       ├── tauri.conf.json                   # 打包、CSP 与官方更新公钥/端点配置
│       └── src/                              # desktop.rs / frontend.rs / startup.rs / tray.rs / resource_limits.rs / update/
├── protocols/cursor/                         # Cursor Protobuf 协议唯一事实源（2 文件，53,841 行）
│   ├── agent_v1.proto                        # AgentService / RunSSE / ConversationState / Goal / Tools（8,821 行）
│   └── aiserver_v1.proto                     # AiService / BidiService / Dashboard / Catalog / Tab（45,020 行）
└── support/                                  # 辅助工具与边缘服务
    ├── cursor-protocol-extractor/            # Go 协议提取与 .proto 生成器（9 文件，3,725 行）
    ├── diagnostics/                          # GitHub Issue 诊断块解析器（2 文件，70 行）
    ├── diagnostics-relay/                    # Cloudflare Worker + R2 诊断包中继（2 文件，184 行）
    └── benchmarks/semble/                    # Semble 检索质量评测基准（7 文件，2,019 行，Workspace exclude）
```

---

## 2. 后端无环依赖 DAG

`server/src/app.rs` 是唯一装配根（Composition Root），负责实例化全部基础设施，并通过 trait 注入反向依赖（`LocalComposerGoalReader → ComposerGoalReader`、`LocalCursorAuth → CursorAuthInspector`），确保核心域无环。

```text
                           ┌───────────────────────────────────────────┐
                           │        server/src/app.rs (装配根)         │
                           │  装配 Store / Clients / Provider / Router │
                           │  通过 Trait 注入 local_app 宿主实现        │
                           └────┬─────────┬────────────┬──────────┬────┘
                                │         │            │          │
                                ▼         ▼            ▼          ▼
                          ┌──────────┐ ┌────────┐ ┌───────────┐ ┌─────────────┐
                          │api/cursor│ │control │ │ local_app │ │ diagnostics │
                          └────┬─────┘ └───┬────┘ └─────┬─────┘ └──────┬──────┘
                               │           │            │              │
                               │           │            ├──────────────┤
                               ▼           │            ▼              │
                          ┌──────────┐     │      ┌───────────┐        │
                          │  cursor  │◄────┼──────┘ (routes/  │        │
                          │ (纯协议) │     │       protocol/  │        │
                          └────┬─────┘     │       goal trait)│        │
                               │           │                  │        │
                               ▼           │                  │        │
                          ┌──────────┐     │                  │        │
                          │   run    │◄────┼──────────────────┼────────┘
                          └────┬─────┘     │                  │
                               │           ▼                  ▼
                    ┌──────────┼───────────┼──────────┐   ┌────────┐
                    ▼          ▼           ▼          ▼   │ search │
               ┌────────┐ ┌──────────┐ ┌───────┐ ┌────────┴────────┐
               │ model  │◄┤ provider │ │ store │ │ network/semble  │
               └────────┘ └────┬─────┘ └───┬───┘ └─────────────────┘
                               │           │
                               └─────► model ◄────┘
```

### `cursor/` 内部依赖方向

```text
cursor/transport ──→ cursor/services
cursor/conversation ──→ {compile, protocol, tools, transport}
cursor/compile ──→ {protocol, services, tools}
cursor/checkpoint ──→ {services, tools}
cursor/prompting ──→ tools
cursor/tools ──→ {goal, protocol}
cursor/goal ──→ protocol
cursor/services ──→ routes
cursor/protocol ──→ (叶模块，仅依赖 prost/bytes/serde)
```

### 4 条禁止反向依赖（静态门禁强制校验）

1. **`{run, provider, store, model}` 禁止依赖 `{cursor, api, control, local_app}`**：通用 Agent 循环、Provider 适配与持久化层必须脱离 Cursor 协议独立复用与测试。
2. **`cursor` 禁止依赖 `{api, local_app, axum}`**：协议与对话运行时不感知 HTTP 框架与宿主机 OS 细节，需要读取 Cursor 本地状态或鉴权分类时必须经 `ComposerGoalReader` / `CursorAuthInspector` trait 由 `app.rs` 注入。
3. **`cursor/goal` 禁止依赖 `conversation` / `tools` / `checkpoint`**：Goal 状态机仅依赖 `cursor/protocol`，由上层消费状态并写入 Checkpoint。
4. **`control` 禁止依赖 `api/cursor` 或 `cursor/conversation`**：管理面仅经 `ControlService` 协调 `Store`、`CursorHarness`、`Provider`、`NetworkClients` 与 `DiagnosticsHub`，不暴露第二套模型代理或外部兼容接口。

---

## 3. 主执行链路（数据流与控制流）

以下为一次本地 BYOK Agent 对话从 Cursor 客户端发出到流式返回与状态落库的完整执行路径：

```text
Cursor 客户端 (HTTPS api2.cursor.sh 或 --test-backend-url)
  │
  │ 1. HTTPS CONNECT / HTTP 请求
  ▼
local_app/proxy.rs (Hudsucker MITM Proxy, 127.0.0.1:<proxy_port>)
  │ - 仅拦截 managed host (*.cursor.sh / *.cursorapi.com)
  │ - 按 should_route_locally(path, TabMode) 决定是否重写至本地后端
  │ - 写入原 URL 到 x-server-upstream-url 头并重写目标为 127.0.0.1:<service_port>
  ▼
api/cursor/{handlers,bidi,run_sse}.rs
  │ - BidiAppend: 解码 Connect 帧 + data_binary/data(hex) → AgentClientMessage
  │   首次请求按 model_id 查 Store：命中本地模型 → Local；未命中 → 标记 Upstream 并代理转发
  │ - RunSSE: wait_route(60s) 等待首包确定 Local / Upstream 后挂载响应流
  ▼
cursor/transport/registry.rs (TransportRegistry, key = request_id)
  │ - 创建/复用 TransportHandle + TransportLifecycle(Open/Closing/Draining/Closed)
  │ - 绑定 mpsc(128) 命令通道与 OutputHub，启动 ConversationActor
  ▼
cursor/transport/inbox.rs (OrderedInbox)
  │ - 按 append_seqno 从 0 连续排序并丢弃乱序重复/旧包，仅输出连续就绪消息
  ▼
cursor/conversation/actor.rs (ConversationActor, 每 transport 独立事件循环)
  │ - 处理 RunRequest / ExecClientMessage / ExecClientControlMessage / InteractionResponse /
  │   KvClientMessage / ConversationAction / RunFinished / Disconnect
  │ - 调用 compile::action 判定投递语义 (Ignore / InsertMessages / BreakMessages)
  │ - 启动或替换 RunGeneration，管理 generation 级取消与在途工具中止
  ▼
cursor/conversation/registry.rs (ConversationRegistry, key = conversation_id)
  │ - activate(): 跨 transport 抢占 conversation_id 所有权，取消旧 Run 并等待 previous.finished
  │ - deliver(): 向当前活跃 RunHandle 投递 Insert/Break，或在 Finalizing/Ended 时暂存 pending 队列
  ▼
run/engine.rs (RunEngine: Running → Finalizing → Ended)
  │ ┌─────────────────────────────────────────────────────────────────┐
  │ │ ModelCycle ──→ provider/router.rs (ProviderRouter)              │
  │ │                  ├── OpenAI Responses / Chat / Anthropic SSE    │
  │ │                  └── Recorder (统计/时延/用量写 llm_calls)      │
  │ │ ToolRound  ──→ cursor/tools/{tool_call_dispatch,tool_call_result}│
  │ │                  ├── 下发 Exec/Interaction 帧至客户端            │
  │ │                  └── ToolResultCompletionGate 单次截断与配对     │
  │ │ Compaction ──→ 显式重置前缀并保留最新 request-context            │
  │ └─────────────────────────────────────────────────────────────────┘
  │ 产出 RunEvent 流
  ▼
cursor/conversation/output/mod.rs (ConversationOutput)
  ├───────────────────────────────┬───────────────────────────────────┐
  ▼                               ▼                                   ▼
protocol/events.rs      output/checkpoint_coord.rs          diagnostics/capture.rs
  │ 编码 Connect 帧       │ 协调提交屏障 (Settled/Tool/Final)  │ 仅记录终态失败事件
  ▼                       ▼                                   ▼
OutputHub               cursor/checkpoint/worker.rs         DiagnosticsHub
  │ 可重放缓冲             │ CheckpointWorker 串行构建状态      (脱敏落库，按需打包)
  ▼                       ▼
api/cursor/run_sse.rs   store/sqlite.rs (Store)
  │ SSE 流式返回 Cursor   │ WriteCoordinator + BEGIN IMMEDIATE
  │ (断连 30s 宽限保活)    │ 持久化 checkpoints / messages / runs / cas
  ▼                       ▼
Cursor 客户端            ~/.cursor-byok-v3/cursor-byok.db (SQLite WAL)
```

---

## 4. 请求投递状态矩阵与跨 Transport 终态唯一所有权

### 4.1 Action → `MessageDelivery` 分类（`server/src/cursor/compile/action.rs`）

| `MessageDelivery` | 对应 Cursor `ConversationAction` |
| --- | --- |
| `BreakMessages` | `UserMessageAction`、`InjectContextAction` |
| `InsertMessages` | `BackgroundTaskCompletionAction`、`BackgroundShellAction`、`BackgroundSubagentAction`、`AsyncAskQuestionCompletionAction`、`SubscriptionNotificationAction`、`GoalContinuationAction` |
| `Ignore` | `CancelAction`、`CancelSubagentAction`、`ResumeAction`、`SummarizeAction`、`ShellCommandAction`、`StartPlanAction`、`ExecutePlanAction` |

### 4.2 投递行为状态矩阵（`MessageDelivery` × Run 生命周期）

| Run 生命周期阶段 | `Ignore` | `InsertMessages` | `BreakMessages` |
| --- | --- | --- | --- |
| **Before start**（尚未启动） | 丢弃 | 作为初始消息启动 Run | 作为初始消息启动 Run |
| **Running**（模型/工具执行中） | 丢弃 | 追加至本轮周期之后执行；不创建新 Run | 取消当前模型周期，追加消息后重新进入模型周期 |
| **Finalizing**（收敛提交与 Checkpoint 屏障中） | 丢弃 | 返回 `RunClosing`，进入 `ConversationRegistry.pending` 队列 | 返回 `RunClosing`，进入 `ConversationRegistry.pending` 队列 |
| **Ended**（已结束 / 无活跃 Run） | 丢弃 | 返回 `RunEnded` 并入 `pending`，由后续触发启动新 Run | 返回 `RunEnded` 并入 `pending`，由后续触发启动新 Run |

- **`CommandResult` 枚举**：`Applied` | `Duplicate` | `RunClosing` | `RunEnded` | `StaleTarget`。
- **防陈旧污染**：若消息携带 `target_run_id` 且不等于当前活跃 `active.run_id`，`ConversationRegistry::deliver` 直接返回 `StaleTarget` 丢弃。

### 4.3 跨 Transport 终态唯一所有权

1. **会话级单写所有权（`ConversationRegistry`）**：
   - 任意时刻同一 `conversation_id` 至多有一个活跃 `RunEngine` 拥有 SQLite 会话头。
   - `activate()` 抢占时先取消旧 `superseded` 与 `handle.cancel()`，并**无条件等待 `previous.finished`** 后再释放激活权；即使出现 `A -> B -> C` 链式抢占，`B` 在 `A` 结束前不会触发自身的 `finished`，确保 `C` 绝不与 `A` 并发写库。
   - `activate_if_idle_with_pending()` 用于 `BackgroundTaskCompletionAction` 唤醒，使多个并发后台回调合并进入同一个新 Run，避免互相抢占。
2. **传输级终态唯一裁决（`ConversationActor` + `TransportLifecycle`）**：
   - `TransportLifecycle` 状态机：`Open` → `Closing`（停止新 append 准入，等待在途 admission 排空）→ `Draining`（清空命令通道后发终态）→ `Closed`；若在 `Closing`/`Draining` 收到新的 `RunRequest`，可 `reopen()` 复用当前 transport。
   - **仅 `ConversationActor`** 有权中止当前 `RunGeneration`、向客户端发送在途工具的 `abort` 帧、发送唯一的 `EndStream`（`Success` / `Failed` / `Cancelled`）帧并关闭 `TransportHandle`（触发 `TransportRegistry` 按 `generation` 精确回收路由）。
3. **Goal 自动续跑闭环（`cursor/goal/` + `actor.rs`）**：
   - 根会话 `TurnCompleted` 时若存在 `active` 目标，先通过 `LocalComposerGoalReader` 回读 Cursor `state.vscdb` 中时间戳更新于目标创建时间的最新 `GoalState`（捕获用户编辑/暂停/清除）。
   - `active` 且空闲轮次 `0–2`：推进计数并直接发起模拟用户续跑 turn；有工具调用则空闲计数清零；空闲轮次 `≥3` 自动置为 `paused` 并更新 Checkpoint 停止；`paused` / `complete` / `cleared` 立即收敛停止。

---

## 5. 宿主机集成层

宿主机集成层位于 `server/src/local_app/`，负责将本地 Cursor 桌面应用无侵入接入网关，核心分为 5 个正交子模块：

```text
local_app/
├── paths.rs          # 跨平台路径解析：macOS/Windows/Linux 的 User/、settings.json、state.vscdb、可执行文件与 package.json
├── strategy.rs       # 接管策略单一事实源：受控设置键、ProxySupportPolicy(On|Override)、BackendStrategy(ManagedLocalBackend|ProxyOnly)
├── state_db.rs       # CursorStateDb 唯一仓库：只读查询(query_only) + 进程级 WRITE_LOCK 串行写会话 + 统一单次备份与单事务提交
├── catalog_sync.rs   # Cursor 停止态原子同步编排：组合 composer_state / creds_patch / server_config_patch / statsig_patch
├── process/          # 平台进程控制：unix.rs(macOS/Linux) + windows.rs，实现检测运行态、版本探测、10s优雅+5s强杀与策略化启动
├── proxy.rs          # Hudsucker 本地 MITM 代理运行时与 CursorRelay 路由拦截器
├── settings.rs       # Cursor User/settings.json 的 JSONC 读取、原子写回与接管关闭清理
├── ca/               # 本地自签根证书生成、信任检测与平台安装命令拼装
├── account.rs        # LocalCursorAuth 鉴权分类器与无官方登录态时的本地 token 按需注入
└── mod.rs            # CursorHarness 门面：5s 后台 supervisor（代理保活/设置漂移修复/版本更新重拉）与 cursor_control 互斥锁
```

### 关键并发与生命周期边界

- **`CursorHarness` 启动恢复**：服务绑定动态端口后异步调用 `cleanup_stale_settings()` 与 `restore()`；若接管已启用且 CA 就绪，启动本地 MITM 代理，延迟 2s 检查端口变更或 Cursor 过期 `--test-backend-url` / `MOLTEN_GLASS_BACKEND_URL`，必要时通过 `cursor_control` 互斥锁串行执行“停止 Cursor → `catalog_sync` 同步 → 重新拉起 Cursor”。
- **只写停机态 `state.vscdb`**：`catalog_sync::sync_with` 首步检查 `process::cursor_running()`，若 Cursor 运行中则直接跳过（避免与 Cursor 内存态 `applicationUser` 刷盘竞态）；仅在停止态获取 `CursorStateDb::write_session`，将中断遗留的 `chatGenerationUUID` 清理、`availableDefaultModels2` 合并、凭据/Statsig/ServerConfig 修补合并进**同一次 `.cursor-byok.bak`（含 `-wal`/`-shm`）备份与单事务提交**。

---

## 6. 桌面端 Tauri 与 React 架构

桌面端位于 `apps/desktop/`，分为 React 19 控制台（`src/`）与 Tauri 2 原生壳（`src-tauri/`）：

```text
Tauri WebView (main, 最小 820×558) / 外部浏览器详情页
  │ 同源 HTTP: http://127.0.0.1:<dynamic-port>/__byok-api__/
  │   - 生产态：src-tauri/src/frontend.rs 直接挂载 Tauri frontendDist 静态资源
  │   - 开发态：server/src/control/mod.rs::proxy_web_router 反代 Vite (http://127.0.0.1:1420)
  ▼
React 19 应用 (HashRouter)
  ├── 路由结构 (App.tsx)
  │     ├── /calls/:callId          → CallDetailsPage (独立详情页，支持外部浏览器同源打开)
  │     └── AppFrame + AppLayout    → 固定顶部拖拽/标题栏 + 固定左侧导航 + 唯一虚拟滚动主视口
  │           ├── /                 → HomePage (总览统计 + 贡献热力图 + 每日 Token 图)
  │           ├── /calls            → CallsPage (调用记录流式列表)
  │           ├── /harness/cursor   → CursorSettingsPage (CA/接管状态/模型卡片/拖拽排序/连通性测试)
  │           └── /settings         → SettingsPage (Commit/Tab/端口/代理/定价/存储/日志/语言/主题/更新)
  ├── 状态分层
  │     ├── shared/store/appStore.ts (useSyncExternalStore)
  │     │     └─ 仅拉取 6 个轻量全局配置/状态接口：
  │     │        1. api.models()            2. api.defaultModel()      3. api.observability()
  │     │        4. api.ports()             5. api.pricingSettings()   6. api.cursorHarness()
  │     │        + dataVersion 计数器触发页面级重数据刷新
  │     ├── features/home/useOverview.ts    → 页面级 Hook：双 AbortController 独立请求时间段统计与热力图
  │     ├── features/calls/useCalls.ts      → 页面级 Hook：可见态 2s 轮询 + inFlightRef 去重 + dataVersion 强刷
  │     ├── shared/store/updateStore.ts     → 官方 Tauri Updater 与 Windows Portable 更新状态机
  │     └── shared/diagnostics/store.ts     → 10s 诊断报告轮询与前端错误边界/全局异常上报
  └── 核心交互原语
        ├── shared/ui/useFloatingPopover.ts → @floating-ui/dom(fixed + autoUpdate) + openPopovers 全局嵌套栈
        ├── shared/ui/ModelSelect.tsx       → 唯一已配置模型选择器（单选/多选 + 按供应商分组 + 虚拟列表）
        └── shared/scrollable/ScrollArea.tsx→ 虚拟滚动底层原语（VirtualPage/VirtualList 独占，wheel 放行原生滚动后代）
```

### 轻量后台模式（Tauri 壳）

- 主窗口按需创建，关闭所有窗口触发 `RunEvent::ExitRequested { code: None }` 时阻止进程退出，销毁 WebView 释放内存，内嵌网关与托盘常驻后台；显式退出（`code: Some`）才触发 `CancellationToken`、等待内嵌服务（上限 11s）与 `CursorHarness::shutdown()` 清理退出。
