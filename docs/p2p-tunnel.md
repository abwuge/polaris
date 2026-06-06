# Polaris P2P Connectivity

Polaris has two remote connectivity modes:

1. **WebRTC direct mode** — default for the hosted web client. The public root
   only exchanges signaling messages (offer/answer/ICE candidates). Polaris
   protocol frames flow over a browser WebRTC DataChannel directly between the
   web client and `polaris-server`.
2. **Legacy relay sidecar mode** — available through the `polaris-p2p` CLI for
   local native clients. This mode relays bytes through the public root and is
   not the default hosted web path.

WebRTC direct mode has no TURN server configured. That is intentional: if ICE
cannot establish a direct candidate pair, the connection fails instead of
falling back to relaying task data through the root.

## WebRTC direct mode

`polaris-server` registers itself with the public root automatically unless
started with `--no-p2p`. The registration key is the device token stored in
`~/.polaris/device-token` and surfaced in `~/.polaris/server.json`.

The hosted web client uses:

```text
wss://polaris.hxwu.top/p2p
```

as a signaling endpoint when the URL field is left empty. The token entered in
the login form identifies the registered server and also authenticates the
Polaris protocol after the DataChannel opens.

Data path:

```text
browser <==== WebRTC DataChannel direct path ====> polaris-server
```

Signaling path:

```text
browser <-- offer/answer/candidates only --> polaris.hxwu.top <-- offer/answer/candidates only --> polaris-server
```

## Legacy relay sidecar mode

`polaris-p2p` is an independent endpoint for reaching a `polaris-server` from a
native client when the server is behind NAT or does not expose a public inbound
port. This mode is relay-assisted.

It has three modes:

1. `rendezvous` runs on a public machine and pairs sidecars by `session`.
2. `server` runs beside `polaris-server` and dials out to the rendezvous.
3. `client` runs beside the UI/CLI and opens a local TCP port.

The existing WebSocket protocol is unchanged. Point the client at the local
sidecar URL printed by `polaris-p2p client`, then keep using the normal
`server.json` token.

The public rendezvous transport is WebSocket. The built-in root rendezvous is
`polaris.hxwu.top`, which sidecars normalize to `wss://polaris.hxwu.top/p2p`.
Override `--rendezvous` only for tests or private roots.

## Example

On a public host:

```sh
polaris-p2p rendezvous --bind 127.0.0.1:7777
```

Caddy can then terminate TLS:

```caddyfile
polaris.hxwu.top {
    reverse_proxy 127.0.0.1:7777
}
```

On the machine running `polaris-server`, using the port from
`~/.polaris/server.json`:

```sh
polaris-p2p server \
  --session my-device \
  --secret 'replace-with-a-long-random-secret' \
  --target 127.0.0.1:49152
```

On the client machine:

```sh
polaris-p2p client \
  --session my-device \
  --secret 'replace-with-a-long-random-secret' \
  --listen 127.0.0.1:0
```

The client sidecar prints:

```text
POLARIS_P2P_WS_URL ws://127.0.0.1:<port>/ws
```

Use that URL with the original Polaris device token.

## Legacy Notes

This sidecar is relay-assisted traversal: both private-side processes initiate
outbound WSS connections to the public rendezvous, and the rendezvous pairs the
byte streams. It intentionally preserves the current Polaris WebSocket transport
so the UI, CLI, server auth, and wire protocol do not need a parallel P2P
implementation.
