pub fn credential_dir() -> std::result::Result<std::path::PathBuf, String> {
    if let Some(home) = std::env::var_os("POLARIS_HOME") {
        return Ok(std::path::PathBuf::from(home).join("credentials"));
    }
    dirs::home_dir()
        .map(|home| home.join(".polaris").join("credentials"))
        .ok_or_else(|| "could not locate user home for credentials".into())
}

fn credential_path(
    root: &std::path::Path,
    provider_id: &str,
) -> std::result::Result<std::path::PathBuf, String> {
    if provider_id.is_empty()
        || !provider_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("invalid provider id".into());
    }
    if root
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("credential directory must not be a symlink".into());
    }
    let path = root.join(provider_id);
    if path
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return Err("credential file must not be a symlink".into());
    }
    Ok(path)
}

pub fn save_api_key(provider_id: &str, key: &str) -> std::result::Result<(), String> {
    write_credential(&credential_dir()?, provider_id, key)
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    value: String,
    secrets: Vec<String>,
}

pub fn write_credential(root: &std::path::Path, provider_id: &str, key: &str) -> Result<(), String> {
    write_credential_with_secrets(root, provider_id, key, vec![key.to_owned()])
}

pub fn write_credential_with_secrets(
    root: &std::path::Path, provider_id: &str, key: &str, secrets: Vec<String>,
) -> Result<(), String> {
    use std::io::Write;
    let path = credential_path(root, provider_id)?;
    if key.is_empty() {
        return match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.to_string()),
        };
    }
    std::fs::create_dir_all(root).map_err(|e| e.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| e.to_string())?;
    }
    let mut file = tempfile::NamedTempFile::new_in(root).map_err(|e| e.to_string())?;
    let record = Credential { value: key.to_owned(), secrets: secrets.into_iter().filter(|s| !s.trim().is_empty()).collect() };
    serde_json::to_writer(&mut file, &record).map_err(|e| e.to_string())?;
    file.flush().map_err(|e| e.to_string())?;
    file.persist(path).map_err(|e| e.error.to_string())?;
    Ok(())
}

pub fn load_api_key(provider_id: &str) -> std::result::Result<Option<String>, String> {
    read_credential(&credential_dir()?, provider_id)
}

pub fn read_credential(
    root: &std::path::Path,
    provider_id: &str,
) -> std::result::Result<Option<String>, String> {
    let path = credential_path(root, provider_id)?;
    match std::fs::read_to_string(path) {
        Ok(value) => serde_json::from_str::<Credential>(&value).map(|r| Some(r.value)).map_err(|_| "invalid credential format; configure this account again".to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

pub fn wipe_api_key(provider_id: &str) -> std::result::Result<(), String> {
    save_api_key(provider_id, "")
}


/// All active and retained credentials use the same explicit redaction contract.
pub fn redaction_values(root: &std::path::Path) -> Result<Vec<String>, String> {
    let mut values = Vec::new();
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(values),
        Err(error) => return Err(error.to_string()),
    };
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry.file_name();
        let Some(id) = name.to_str() else { continue; };
        // NamedTempFile uses names outside the credential ID grammar.
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
            continue;
        }
        let path = credential_path(root, id)?;
        if !entry.file_type().map_err(|e| e.to_string())?.is_file() { continue; }
        let value = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let record: Credential = serde_json::from_str(&value)
            .map_err(|_| "invalid credential format; configure this account again".to_owned())?;
        values.extend(record.secrets.into_iter().filter(|s| !s.trim().is_empty()));
    }
    values.sort_by_key(|s| std::cmp::Reverse(s.len()));
    values.dedup();
    Ok(values)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_declare_redaction_values_without_provider_specific_parsing() {
        let dir = tempfile::tempdir().unwrap();
        write_credential(dir.path(), "api", "secret-a").unwrap();
        write_credential_with_secrets(dir.path(), "optional-plugin", "opaque", vec!["secret-b".into(), "secret-c".into()]).unwrap();
        assert_eq!(read_credential(dir.path(), "optional-plugin").unwrap().as_deref(), Some("opaque"));
        let values = redaction_values(dir.path()).unwrap();
        assert_eq!(values.len(), 3);
        for value in ["secret-a", "secret-b", "secret-c"] {
            assert!(values.iter().any(|v| v == value));
        }
        std::fs::write(dir.path().join("old"), "legacy secret").unwrap();
        assert!(read_credential(dir.path(), "old").is_err());
        assert!(redaction_values(dir.path()).is_err());
    }
}
