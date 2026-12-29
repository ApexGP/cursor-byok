# Cursor BYOK 开发约束与静态门禁

**结论先行**：本文汇总所有不可妥协的工程硬规则，覆盖架构分层静态门禁、Prompt Prefix Cache 稳定性、SQLite 存储与迁移、前端/Tauri 规范、Cursor 兼容与安全红线，以及本地提交前必跑的验收命令。违反任何一条均为阻塞级缺陷。

---

## 1. 架构分层与静态门禁命令

修改后端或检索核心后，必须确保以下 4 项静态扫描输出为空（0 匹配）：

```bash
# 1. cursor/ 协议层零 HTTP/宿主机耦合（禁止引入 api / local_app / axum）
rg -n "crate::api|crate::local_app|\baxum\b" server/src/cursor

# 2. 通用核心层（run/provider/store/model）零协议/控制面/宿主机反向依赖
rg -n "crate::(cursor|api|control|local_app)" server/src/run server/src/provider server/src/store server/src/model

# 3. store/ 存储层零 SELECT * 与位置索引 row.get(N) / row.try_get(N)
rg -n "SELECT \*|\.get\([0-9]+\)|\.try_get\([0-9]+\)" server/src/store

# 4. semble-core 零远程 git clone 或外部 git 进程调用
rg -n "git2|Command::new.*git|clone_repo|remote" crates/semble-core/src crates/semble-core/Cargo.toml
```

附加结构约束：
- **禁止保留向后兼容垫片**：废弃路径、旧接口（如已移除的 `/byok/v1`、旧插件系统、`cursor-capture`）必须直接删除，不得保留回退分支或兼容包装层（见 [AGENTS.md](../AGENTS.md)）。
- **禁止跨层走捷径**：`cursor/` 读取 Cursor 状态或判断本地鉴权必须经 trait（`ComposerGoalReader` / `CursorAuthInspector`）由 `app.rs` 注入。

---

## 2. Prompt Prefix Cache 稳定性铁律

Cursor 与主流模型供应商均依赖**前缀缓存（Prefix Cache）**降低首字延迟与成本。所有稳定性不变量必须在协议无关的规范历史层（`server/src/cursor/{compile,checkpoint,prompting}` + `server/src/run/` + `server/src/model/projection.rs`）统一保证，**严禁在单个 Provider 适配器中打补丁**。

1. **Append-only 历史**：非显式 compaction 场景下，第 $N$ 轮完整的 provider 可见历史必须是第 $N+1$ 轮的精确结构前缀；严禁修改、删除、合并、重排或重新生成任何历史消息。
2. **Checkpoint Root 与 BlobID 前缀**：Checkpoint roots 仅允许末尾追加或整组替换系统 root，严禁在历史中间插改 root；先前发布的 step BlobID 必须保持为新 checkpoint 的前缀；assistant 消息与其 tool results 必须成对提交。
3. **用户消息收尾**：送往模型历史末尾必须为用户消息；若历史以 assistant 结束，仅追加 provider 可见但不持久化为用户轮次的 `runtime:continue`。
4. **会话级 `request-context:*` 与轮次级 `runtime.md` 严格分离**：
   - **归入 `request-context:*`**：常驻规则（always-applied rules）、Agent 自主决定规则描述、无作用域 skill 描述、子代理清单、环境/Git 上下文、MCP 元数据。
   - **锚定与去重规则**：首次适用轮次追加；后续若编译内容与最新 `request-context:*` 完全一致则**不重复追加**；内容变更时仅在当前 `runtime` 消息前追加**带新唯一事件 ID** 的 `request-context:*`（按内容而非仅按 ID 比较，确保 `A → B → A` 保留全部 3 条事件，同时单次事件重试幂等）；`request-context:*` wire identity 必须经 Checkpoint 编解码与进程重启往返保留。
   - **归入每轮 `runtime.md`**：当前用户问题、选中代码、打开文件、时间戳、模式提醒，以及**依赖当前轮次文件的 glob-scoped rules / skills**（切换打开文件只改变当前 `runtime`，绝不改写历史 `request-context:*`）。
5. **Compaction 是显式前缀重置**：自动压缩必须明确重置 Checkpoint roots，保留**唯一最新一条** `request-context:*`，再按确定性顺序追加摘要与当前初始消息；严禁原地删除单条历史消息。
6. **确定性资产与 Digest 守卫**：
   - `server/prompt/cursor/tools.json` 与所有编译输出必须保持字节级确定性顺序（严禁遍历 `HashMap`/`HashSet` 直接拼接 prompt）。
   - `server/tests/integration/prefix_stability.rs` 的 digest 断言**仅在有意变更 prompt/checkpoint 契约时允许更新**，且必须在 PR 中说明原因。

---

## 3. SQLite 存储与迁移硬规则

### 3.1 `cursor-byok.db`（`server/src/store/` + `server/migrations/`）

- **连接与并发模式**（`store/sqlite.rs`）：开启 `WAL`、`synchronous = FULL`、`foreign_keys = ON`、`busy_timeout = 5s`。
- **单写者 + `BEGIN IMMEDIATE`**：所有写事务必须经 `WriteCoordinator` 串行获取锁，并使用 `pool.begin_with("BEGIN IMMEDIATE")` 开启事务；连接归还时通过 `after_release` 检查 `is_in_transaction()`，若任务被取消导致残留事务且 `ROLLBACK` 无法清理，直接销毁连接禁止复用。
- **迁移单连接池隔离**：文件库启动时必须先使用 `max_connections(1)` 独立连接池跑完迁移并 `close()`，再打开 `max_connections(8)` 运行时连接池（防止迁移期间并发连接缓存旧 schema 导致 `EXPLAIN QUERY PLAN` 无法命中新建索引）。
- **前向不可变迁移（`0001` .. `0013`）**：
  1. **严禁修改、重命名、重排或删除**已发布的迁移文件（`0001_initial.sql` 至 `0013_add_traces_and_runs_indexes.sql`），否则 SQLx 校验和不匹配会导致启动失败。
  2. 新增 Schema 变更只能追加下一个递增编号文件；初始迁移与后续迁移不得重复定义同一列。
  3. **LF / CRLF 双校验和兼容**：`store/migrations.rs` 会自动为已应用历史匹配 LF 与 CRLF 两种校验和；切勿为“统一换行符”去改写已发布的旧迁移文件。
  4. 禁止添加兼容性视图、触发器、影子列或回退读；布尔值统一使用 `INTEGER CHECK (x IN (0, 1))`；仅按真实查询形态建索引。
  5. 全部 SQL 查询必须列出显式列名并用列名解码（`row.try_get("col")`），严禁 `SELECT *` 与位置索引解码。

### 3.2 Cursor `state.vscdb`（`server/src/local_app/state_db.rs`）

- **单锁单事务唯一入口**：所有对 Cursor `state.vscdb` 的写入（模型目录同步、Composer `chatGenerationUUID` 修复、本地账号注入、Statsig/ServerConfig 修补）必须通过 `CursorStateDb::write_session()`，受进程级 `WRITE_LOCK` 串行化保护。
- **停机态写入与单次备份**：目录/配置/Composer 同步仅在 Cursor 停止时执行；`StateDbWriteSession::commit()` 检测到非空变更时，先将主库及 `-wal`/`-shm` 边车文件异步备份为 `state.vscdb.cursor-byok.bak`（空变更零写入、零备份），随后在**单个 SQLite 事务**内原子提交全部 `ItemTable` 与 `cursorDiskKV` 更新。
- **字段所有权红线**：必须完整保留未知字段与无关 key；**绝不覆写** Cursor 用户自选的模型可见性字段（`aiSettings.modelOverrideEnabled` / `modelOverrideDisabled`）。

---

## 4. 前端与 Tauri 约束

### 4.1 `static-i18n` 静态国际化铁律（`apps/desktop/plugins/static-i18n-plugin.ts`）

- **全局 `t()` 与简体中文源串**：所有用户可见文案（标签、提示、空状态、校验报错、无障碍属性）直接使用全局 `t("简体中文")`；**严禁 import 或局部重声明 `t`**；源串必须为包含中文字符（`[\u3400-\u9fff]`）的静态字符串字面量；占位符必须为静态对象字面量 `t("第 {page} 页", { page })` 且所有语种占位符名严格一致。
- **render 路径求值**：禁止在模块顶层常量中调用 `t()`（否则切换语言不响应）。
- **三语种完整对齐**：`src/i18n/locales/{zh-CN,en-US,pt-BR}.json` 必须 100% 键对齐且无空翻译；改动 `t()` 后执行 `npm --prefix apps/desktop run i18n:scan` 更新 `generated/catalog.json` 与 `zh-CN.json`（禁止手改这两个自动生成文件），再补齐 `en-US.json` 与 `pt-BR.json`。缺失翻译或占位符失配将在 `npm run check` 直接失败。

### 4.2 浮层与嵌套栈（`apps/desktop/src/shared/ui/useFloatingPopover.ts`）

- 所有相对触发器定位的下拉、弹出层、菜单、提示必须使用 `@floating-ui/dom` + `createPortal(..., document.body)`，禁止手算坐标或依赖 CSS absolute 偏移。
- 复用 `useFloatingPopover` 维护全局 `openPopovers` 栈：`isInsidePopoverTree` 递归识别嵌套子浮层，防止点击子菜单时误关父弹出层；按 `Escape` 仅关闭栈顶浮层并自动归还焦点至触发器；配合 `aria-expanded` / `aria-controls` / `aria-haspopup` 与可增长列表虚拟化。

### 4.3 `ScrollArea` Flex 高度链与原生后代放行（`apps/desktop/src/shared/scrollable/ScrollArea.tsx`）

- 页面级滚动统一使用 `shell/layout/VirtualPage.tsx`，可增长集合/菜单使用 `shared/virtual/VirtualList.tsx`；业务页面禁止直接 import `ScrollArea` 或使用文档滚动 / 嵌套原生 `overflow: auto`。
- **Flex 高度链铁律**：Header / Footer 固定 `flex: 0 0 auto` 位于滚动视口之外；主内容区及所有虚拟滚动的 Flex/Grid 祖先必须设置 `min-height: 0` 与明确有界高度，否则视口高度塌陷或撑破窗口。
- **原生滚动后代放行**：`ScrollArea` 的 `wheel` 监听通过 `hasScrollableDescendant()` 检测事件目标到视口之间是否存在仍可在当前方向滚动的原生 `overflow-y: auto|scroll|overlay` 后代（如 Monaco 编辑器、代码块），命中时直接放行不拦截。

### 4.4 `ModelSelect` 统一分组口径（`apps/desktop/src/shared/ui/ModelSelect.tsx`）

- 所有“从已配置模型中选择一个或多个”的 UI 必须统一复用 `ModelSelect`（禁止另建下拉框或拿通用 `Select` 替代）；可编辑输入模型 ID 的场景留在输入控件中。
- `ModelSelectOption.value` 始终为稳定 `model_hash`；供应商分组 `group` 统一由 `shared/utils/modelProvider.ts::modelProviderName(model)` 生成（优先 `group_name`，缺省取 `base_url` 的 lowercase hostname），**严禁按协议类型（OpenAI/Anthropic）分组**；按供应商首次出现顺序保序，单选（如 Commit，首项固定 `Cursor` 组下 `value=""` 的「直连」）与多选（如 Overview 筛选，供应商表头带三态复选框）类型严格隔离。

### 4.5 桌面同源与最小 IPC、字号 Token

- 前端管理请求一律使用相对路径 `/__byok-api__/api/*`，禁止硬编码端口、注入 `apiOrigin` 或引入第二前端源；Tauri IPC 仅限 OS 原生能力。
- 所有 `font-size` 必须引用 `apps/desktop/src/styles/_typography.scss` Token，禁止在 SCSS、React 内联样式或 ECharts 配置中硬编码字号。

---

## 5. Cursor 兼容性边界与安全红线

| 边界域 | 不可违背的红线约束 | 对应代码/文档 |
| --- | --- | --- |
| **不改 Cursor 安装目录** | 严禁写入、替换或打补丁修改 Cursor 安装目录（`/Applications/Cursor.app`、`%LOCALAPPDATA%\Programs\cursor`、`/usr/share/cursor` 等）；仅只读 `package.json` 获取版本号；所有写入仅限受保护用户数据（`settings.json` / `state.vscdb`）与 `~/.cursor-byok-v3/`（Unix `0700`） | `server/src/local_app/{paths,process,settings,state_db}.rs` |
| **账号与 JWT 安全** | 若 `state.vscdb` 已存在非空官方 `accessToken`，**绝不覆写为本地假账号**；官方 token 原样透传上游；任何 JWT `sub` 解析仅作为未验签身份提示，严禁用于鉴权决策 | `server/src/local_app/account.rs`、`SECURITY.md` |
| **HTTP/2 与代理白名单** | 接管期间向 Cursor `settings.json` 写入 `cursor.general.disableHttp2: true` 与 `http.experimental.systemCertificatesV2: true` 保证本地 MITM 兼容，关闭接管时完整还原清理；严禁弱化 `is_managed_host` 白名单或 `x-server-upstream-url` HTTPS 校验；自定义出站代理经 `reject_self_proxy` 禁止回指本地代理端口 | `server/src/local_app/{strategy,settings,proxy}.rs`、`server/src/api/cursor/proxy.rs` |
| **`semble-core` 工作区边界** | 所有索引根与文件读取必须经 `canonical_source_root_within` / `canonical_source_file` 规范化校验，严格拒绝 `..` 穿越、前缀目录碰撞（`repo` vs `repo-other`）与逃逸软链接；**严禁引入远程 git clone 或外部 shell 执行** | `crates/semble-core/src/source/security.rs` |
| **`redact.rs` 脱敏与诊断红线** | 诊断事件、日志与 DB 证据落库/打包/上传前必须全量经过 `Redactor::redact`（覆盖任意 scheme `Authorization` 整行、敏感键值、`eyJ` JWT、`sk-`/`xai-`/`gsk_`/`AIza` 密钥、Win/macOS/Linux 家目录路径（同时保留代码路径中的嵌套 `/home/`）、邮箱地址）；绝不采集消息正文、请求/响应体、API 密钥、CA 私钥或完整 `.db` 文件；新增诊断字段必须同步更新白名单、脱敏测试与 Issue 契约 | `server/src/diagnostics/{redact,db_evidence,bundle}.rs`、`SECURITY.md` |
| **发版权限与 Latest 策略** | 仅仓库所有者 `ApexGP` 可授权触发 live release（`.github/workflows/release.yml` 强制校验 `GITHUB_ACTOR == REPOSITORY_OWNER`、三处版本一致、Tag 祖先属于 `origin/main`）；**正式版与 Beta 均必须保持 `prerelease: false` 并以 `--latest` 发布**（确保 GitHub `/releases/latest/download/` 同时服务 `latest.json` 与 `portable-latest.json`）；Windows Beta 仅使用 NSIS（WiX/MSI 不接受非数字 prerelease 标识）；严禁打印或提交 `TAURI_SIGNING_PRIVATE_KEY` | `.github/workflows/release.yml`、`SECURITY.md` |

---

## 6. 本地必跑验收命令清单

提交代码或发起 PR 前，在仓库根目录执行以下验收项：

### 6.1 仓库最小必跑门禁（`make check`）

```bash
make check
```

等价拆解为以下 7 项检查（与 Linux CI 保持一致）：

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
npm --prefix apps/desktop run check
node --test .github/scripts/*.test.mjs
node --test support/diagnostics/*.test.mjs
node --test support/diagnostics-relay/test/*.test.mjs
```

### 6.2 专项与平台补测命令

| 改动范围 | 必补验收命令 |
| --- | --- |
| 修改 `support/cursor-protocol-extractor/`（**CI 未覆盖**） | `cd support/cursor-protocol-extractor && go test ./...` |
| 修改 Prompt / Context / Checkpoint / Compaction | `cargo test --package cursor-server --test integration prefix_stability`、`checkpoint_recovery`、`compaction` |
| 修改前端 `t()` 文案 | `npm --prefix apps/desktop run i18n:scan` → 补齐三语种翻译 → `npm --prefix apps/desktop run check` |
| 修改 Tauri 壳、能力权限或平台原生代码 | `npm --prefix apps/desktop run tauri:build -- --debug --no-bundle` |
| 修改后端模块依赖或 SQLite 查询 | 复跑 §1 中的 4 条 `rg` 静态门禁命令 |
| 工具链防漂移 | CI 追踪 `dtolnay/rust-toolchain@stable`，宣称通过前先运行 `rustup update stable` |
