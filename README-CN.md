<div align="center">

# cursor-byok

**在 Cursor 中使用你自己的模型服务，同时保留 Agent 能力。**

cursor-byok 是一个开源的本机 Cursor 模型网关。它把 Cursor 的 Agent 请求转发到你配置的 OpenAI / Anthropic 兼容服务，并尽可能保留工具调用、Skills、MCP 和多轮对话能力。

[English](./README.md) · [文档](./docs/README.md) · [下载](https://github.com/ApexGP/cursor-byok/releases/latest) · [提交问题](https://github.com/ApexGP/cursor-byok/issues)

[![Release](https://img.shields.io/github/v/release/ApexGP/cursor-byok?style=flat-square)](https://github.com/ApexGP/cursor-byok/releases/latest)
[![Cursor 版本支持](https://img.shields.io/badge/Cursor-%E2%89%A4%203.31.15-orange?style=flat-square)](https://github.com/ApexGP/cursor-byok/issues/8)
[![Downloads](https://img.shields.io/github/downloads/ApexGP/cursor-byok/total?style=flat-square)](https://github.com/ApexGP/cursor-byok/releases)
[![License](https://img.shields.io/github/license/ApexGP/cursor-byok?style=flat-square)](./LICENSE)
[![Platforms](https://img.shields.io/badge/platform-macOS%20%7C%20Windows%20%7C%20Linux-lightgrey?style=flat-square)](https://github.com/ApexGP/cursor-byok/releases/latest)

</div>

> [!NOTE]
>
> 原项目 [leookun/cursor-byok](https://github.com/leookun/cursor-byok) 已归档。本仓库由 [ApexGP](https://github.com/ApexGP) 持续维护，已脱离原 GitHub fork 网络。作者正在继续排查和修复上游遗留的 [Issue](https://github.com/leookun/cursor-byok/issues)、评估尚未合入上游的 [PR](https://github.com/leookun/cursor-byok/pulls)。下载、自动更新、问题反馈与贡献请使用本仓库的入口。
>
> 感谢[原作者](https://github.com/leookun)与[所有贡献者](https://github.com/leookun/cursor-byok/graphs/contributors)。

![将 cursor-byok 连接到多种模型 API](./images/en-brand-1.png)

![cursor-byok 控制面板](./images/en-home-1.png)

## 为什么选择 cursor-byok

Cursor 很强，但可用的模型通常受限于平台提供的渠道。cursor-byok 在你的设备上运行一个本地服务，把 Cursor 的 Agent 请求转发到你已有的服务商、模型和额度上。

- **自定义模型通道**：服务地址、凭据、模型 ID、上下文窗口、推理强度、Headers 和额外参数都可以独立配置。
- **保留 Cursor Agent 能力**：工具调用、Skills、MCP 和多轮对话继续可用。
- **数据留在本机**：API Key、模型配置和应用设置保存在本地，请求只发送到你配置的上游服务商。
- **与官方账号并存**：账号有官方额度时，官方模型和本地模型可以随时切换混用。

> [!IMPORTANT]
> cursor-byok 免费且开源，但你连接的模型服务商可能会按用量收费。本项目是独立项目，与 Cursor 或其开发者没有关联，也未获得其认可。

## 核心能力

- **多种 API 协议**：支持 OpenAI Responses API、OpenAI Chat Completions API 和 Anthropic Messages API 兼容服务。
- **模型管理**：添加、复制、编辑、排序、删除模型配置，并支持批量测试连接。
- **连接性能测试**：查看首字延迟、生成速度、总耗时和原始服务商响应。
- **会话指标**：查看 Token 用量、缓存命中率、对话轮次和估算价值。
- **项目上下文**：始终生效的规则留在提示词中；按 glob 作用域的规则和 Skills 只在当前轮次涉及匹配文件时附加。
- **长任务目标**：活跃目标可跨轮次继续，并从已保存的会话状态恢复。
- **TAB 补全服务**：在公益服务、官方直连和自定义服务之间选择连接方式。
- **跨平台运行**：支持 macOS、Windows 和 Linux。

## 快速开始

1. 从 [GitHub Releases](https://github.com/ApexGP/cursor-byok/releases/latest) 下载适合你操作系统的最新版本。
2. 启动 cursor-byok，打开 **Cursor 配置**，按提示初始化并信任本地 CA（证书颁发机构）。
3. 在模型设置中添加模型，填写服务地址、API Key 和模型名称，保存后运行 **测试**。
4. 测试通过后，保持 cursor-byok 运行。
5. **完全退出并重新启动 Cursor，然后新开一个对话**，在模型列表中选择已配置的模型。使用本地模型时不要选择 **Auto**。

> [!TIP]
> Cursor 只在进程启动时读取代理和 backend 配置。首次配置或升级 Cursor 后必须完整重启；已经打开的对话不会加载新的连接。

> [!WARNING]
> **暂不支持 Cursor 3.32.x。** 该版本的渲染进程不再接收本地 backend 地址，模型列表中不会出现本地配置的模型。请继续使用 Cursor 3.31.x，等待 Cursor 恢复该注入；参见 [issue #8](https://github.com/ApexGP/cursor-byok/issues/8)。

## 模型配置

每个模型配置都是一个独立的上游通道，可以单独设置服务商、协议、凭据和生成参数。

| 模型系列 | 模型类型 | 请求协议 |
| --- | --- | --- |
| Claude 系列 | **Anthropic** | Messages API |
| GPT / OpenAI 系列 | **OpenAI** | **Responses API** |
| 其他模型 | **OpenAI** | **Chat Completions API** |

GPT 系列建议使用 **Responses API**。如果使用 Chat Completions，可能无法保留提示词缓存，导致速度变慢和费用增加。

常用字段：

- **模型类型**：选择 OpenAI 或 Anthropic，决定上游接口格式。
- **请求协议**：OpenAI 类型需要继续选择 Responses API 或 Chat Completions API。
- **服务器地址**：可以填写服务商基础地址，让应用按协议追加标准端点；也可以填写完整请求 URL 并原样使用。
- **API Key**：上游服务要求的访问密钥，保存在本机。
- **模型名称**：服务商接口接受的模型标识，也可以使用 **获取模型** 读取模型列表。
- **显示名称**：Cursor 模型列表中显示的名称，不会改变发送给上游的模型标识。
- **备注**：显示在 Cursor 的模型说明中。

还可以根据模型能力设置上下文窗口 Token、最大输出 Token、推理或思考强度、自定义 Headers，以及 OpenAI 或 Anthropic 的额外参数。自定义 Headers 和额外参数必须是 JSON 对象，只应填写服务商明确支持的字段。

保存配置后运行 **测试**，确认地址、协议、API Key、模型标识和流式响应都正常，再在 Cursor 中使用该模型。

![模型设置页面](./images/en-model-1.png)

## TAB 补全服务

Cursor 的 Tab 补全由独立的 TAB 服务处理，不经过模型通道。你可以在 **系统设置 → TAB 设置** 中选择以下模式：

- **使用公益服务（默认）**：使用项目作者部署的公共服务，无需额外配置。
- **直连**：直接连接当前 Cursor 账号对应的官方 TAB 服务，适合账号拥有官方额度的情况。
- **自定义**：自行部署 `cursor-tab-server`，然后填写 TAB 服务地址。

修改 TAB 设置后，建议重启 Cursor 并新开一个对话，确保新的连接方式生效。

## 兼容性与安全

- 直接在 Cursor 中登录自己的账号。如果之前使用旧版生成的 fake 账户，请先退出该账户，再登录自己的账号。
- 账号拥有官方额度时，官方模型和本地模型可以随时切换混用。
- **Auto 只使用官方模型**，不会自动使用你配置的本地模型。账号没有官方额度时，请手动选择自己配置的模型。
- 插件、代码库索引等 Cursor 功能可以继续使用。
- API Key、模型配置和应用设置保存在本机。模型请求仍会发送到你选择的上游服务商，请根据对应服务商的隐私政策和计费规则使用。

## 诊断与隐私

- 终态失败会在本机捕获，并通过「检测到问题」入口展示。只有点击「上传并创建 Issue」才会执行上传。
- 应用上传脱敏诊断包后打开预填的 GitHub Issue 页面，本地不保留诊断包；未提交 Issue 时，服务端会在 30 天后删除。
- 报告不包含 API Key、Authorization、消息正文、请求/响应正文和完整数据库；数据库证据只包含诊断 allowlist 字段。
- Issue 正文使用固定模板，并包含机器可读 JSON 块，维护者和 agent 可直接用 `gh` 解析。

## 工作原理与数据隐私

```text
Cursor 客户端
    │
    │ Agent 请求与工具结果
    ▼
cursor-byok 本地服务
    │
    │ OpenAI / Anthropic 兼容请求
    ▼
你配置的模型 API
```

cursor-byok 在本机处理协议适配、模型请求转发、工具调用协调和会话状态。API Key 和应用设置保存在本地，模型请求会发送到你配置的上游服务商。

## 项目结构

<details>
<summary>项目目录</summary>

```text
cursor-byok/
├── apps/
│   ├── desktop/
│   │   ├── src/
│   │   │   ├── features/ # 首页、模型、调用记录与设置
│   │   │   ├── shell/    # 窗口框架与页面布局
│   │   │   ├── shared/   # UI、虚拟列表、状态、API 与平台能力
│   │   │   ├── i18n/     # 本地化运行时与语言目录
│   │   │   └── styles/   # 全局主题与排版令牌
│   │   └── src-tauri/    # Tauri 桌面生命周期
├── server/
│   ├── src/
│   │   ├── api/cursor/ # Cursor Connect/protobuf 接口
│   │   ├── cursor/    # Cursor 协议、上下文投影、工具与 Goal 循环
│   │   ├── run/       # 通用 Agent Runtime 与内部 Port
│   │   ├── provider/  # 模型供应商适配
│   │   ├── model/     # 聚合领域模型
│   │   ├── store/     # SQLite Repository
│   │   ├── control/   # 管理面 API
│   │   ├── diagnostics/ # 采集、脱敏与 Issue 报告
│   │   ├── local_app/ # Cursor 本地集成
│   │   └── search/    # Web 与 Semble 搜索接入
│   ├── prompt/
│   └── migrations/
├── crates/
│   └── semble-core/   # 本地代码索引与搜索核心库
├── protocols/
│   └── cursor/        # Cursor 协议定义的唯一来源
├── docs/              # 设计、接口标准与开发约束
├── support/           # 仓库辅助设施
│   ├── cursor-protocol-extractor/ # 协议提取与 Go 代码生成
│   ├── diagnostics/               # 供 agent 解析 Issue JSON 的脚本
│   ├── diagnostics-relay/         # 诊断包上传的 Cloudflare Worker
│   └── benchmarks/                # 代码搜索与索引基准
├── Cargo.toml         # Rust 工作区配置
└── Makefile           # 常用开发、检查和构建命令
```

</details>

设计文档、接口标准与开发约束见 [docs/README.md](./docs/README.md)；服务端模块图、请求生命周期和检查点不变量见 [CONTRIBUTING.md](./CONTRIBUTING.md#architecture)。

## 社区与反馈

- [GitHub Issues](https://github.com/ApexGP/cursor-byok/issues)
- 安全报告：请遵循 [SECURITY.md](./SECURITY.md)，不要公开提交 Issue
- [Telegram 社区](https://t.me/cursor_byok)
- QQ 群：`1095916242`、`1094411438`、`1095918002`、`1094419321`

提交问题时，请附上操作系统、cursor-byok 版本、模型类型、请求协议、已脱敏的服务地址、错误信息和复现步骤。请勿公开 API Key 或其他凭据。

## 参与贡献

欢迎提交 Issue 和 Pull Request。开发环境、架构、测试和评审要求见 [CONTRIBUTING.md](./CONTRIBUTING.md)；仓库的强制开发约定见 [AGENTS.md](./AGENTS.md)；漏洞请按 [SECURITY.md](./SECURITY.md) 私下报告。提交代码前请运行 `make check`。

## 贡献者

<a href="https://github.com/ApexGP/cursor-byok/graphs/contributors">
  <img src="https://contrib.rocks/image?repo=ApexGP/cursor-byok" />
</a>

## 许可证

本项目采用 [MIT License](./LICENSE) 开源。
