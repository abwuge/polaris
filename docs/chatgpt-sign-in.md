# ChatGPT 登录与订阅推理

Polaris 使用 OpenAI 官方 **Sign in with ChatGPT（SIWC）** 的开源、本机应用 token-sharing 流程。官方文档明确包含个人自用应用和开源客户端；授权范围为当前用户和应用注册实例，不需要 API key。查阅于 2026-10-07。

- [开源及本机应用授权](https://developers.openai.com/siwc/token-sharing-open-source)
- [登录](https://developers.openai.com/siwc/sign-in)
- [账号与会话](https://developers.openai.com/siwc/profiles-and-sessions)
- [模型及推理](https://developers.openai.com/siwc/models-and-inference)
- [界面规范](https://developers.openai.com/siwc/ui-ux-guidelines)

## 使用

在 **设置 → 模型与账号** 点击 **Continue with ChatGPT**，在系统浏览器完成登录和订阅授权。登录后自动读取账号可用模型，选取默认模型；也可在该账号的设置中切换模型、重新授权、退出或查看用量。

身份登录成功不等于订阅已授权。未获得 `chatgpt.tokens.use.direct` 时显示“订阅未授权”，该账号不能用于任务推理。用量入口打开 ChatGPT 的额度设置。

登录回调监听运行服务的电脑上的 `127.0.0.1` 临时端口，因此远程网页客户端须在服务所在电脑的浏览器完成登录。完成后远程客户端可使用该服务已连接的账号。模型、额度和可用性由 OpenAI 对该账号的实际授权决定。

## 实现

`ChatGptAuth` 持有账号注册、OAuth 登录、刷新和撤销；`ChatGptClient` 负责 Responses 请求及流式结果；`Models` 组合 API 客户端与 ChatGPT 客户端，供业务角色和记忆反思共用。

首次授权使用 `dynamic_agent_client`、应用名 Polaris 和稳定的 `ext_agent_host_id`。授权请求包含 PKCE S256、随机 state、nonce 及 `resource=https://api.openai.com/v1`。回调取得 issued client_id，交换凭据时使用该 ID、code_verifier 和同一 redirect_uri。通过 OpenID discovery/JWKS 校验 ID token 的签名、算法、issuer、audience、有效期和 nonce；重新登录绑定原账号注册。

模型通过 OAuth 请求 `/v1/models` 读取可列出的条目，推理通过 `/v1/responses`，使用 `stream:true`、`store:false`。只有 `response.completed` 才算完成；失败、不完整输出和断流均返回失败。取消任务会取消正在等待的模型调用。

OAuth 注册和 token 保存在 `<data-dir>/credentials/chatgpt-accounts`；主机标识保存在 `chatgpt-host`。Unix 目录权限为 0700、文件权限为 0600。刷新由同一认证对象串行处理，业务角色与反思共享更新结果。明确 `invalid_grant` 要求重新登录，网络故障保留注册供重试。

退出先尝试官方 revocation endpoint，再清除本地 token，保留注册 ID 供重新授权。删除账号同时清除注册和设置中的引用；远程撤销未确认时界面提供 ChatGPT 设置中的处理入口。客户端收到账号状态，不会收到 OAuth token。

## 验证范围

自动化覆盖 PKCE/回调状态、授权拒绝、登录取消与重试、JWT 签名及身份字段校验、模型自动选择、流式完成与断流失败。浏览器与真实本机服务覆盖登录入口、授权 URL、刷新页面恢复待登录状态及取消。

本次未通过真实 ChatGPT 账号完成授权，也未执行真实订阅模型推理；模型目录、刷新和撤销的线上行为仍需真实账号验证。自动化通过不能替代这一验证。
