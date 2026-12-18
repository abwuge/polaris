use std::path::{Path, PathBuf};

pub fn polaris_home() -> PathBuf {
    if let Ok(env) = std::env::var("POLARIS_HOME") {
        return PathBuf::from(env);
    }
    if let Some(home) = dirs::home_dir() {
        return home.join(".polaris");
    }
    PathBuf::from(".polaris")
}

pub fn server_json_path(home: &Path) -> PathBuf {
    home.join("server.json")
}

pub fn desktop_json_path(home: &Path) -> PathBuf {
    home.join("desktop.json")
}

pub fn update_handoff_path(home: &Path) -> PathBuf {
    home.join("update-handoff.json")
}

pub fn server_lock_path(home: &Path) -> PathBuf {
    home.join("server.lock")
}

pub fn server_start_lock_path(home: &Path) -> PathBuf {
    home.join("server.start.lock")
}

pub fn device_token_path(home: &Path) -> PathBuf {
    home.join("device-token")
}

pub fn server_log_path(home: &Path) -> PathBuf {
    home.join("logs").join("server.log")
}

pub fn db_path(home: &Path) -> PathBuf {
    home.join("polaris.db")
}
