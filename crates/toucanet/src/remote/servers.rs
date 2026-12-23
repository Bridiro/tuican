//! The servers this user knows and their keys, in one file both apps share.
//! The key gives control of a bus, so only the owner can read the file, and
//! an app's own settings hold just the server's name.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::{Address, Key};

static FILE: OnceLock<PathBuf> = OnceLock::new();

/// Use this file instead of the user's own. For tests, before anything else.
pub fn use_file(path: PathBuf) {
    let _ = FILE.set(path);
}

pub fn path() -> Option<PathBuf> {
    FILE.get().cloned().or_else(|| {
        directories::ProjectDirs::from("", "", "toucanet")
            .map(|d| d.config_dir().join("servers.toml"))
    })
}

fn load(path: &Path) -> Result<BTreeMap<String, String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

fn edit(change: impl FnOnce(&mut BTreeMap<String, String>)) -> Result<(), String> {
    let path = path().ok_or("no home directory to keep servers in")?;
    // An unreadable file is an error rather than a fresh start, which would
    // throw away the keys in it.
    let mut all = load(&path)?;
    change(&mut all);
    let text = toml::to_string(&all).map_err(|e| e.to_string())?;
    write_private(&path, &text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Write a file only its owner may read, replacing the old one in one step.
pub fn write_private(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("tmp");
    // A leftover from a crash could have other permissions.
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(tmp, path)
}

/// `host:port` of every known server.
pub fn list() -> Vec<String> {
    let all = path().map(|p| load(&p)).transpose();
    match all {
        Ok(all) => all.unwrap_or_default().into_keys().collect(),
        Err(e) => {
            tracing::warn!("cannot read the server list: {e}");
            Vec::new()
        }
    }
}

pub fn key(server: &str) -> Result<Key, String> {
    let path = path().ok_or("no home directory to keep servers in")?;
    load(&path)?
        .get(server)
        .ok_or_else(|| {
            format!(
                "no key for {}: add it by its telecan:// address",
                super::short(server)
            )
        })?
        .parse()
}

/// Remember a server, or its new key.
pub fn add(address: &Address) -> Result<(), String> {
    edit(|all| {
        all.insert(address.server.clone(), address.key.to_hex());
    })
}

pub fn forget(server: &str) -> Result<(), String> {
    edit(|all| {
        all.remove(server);
    })
}
