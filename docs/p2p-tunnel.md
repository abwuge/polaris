# Remote Access (WebRTC P2P)

Polaris uses WebRTC for remote client-to-server connectivity via the optional [`webrtc-remote-connection`](../plugins/webrtc-remote-connection/) plugin. A lightweight signaling server exchanges SDP offer/answer and ICE candidates only; all Polaris protocol frames travel directly between the client and `polaris-server` over a WebRTC DataChannel.

Direct mode intentionally configures no TURN relay—if ICE cannot establish a direct candidate pair, the connection fails rather than relaying task data through the signaling host.

## Setup

1. Build the plugin package:
   ```sh
   ./scripts/build-plugins.sh webrtc-remote-connection
   ```
2. On the host running `polaris-server`, install `target/plugins/webrtc-remote-connection.zip` in **Settings → Plugins** and configure the signaling URL (for example `wss://polaris.example.com/p2p`).
3. On remote clients, install the same plugin ZIP under **Settings → Plugins**, then enter the signaling URL and the server's device token in **Settings → Connection & Appearance**.

Data path:

```text
browser <==== WebRTC DataChannel direct path ====> polaris-server
```

Signaling path:

```text
browser <-- offer/answer/candidates only --> polaris.example.com <-- offer/answer/candidates only --> polaris-server
```

## Running a Signaling Rendezvous Server

On a public host:

```sh
unzip target/plugins/webrtc-remote-connection.zip polaris-p2p
./polaris-p2p rendezvous --bind 127.0.0.1:7777
```

Terminate TLS in front of it (for example with Caddy):

```caddyfile
polaris.example.com {
    reverse_proxy 127.0.0.1:7777
}
```

`polaris-server` handles registration and WebRTC peering automatically. Local clients can continue connecting directly to its `/ws` endpoint.
