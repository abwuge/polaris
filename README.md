# Polaris

Polaris 由助理接收目标，按任务需要直接执行或生成技术负责人和执行者。成员组成可伸缩的指挥树，独立质检在旁路监管执行。验收依据实际代码差异和检查结果，跨任务经验由自主记忆系统维护。

## 开始使用

打开 `Polaris.app`，桌面端自动启动并连接本机服务。

1. 在 **设置 → 模型与账号** 中连接 API。安装 ChatGPT 订阅插件后，也可以通过 **Continue with ChatGPT** 授权订阅，然后选择主模型。
2. 在任务页输入目标和工作目录，点击 **开始任务**。Polaris 根据目标和工作区负责验收。需要补充业务条件或指定命令时，打开任务页的**更多选项**。
3. 提交后进入角色组织树。点击角色查看聊天、工具结果和干涉；在角色聊天或群聊中发送补充来调整工作。

主模型按任务挑选其他角色使用的模型。需要指定偏好或手工覆盖时，打开 **模型与账号 → 高级模型设置**。记忆自主维护，用户可查看、编辑、撤销、锁定或关闭本任务记忆。

ChatGPT 接入采用官方 Sign in with ChatGPT 的开源及本机应用流程。登录必须在运行 Polaris 服务的电脑上完成。账号身份与订阅推理授权分别处理，模型和额度以账号实际授权为准。流程、文档来源及验证范围见 [ChatGPT 登录](docs/chatgpt-sign-in.md)。

## 构建桌面应用

开发环境需要 Rust 1.88+ 和 Node.js。macOS：

```sh
./scripts/build-web.sh
cargo build --release --locked --bin polaris-ui --bin polaris-server
./scripts/build-macos-app.sh
open -n target/release/Polaris.app
```

`web/polaris-app` 是 Svelte/TypeScript UI，桌面 WebView 和静态网页共用构建产物。`polaris-server` 持有持久数据和运行状态；客户端通过生成的协议类型通信。当前协议为 0.18，客户端与服务端一起更新。

## 插件

核心内置 API 模型和远程向量 API。可选插件各自放在源码根目录的 `plugins/`：

- `chatgpt-subscription` 提供 ChatGPT 订阅登录和推理。
- `local-memory-embeddings` 提供记忆的本地向量计算。
- `webrtc-remote-connection` 提供 WebRTC 连接、信令和浏览器组件。

运行 `./scripts/build-plugins.sh <目录名>` 生成独立插件包。包位于 `target/plugins/<目录名>`。在 **设置 → 插件** 选择插件包里的 `plugin.json` 安装。连接远程服务时，填写服务所在电脑上的清单路径。已安装的插件可停用、启用或卸载。停用和卸载保留已保存的账号、模型配置与记忆。

设置无法读取时，在设置中选择“恢复默认设置”，重新设置模型偏好、任务限额和记忆策略；已有 API 配置、凭据、任务和记忆数据保留。

数据默认位于 `~/.polaris`。API 密钥和 OAuth 凭据保存在该目录的私有 `credentials` 文件中，不使用系统钥匙串。

```sh
cargo test --workspace --locked
npm run --prefix web/polaris-app check
```

- [最初设计草案](docs/supervisor-agent-design.md)
- [任务树与执行配置](docs/company-roles.md)
- [角色聊天与消息接收](docs/role-conversations.md)
- [自主记忆系统](docs/memory-system.md)
- [远程连接](docs/p2p-tunnel.md)
- [静态网页发布](docs/cloudflare-pages.md)

上下文压缩默认开启，入口为设置 → 上下文。触发依据、保留内容与运行限制见 [上下文管理](docs/context-management.md)。
