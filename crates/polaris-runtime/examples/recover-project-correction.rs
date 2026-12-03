//! Recover one known public project correction from an existing local Store.
use polaris_runtime::Store;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [db, workspace, id] = args.as_slice() else {
        anyhow::bail!("usage: recover-project-correction DATABASE WORKSPACE MESSAGE_ID");
    };
    anyhow::ensure!(std::path::Path::new(db).is_file(), "existing database required");
    let id = id.parse()?;
    let workspace = std::fs::canonicalize(workspace)?;
    let store = Store::open(db).await?;
    let saved = store.recover_public_chat_correction(id, &workspace.to_string_lossy()).await?;
    anyhow::ensure!(saved, "no new authorized correction recorded for this message");
    println!("Recovered project correction {id}");
    Ok(())
}
