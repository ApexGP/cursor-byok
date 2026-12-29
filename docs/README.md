# Cursor BYOK 工程文档索引

本目录沉淀 `cursor-byok` 的当前架构设计、接口契约与工程开发约束，面向维护者、贡献者与编码代理。所有内容均以当前仓库源码为唯一事实源。

## 文档总览

| 文档 | 核心职责 | 适用时机 |
| --- | --- | --- |
| [architecture.md](./architecture.md) | 工作区目录树、后端无环依赖 DAG、主执行链路、消息投递状态矩阵、宿主机接管层、桌面端 React/Tauri 分层 | 理解全局结构、划分模块边界、设计跨层改动或重构 |
| [interfaces.md](./interfaces.md) | Cursor 49 条 RPC 与代理规则、Connect/Bidi 帧协议、`AvailableModels` 缓存回放、控制面 HTTP API、Tauri IPC 能力边界、诊断包/Relay 与更新清单契约 | 新增或修改 RPC、控制面接口、Tauri 命令、诊断上报或发版清单 |
| [development-constraints.md](./development-constraints.md) | 架构分层静态门禁、Prompt Prefix Cache 稳定性铁律、SQLite 与迁移规则、前端/i18n/浮层/滚动规范、Cursor 兼容与安全红线、本地验收命令 | 编写代码、修改 Schema/Prompt/UI、提交 PR 前自检与 Code Review |

### 与仓库根文档的分工

```text
cursor-byok/
├── AGENTS.md                         # 最高优先级协作与架构原则（与他处冲突时以此为准）
├── CONTRIBUTING.md                   # 开发环境搭建、分支与 PR 流程、CI 门禁
├── SECURITY.md                       # 信任边界、漏洞披露策略与安全评审触发条件
└── docs/
    ├── README.md                     # 本文件：工程文档总索引与快速路由
    ├── architecture.md               # 系统架构与运行态数据/控制流
    ├── interfaces.md                 # 对外/对内全部协议与接口标准
    └── development-constraints.md    # 工程红线、静态门禁与验收清单
```

## 快速定位表（“我要改 X → 先读哪份文档”）

| 改动目标 | 必读文档与章节 | 核心代码位置 |
| --- | --- | --- |
| 新增/修改 Cursor RPC、路由分流或 Connect 编解码 | [interfaces.md §1](./interfaces.md#1-cursor-协议面)、[architecture.md §2–§3](./architecture.md#2-后端无环依赖-dag) | `server/src/cursor/routes.rs`、`server/src/api/cursor/`、`server/src/cursor/protocol/` |
| 调整对话运行态、消息中断/插入、Tool 回合或 Goal 续跑 | [architecture.md §3–§4](./architecture.md#3-主执行链路数据流与控制流)、[development-constraints.md §2](./development-constraints.md#2-prompt-prefix-cache-稳定性铁律) | `server/src/cursor/conversation/`、`server/src/cursor/goal/`、`server/src/run/` |
| 修改提示词、请求上下文、Checkpoint 或 Compaction | [development-constraints.md §2](./development-constraints.md#2-prompt-prefix-cache-稳定性铁律)、[architecture.md §3](./architecture.md#3-主执行链路数据流与控制流) | `server/prompt/cursor/`、`server/src/cursor/{compile,checkpoint,prompting}/` |
| 新增/修改控制面 `/__byok-api__/api/*` 端点或错误码 | [interfaces.md §2](./interfaces.md#2-控制面-http-api)、[architecture.md §2](./architecture.md#2-后端无环依赖-dag) | `server/src/control/`、`server/src/error.rs` |
| 修改 SQLite 表结构、索引、迁移或持久化查询 | [development-constraints.md §3](./development-constraints.md#3-sqlite-存储与迁移硬规则) | `server/migrations/`、`server/src/store/` |
| 修改本地 MITM 代理、CA、Cursor `settings.json` / `state.vscdb` 或进程启停 | [architecture.md §5](./architecture.md#5-宿主机集成层)、[development-constraints.md §3 & §5](./development-constraints.md#5-cursor-兼容性边界与安全红线) | `server/src/local_app/` |
| 修改桌面端页面、全局 Store、浮层、滚动、i18n 或模型选择 | [architecture.md §6](./architecture.md#6-桌面端-tauri-与-react-架构)、[development-constraints.md §4](./development-constraints.md#4-前端与-tauri-约束) | `apps/desktop/src/`、`apps/desktop/plugins/static-i18n-plugin.ts` |
| 修改 Tauri 窗口生命周期、权限、CSP 或原生命令 | [interfaces.md §3](./interfaces.md#3-tauri-原生-ipc-与能力边界)、[development-constraints.md §4](./development-constraints.md#4-前端与-tauri-约束) | `apps/desktop/src-tauri/` |
| 修改诊断采集、脱敏、内存 Zip 打包或 Relay 上传 | [interfaces.md §4](./interfaces.md#4-诊断包relay-与发布更新契约)、[development-constraints.md §5](./development-constraints.md#5-cursor-兼容性边界与安全红线) | `server/src/diagnostics/`、`support/diagnostics/`、`support/diagnostics-relay/` |
| 修改本地代码语义搜索 `semble-core` | [architecture.md §1](./architecture.md#1-工作区目录即架构)、[development-constraints.md §5](./development-constraints.md#5-cursor-兼容性边界与安全红线) | `crates/semble-core/`、`server/src/search/` |
| 升级 Cursor `.proto` 定义或发版/更新清单 | [interfaces.md §4](./interfaces.md#4-诊断包relay-与发布更新契约)、[development-constraints.md §5–§6](./development-constraints.md#5-cursor-兼容性边界与安全红线) | `protocols/cursor/`、`support/cursor-protocol-extractor/`、`.github/workflows/release.yml` |
