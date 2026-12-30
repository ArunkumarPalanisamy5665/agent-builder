use anyhow::{Context, Result};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

/// Primary: macOS Keychain via `security`. Fallback: `0600` `.env` file in `~/.config/master-agent/.env`.
pub fn get_api_key(env_name: &str, keychain_service: &str) -> Option<String> {
    if env_name.eq_ignore_ascii_case("NONE") {
        return Some(String::new());
    }
    if let Ok(v) = std::env::var(env_name) {
        let trimmed = v.trim().to_string();
        if !trimmed.is_empty() {
            return Some(trimmed);
        }
    }
    if let Some(v) = keychain_get(keychain_service) {
        if !v.trim().is_empty() {
            return Some(v.trim().to_string());
        }
    }
    if let Ok(map) = read_env_file(&fallback_env_path()) {
        if let Some(v) = map.get(env_name) {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                return Some(trimmed);
            }
        }
    }
    None
}

pub fn set_api_key(env_name: &str, keychain_service: &str, value: &str) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        anyhow::bail!("API key cannot be empty");
    }
    if cfg!(target_os = "macos") && keychain_set(keychain_service, trimmed).is_ok() {
        return Ok("macOS Keychain".to_string());
    }
    let path = fallback_env_path();
    let mut map = read_env_file(&path).unwrap_or_default();
    map.insert(env_name.to_string(), trimmed.to_string());
    write_env_file(&path, &map)?;
    Ok(format!("{} (mode 0600)", path.display()))
}

pub fn delete_api_key(env_name: &str, keychain_service: &str) -> Result<()> {
    if cfg!(target_os = "macos") {
        let _ = Command::new("security")
            .args(["delete-generic-password", "-s", keychain_service, "-a", "api_key"])
            .output();
    }
    let path = fallback_env_path();
    if path.exists() {
        let mut map = read_env_file(&path).unwrap_or_default();
        map.remove(env_name);
        write_env_file(&path, &map)?;
    }
    Ok(())
}

fn keychain_get(service: &str) -> Option<String> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = Command::new("security")
        .args(["find-generic-password", "-s", service, "-a", "api_key", "-w"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok().map(|s| s.trim().to_string())
}

fn keychain_set(service: &str, value: &str) -> Result<()> {
    let status = Command::new("security")
        .args([
            "add-generic-password",
            "-U",
            "-s",
            service,
            "-a",
            "api_key",
            "-w",
            value,
        ])
        .status()
        .context("Failed to execute macOS `security` command")?;
    if !status.success() {
        anyhow::bail!("macOS Keychain returned non-zero status");
    }
    Ok(())
}

fn fallback_env_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("master-agent")
        .join(".env")
}

fn read_env_file(path: &Path) -> Result<HashMap<String, String>> {
    let mut map = HashMap::new();
    if !path.exists() {
        return Ok(map);
    }
    let raw = fs::read_to_string(path)?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    Ok(map)
}

fn write_env_file(path: &Path, map: &HashMap<String, String>) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort();
    let mut out = String::new();
    for k in keys {
        out.push_str(&format!("{}=\"{}\"\n", k, map[k]));
    }
    fs::write(path, out)?;
    #[cfg(unix)]
    {
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}
