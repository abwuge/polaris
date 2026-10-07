# Polaris P2P Connectivity

Polaris uses WebRTC for remote connections. The public root exchanges offer, answer and ICE messages. Business protocol frames travel directly between the client and `polaris-server` over a DataChannel.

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
Settings → Connection identifies the registered server and also authenticates the
Polaris protocol after the DataChannel opens.

Data path:

```text
browser <==== WebRTC DataChannel direct path ====> polaris-server
```

Signaling path:

```text
browser <-- offer/answer/candidates only --> polaris.hxwu.top <-- offer/answer/candidates only --> polaris-server
```

## Run a signaling root

On a public host:

```sh
polaris-p2p rendezvous --bind 127.0.0.1:7777
```

Caddy terminates TLS:

```caddyfile
polaris.hxwu.top {
    reverse_proxy 127.0.0.1:7777
}
```

`polaris-server` handles registration and WebRTC connections itself. Local clients can connect directly to its `/ws` endpoint.
