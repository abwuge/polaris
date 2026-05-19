# Polaris P2P Tunnel

`polaris-p2p` is an independent fourth endpoint for reaching a
`polaris-server` from a client when the server is behind NAT or does not expose
a public inbound port.

It has three modes:

1. `rendezvous` runs on a public machine and pairs sidecars by `session`.
2. `server` runs beside `polaris-server` and dials out to the rendezvous.
3. `client` runs beside the UI/CLI and opens a local TCP port.

The existing WebSocket protocol is unchanged. Point the client at the local
sidecar URL printed by `polaris-p2p client`, then keep using the normal
`server.json` token.

The public rendezvous transport is WebSocket. In production it should be served
as WSS behind Caddy, for example `wss://polaris.hxwu.top/p2p`. Passing only
`polaris.hxwu.top` is normalized to that URL by the sidecars.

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
  --rendezvous polaris.hxwu.top \
  --session my-device \
  --secret 'replace-with-a-long-random-secret' \
  --target 127.0.0.1:49152
```

On the client machine:

```sh
polaris-p2p client \
  --rendezvous polaris.hxwu.top \
  --session my-device \
  --secret 'replace-with-a-long-random-secret' \
  --listen 127.0.0.1:0
```

The client sidecar prints:

```text
POLARIS_P2P_WS_URL ws://127.0.0.1:<port>/ws
```

Use that URL with the original `polaris-server` token.

## Notes

This sidecar is relay-assisted traversal: both private-side processes initiate
outbound WSS connections to the public rendezvous, and the rendezvous pairs the
byte streams. It intentionally preserves the current Polaris WebSocket transport
so the UI, CLI, server auth, and wire protocol do not need a parallel P2P
implementation.
