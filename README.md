# Polaris

> [!CAUTION]
> 本项目使用许愿式编程，代码未经人工审核。

本项目为探索性项目，旨在优化 Agent 的长期记忆。目前不适合下载使用，欢迎讨论概念设计。

---

Polaris 在统一的助理对话中回答、执行、绘图和交付，按需生成技术负责人和执行者。运行时根据操作证据执行必要的确定性验证；复杂、委派、未知副作用或显式要求的工作调用独立质检。交付方式和任务生命周期不决定验收等级。跨任务经验由自主记忆系统维护。

## 开始使用

打开 `Polaris.app`，桌面端自动启动并连接本机服务。

1. 在 **设置 → 模型与账号** 中连接 API 或已安装的订阅插件，然后选择主模型。
2. 在任务页输入目标、选择工作目录，点击 **开始任务**。如果有验收要求，可直接写在任务目标里。
3. 提交后进入角色组织树。点击角色查看聊天、工具结果和干涉；在角色聊天或群聊中发送补充来调整工作。

要让本次任务的所有角色共用同一配置，在新任务的模型菜单中打开 **所有角色使用此模型和强度**。长期偏好和各角色的独立配置在 **模型与账号 → 高级模型设置**。记忆自主维护，用户可查看、编辑、撤销、锁定或关闭本任务记忆。

使用 Gemini 订阅时，在运行 Polaris 服务的电脑上安装[官方 Antigravity CLI](https://antigravity.google/docs/getting-started/?tab=cli)，安装 `antigravity-agent` 插件后点击 **连接 Antigravity 订阅**。已有的 Google 登录可直接使用。模型、思考强度与剩余额度以账号实际返回为准。详见[角色分配与订阅限制](docs/company-roles.md#antigravity-订阅)。

ChatGPT 接入采用官方 Sign in with ChatGPT 的开源及本机应用流程。登录必须在运行 Polaris 服务的电脑上完成。账号身份与订阅推理授权分别处理，模型和额度以账号实际授权为准。流程、文档来源及验证范围见 [ChatGPT 登录](docs/chatgpt-sign-in.md)。

## 构建桌面应用

开发环境需要 Rust 1.88+ 和 Node.js。macOS：

```sh
./scripts/build-web.sh
cargo build --release --locked --bin polaris-ui --bin polaris-server
./scripts/build-macos-app.sh
open -n target/release/Polaris.app
```

`web/polaris-app` 是 Svelte/TypeScript UI，桌面 WebView 和静态网页共用构建产物。`polaris-server` 持有持久数据和运行状态，客户端通过生成的协议类型通信。当前协议为 0.43，客户端与服务端一起更新。

## CI 与发布

仅修改文档、许可证正文、Git ignore 规则或本地代理目录的推送不启动 CI。仅改变 Cargo/npm 清单或 npm 锁文件的项目自身 license 元数据时，不触发编译测试；其他依赖、配置或代码改动照常验证。普通 main 提交只验证自最近一次成功 CI 以来受影响的模块，失败或被取消的改动不会被跳过。共享 Rust 依赖变更会触发其所有依赖插件；没有可靠基线、每个 UTC 周的首次 CI、PR 或手动运行执行全量门禁。核心服务、桌面壳和插件分别执行三平台测试与严格 Clippy，并使用独立缓存；只修改核心服务时不安装 Linux 桌面依赖、不构建桌面壳。桌面壳构建只使用本次生成的 Web bundle，不提交编译产物。

发布 `v*` 标签或在 Actions 中手动运行 **Polaris CI**（勾选 release_packages）时，额外生成三平台核心及全部插件发布包；普通提交不再反复编译 Release。前端相关变更进行一次类型检查、布局测试和静态构建；仅桌面壳变更时只构建 bundle；协议生成校验仅在生成器、生成文件或其 Rust 依赖变更时（或全量验证时）运行。生成的 bundle 供桌面壳、Pages 和发布构建复用。验证与 Release 使用分离缓存，插件打包工具拥有独立的 npm 锁文件；只从 main 保存缓存，避免短期分支和标签反复占用缓存。Pages 仅在 main 的 Web 相关内容变动或手动指定部署时发布。

## 插件

核心内置 API 模型和远程向量 API。可选插件各自放在源码根目录的 `plugins/`：

- `antigravity-agent` 通过本机 `agy` 执行角色任务，支持 Gemini 等账号可用模型。
- `chatgpt-subscription` 提供 ChatGPT 订阅登录和推理。
- `local-memory-embeddings` 提供记忆的本地向量计算。
- `webrtc-remote-connection` 提供 WebRTC 连接、信令和浏览器组件。

每个插件拥有独立的 Cargo workspace、锁文件、清单与打包描述。核心与插件仅共享 `polaris-plugin-sdk` 的能力接口以及必要的公共类型；Responses 传输协议由独立的 `polaris-responses` 提供。插件私有设置、模型与缓存位于 `<data-dir>/plugin-data/<id>/`。插件是可信的独立进程，并非操作系统安全沙箱。

运行 `./scripts/build-plugins.sh <目录名>` 生成 `target/plugins/<目录名>.zip`。在 **设置 → 插件 → 安装插件** 选择 ZIP，无需解压。已安装的插件可停用、启用或卸载。停用和卸载保留已保存的账号、模型配置与记忆。

设置无法读取时，在设置中选择“恢复默认设置”，重新设置模型偏好、任务限额和记忆策略；已有 API 配置、凭据、任务和记忆数据保留。

数据默认位于 `~/.polaris`。API 密钥和 OAuth 凭据保存在该目录的私有 `credentials/<id>` 文件中，使用统一的 value/secrets 结构，不使用系统钥匙串。

插件使用 RPC 3。升级带有旧记忆库的安装时，应停服备份数据库，在副本转换召回记录和记忆设置，核对历史版本引用，再一起替换数据库、服务端与客户端。保留原始任务、证据与插件凭据。

```sh
./scripts/build-web.sh
cargo test --workspace --locked
python3 scripts/check-plugin-boundaries.py
for manifest in plugins/*/Cargo.toml; do
  cargo test --manifest-path "$manifest" --locked --all-features
done
npm run --prefix web/polaris-app check
```

- [最初设计草案](docs/supervisor-agent-design.md)
- [任务树与执行配置](docs/company-roles.md)
- [角色聊天与消息接收](docs/role-conversations.md)
- [自主记忆系统](docs/memory-system.md)
- [远程连接](docs/p2p-tunnel.md)
- [静态网页发布](docs/cloudflare-pages.md)

上下文压缩默认开启，入口为设置 → 上下文。触发依据、保留内容与运行限制见 [上下文管理](docs/context-management.md)。

## 许可证

Polaris 主项目、插件 SDK 及本仓库内的自有插件均采用 [GNU Affero General Public License v3.0 only (AGPL-3.0-only)](LICENSE)。第三方依赖仍适用其各自的许可证。

本仓库暂不接受外部 Pull Request。
