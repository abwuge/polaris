# Polaris P2P Connectivity

Polaris uses WebRTC for remote connections. The signaling server exchanges offer, answer and ICE messages. Business protocol frames travel directly between the client and `polaris-server` over a DataChannel.

WebRTC direct mode has no TURN server configured. That is intentional: if ICE
cannot establish a direct candidate pair, the connection fails instead of
falling back to relaying task data through the root.

## WebRTC direct mode

Build the package with `./scripts/build-plugins.sh webrtc-remote-connection`. In **Settings → Plugins**, install the package on the Polaris server and save its signaling address, such as `wss://polaris.example.com/p2p`. Install the browser component on each client that will use WebRTC. The browser component can also be imported from the package’s `transport.js` file.
In Settings → Connection, enter the same URL and the server’s device token.
The token identifies the registered server and authenticates the connection.

Data path:

```text
browser <==== WebRTC DataChannel direct path ====> polaris-server
```

Signaling path:

```text
browser <-- offer/answer/candidates only --> polaris.example.com <-- offer/answer/candidates only --> polaris-server
```

## Run a signaling root

On a public host:

```sh
target/plugins/webrtc-remote-connection/polaris-p2p rendezvous --bind 127.0.0.1:7777
```

Caddy terminates TLS:

```caddyfile
polaris.example.com {
    reverse_proxy 127.0.0.1:7777
}
```

`polaris-server` handles registration and WebRTC connections itself. Local clients can connect directly to its `/ws` endpoint.
