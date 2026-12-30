//! Settings kept between two runs, in the configuration folder of the user.

use std::io::ErrorKind;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::{env, fs, io};

use serde_json::{Value, json};

/// Folder of this application.
const FOLDER: &str = "ps5-wakeup";
/// Name of the settings file.
pub const FILE: &str = "config.json";
/// Addresses of consoles added by the user.
const ADDRESSES: &str = "addresses";

/// Path of the settings file, or `None` if the user has no home folder:
/// - Linux: `$XDG_CONFIG_HOME/ps5-wakeup`, by default `~/.config/ps5-wakeup`,
/// - macOS: `~/Library/Application Support/ps5-wakeup`,
/// - Windows: `%APPDATA%\ps5-wakeup`.
pub fn path() -> Option<PathBuf> {
    // Relative paths must be ignored (XDG Base Directory Specification).
    let folder = |name| {
        env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    let base = if cfg!(windows) {
        folder("APPDATA")
    } else if cfg!(target_os = "macos") {
        folder("HOME").map(|home| home.join("Library/Application Support"))
    } else {
        folder("XDG_CONFIG_HOME").or_else(|| folder("HOME").map(|home| home.join(".config")))
    };
    base.map(|base| base.join(FOLDER).join(FILE))
}

/// Read the addresses saved in the file `path`. There is none if it does
/// not exist.
pub fn load_addresses(path: &Path) -> Result<Vec<Ipv4Addr>, String> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let config: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    config[ADDRESSES]
        .as_array()
        .ok_or_else(|| format!("no \"{ADDRESSES}\" list"))?
        .iter()
        .map(|address| {
            address
                .as_str()
                .and_then(|address| address.parse().ok())
                .ok_or_else(|| format!("invalid address: {address}"))
        })
        .collect()
}

/// Save `addresses` in the file `path`, creating its folder if needed.
pub fn save_addresses(path: &Path, addresses: &[Ipv4Addr]) -> io::Result<()> {
    if let Some(folder) = path.parent() {
        fs::create_dir_all(folder)?;
    }
    let addresses: Vec<String> = addresses.iter().map(Ipv4Addr::to_string).collect();
    let config = json!({ ADDRESSES: addresses });
    // Replace the file at once: it is never left half written.
    let temporary = path.with_extension("tmp");
    fs::write(&temporary, format!("{config:#}\n"))?;
    fs::rename(&temporary, path)?;
    log::debug!("Addresses saved to {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_kept() {
        let folder = env::temp_dir().join(format!("ps5-wakeup-test-{}", std::process::id()));
        let path = folder.join(FOLDER).join(FILE);
        let addresses: Vec<Ipv4Addr> =
            vec!["10.0.0.1".parse().unwrap(), "192.168.1.10".parse().unwrap()];

        assert_eq!(load_addresses(&path), Ok(vec![]));
        for addresses in [&addresses[..], &addresses[..1], &[]] {
            save_addresses(&path, addresses).unwrap();
            assert_eq!(load_addresses(&path).unwrap(), addresses);
        }
        // Only the settings file is left.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);

        for text in [
            "",
            "not json",
            "{}",
            r#"{"addresses": "10.0.0.1"}"#,
            r#"{"addresses": ["10.0.0"]}"#,
            r#"{"addresses": [1]}"#,
        ] {
            fs::write(&path, text).unwrap();
            assert!(load_addresses(&path).is_err(), "{text}");
        }
        fs::remove_dir_all(&folder).unwrap();
    }
}
