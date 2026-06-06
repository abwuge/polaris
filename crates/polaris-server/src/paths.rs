use std::path::PathBuf;

pub fn polaris_home() -> PathBuf {
    if let Ok(env) = std::env::var("POLARIS_HOME") {
        return PathBuf::from(env);
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".polaris");
    }
    PathBuf::from(".polaris")
}

pub fn server_json_path(home: &PathBuf) -> PathBuf {
    home.join("server.json")
}

pub fn server_lock_path(home: &PathBuf) -> PathBuf {
    home.join("server.lock")
}

pub fn device_token_path(home: &PathBuf) -> PathBuf {
    home.join("device-token")
}

pub fn server_log_path(home: &PathBuf) -> PathBuf {
    home.join("logs").join("server.log")
}

pub fn db_path(home: &PathBuf) -> PathBuf {
    home.join("polaris.db")
}
