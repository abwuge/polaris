use std::time::Duration;

use polaris_client::{Client, ConnectOptions, Transport};
use polaris_protocol::{ClientKind, Command, ServerEvent};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let token = std::env::args()
        .nth(1)
        .expect("usage: cli_subscriber <token> [host:port]");
    let host = std::env::args()
        .nth(2)
        .unwrap_or_else(|| "127.0.0.1:8787".to_string());

    let opts = ConnectOptions {
        url: format!("ws://{host}/ws"),
        token,
        client_id: uuid::Uuid::new_v4(),
        client_kind: ClientKind::Cli,
        transport: Transport::WebSocket,
    };

    let client = Client::connect(opts).await?;
    println!("connected");
    client.send(Command::ListProviders)?;
    client.send(Command::ListTasks)?;
    client.send(Command::GetSettings)?;

    let deadline = std::time::Instant::now() + Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), client.next_event()).await {
            Ok(Some(ev)) => match &ev {
                ServerEvent::HelloAccepted {
                    server_version,
                    server_id,
                } => {
                    println!("HelloAccepted v={server_version} id={server_id}");
                }
                ServerEvent::TaskList { tasks } => println!("TaskList: {} tasks", tasks.len()),
                ServerEvent::ProviderList {
                    providers,
                    pending_login_url: _,
                } => {
                    println!("ProviderList: {} providers", providers.len())
                }
                ServerEvent::Settings { settings } => {
                    println!("Settings: workspace={}", settings.default_workspace)
                }
                ServerEvent::Ok { correlation } => println!("Ok #{correlation}"),
                ServerEvent::Err {
                    correlation,
                    message,
                } => {
                    println!("Err #{correlation}: {message}")
                }
                other => println!("event: {other:?}"),
            },
            Ok(None) => {
                println!("disconnected");
                break;
            }
            Err(_) => {
                // keep waiting
            }
        }
    }
    Ok(())
}
