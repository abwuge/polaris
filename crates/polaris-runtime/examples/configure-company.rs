//! Configure the company's models. Read the API key from stdin.
use polaris_plugin_sdk::credentials::save_api_key;
use polaris_runtime::settings::{ AppSettings, ProviderProfile, RoleSettings};
use polaris_runtime::Store;
use std::io::Read;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let arg = |name: &str| -> anyhow::Result<String> {
        args.windows(2)
            .find(|a| a[0] == name)
            .map(|a| a[1].clone())
            .ok_or_else(|| anyhow::anyhow!("missing {name}"))
    };
    let endpoint = arg("--endpoint")?;
    let high = arg("--high-model")?;
    let low = arg("--low-model")?;
    let home = std::env::var("POLARIS_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| {
            std::path::PathBuf::from(std::env::var("HOME").expect("HOME is required"))
                .join(".polaris")
        });
    std::fs::create_dir_all(&home)?;
    let mut key = String::new();
    std::io::stdin().read_to_string(&mut key)?;
    anyhow::ensure!(!key.trim().is_empty(), "API key must be supplied on stdin");
    let store = Store::open(home.join("polaris.db")).await?;
    let profile = ProviderProfile {
        id: "company".into(),
        name: "多角色模型".into(),
        protocol: "openai".into(),
        model_catalog_url: None, endpoint,
        default_model: high.clone(),
    };
    save_api_key(&profile.id, key.trim())
        .map_err(|_| anyhow::anyhow!("could not save private credential file"))?;
    store.put_provider(&profile).await?;
    let mut settings: AppSettings = store.load_app_settings().await?;
    let binding = |model: &str| RoleSettings {
        reasoning_effort: None,
        profile_id: profile.id.clone(),
        model_override: model.into(),
    };
    settings.executor = binding(&low);
    settings.primary_provider = profile.id.clone();
    settings.tech_director = binding(&high);
    settings.quality_gate = binding(&high);
    store.save_app_settings(&settings).await?;
    println!("Company models configured: assistant/technical/quality = {high}; executor = {low}. Key saved to the private Polaris credential file.");
    Ok(())
}
