# Sign in with ChatGPT & Subscription Inference

Polaris implements OpenAI's official **Sign in with ChatGPT (SIWC)** open-source / native-app token-sharing flow in the optional [`chatgpt-subscription`](../plugins/chatgpt-subscription/) plugin. No API key is required; authorization is scoped to the signed-in user and app registration.

Official references:
- [Token sharing for open-source & native apps](https://developers.openai.com/siwc/token-sharing-open-source)
- [Sign in](https://developers.openai.com/siwc/sign-in)
- [Profiles and sessions](https://developers.openai.com/siwc/profiles-and-sessions)
- [Models and inference](https://developers.openai.com/siwc/models-and-inference)
- [UI/UX guidelines](https://developers.openai.com/siwc/ui-ux-guidelines)

## Usage

1. Build and install the plugin (`./scripts/build-plugins.sh chatgpt-subscription`, then **Settings → Plugins → Install Plugin**).
2. Open **Settings → Models & Accounts**, click **Continue with ChatGPT**, and complete sign-in and subscription consent in the system browser.
3. Select a primary model from the account's available catalog. Account details provide re-authorization, sign-out, and a link to ChatGPT usage settings.

Identity sign-in and subscription inference authorization are separate: without the `chatgpt.tokens.use.direct` scope, the account is marked unauthorized for inference and cannot run tasks.

Because the OAuth callback listens on an ephemeral `127.0.0.1` port on the host running `polaris-server`, sign-in must be completed in a browser on that host. Once connected, remote web clients can use the authorized account. Model availability and quotas follow OpenAI's actual grant for the account.

## Implementation

- **Plugin architecture**: Runs as an isolated plugin process communicating with `polaris-server` over `polaris-plugin-sdk` RPC. `ChatGptProvider` combines `ChatGptAuth` (account registration, OAuth login, token refresh, revocation) and `ChatGptClient` (streaming Responses inference via `polaris-responses`), serving both task roles and memory reflection.
- **OAuth flow**: Initial registration uses `dynamic_agent_client`, app name `Polaris`, and a stable `ext_agent_host_id`. Authorization uses PKCE S256, random `state` and `nonce`, and `resource=https://api.openai.com/v1`. ID tokens are verified via OpenID discovery/JWKS (signature, algorithm, `iss`, `aud`, expiry, `nonce`). Re-sign-in binds back to the original account registration.
- **Model catalog & inference**: Models are listed from `/v1/models` with OAuth credentials. Inference calls `/v1/responses` with `stream: true` and `store: false`. Only `response.completed` counts as success; errors, incomplete outputs, and dropped streams fail explicitly. Canceling a task cancels in-flight calls.
- **Credential storage & refresh**: Registrations and tokens live in `<data-dir>/credentials/chatgpt-accounts` and host identity in `chatgpt-host` (Unix modes `0700` dir / `0600` file). Token refresh is serialized within `ChatGptAuth` and shared across execution roles and reflection. `invalid_grant` requires re-sign-in; transient network errors preserve registration for retry. Clients receive account status only—never OAuth tokens.
- **Sign-out & deletion**: Sign-out calls the official revocation endpoint before clearing local tokens while retaining the registration ID for re-auth. Deleting an account removes both the registration and settings references; if remote revocation cannot be confirmed, the UI links to ChatGPT account settings.

## Verification Scope

Automated tests cover PKCE/callback validation, consent denial, cancellation and retry, JWT/JWKS verification, model selection, streaming completion, and dropped-stream failure, plus browser-to-local-server flows for sign-in initiation, pending-state recovery across reloads, and cancellation. Live OpenAI endpoints (catalog, refresh, revocation, and real subscription inference) require manual verification with a real ChatGPT account.
