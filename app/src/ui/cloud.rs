use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::Result;
use azul_core::config::default_config_path;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

pub const KEY_HEADER: &str = "X-Azul-Key";

fn file(name: &str) -> PathBuf {
    default_config_path().with_file_name(name)
}

fn name(clip: &Path) -> String {
    clip.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

pub fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::config::Config::builder()
        .tls_config(
            TlsConfig::builder()
                .provider(TlsProvider::NativeTls)
                .root_certs(RootCerts::PlatformVerifier)
                .build(),
        )
        .timeout_global(Some(Duration::from_secs(60)))
        .build()
        .new_agent()
}

pub fn key() -> Result<String> {
    let path = file("secret");
    if let Ok(key) = std::fs::read_to_string(&path) {
        return Ok(key);
    }
    let mut bytes = [0u8; 32];
    unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    let key: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(path, &key)?;
    Ok(key)
}

pub fn posted() -> Vec<(String, String)> {
    std::fs::read_to_string(file("posted"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .map(|(name, id)| (name.to_string(), id.to_string()))
        .collect()
}

pub fn record(clip: &Path, url: &str) -> Result<()> {
    let id = url.rsplit('/').next().unwrap_or_default();
    let mut list = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file("posted"))?;
    writeln!(list, "{}\t{id}", name(clip))?;
    Ok(())
}

pub fn remove(clip: &Path, domain: &str) -> Result<()> {
    let (name, key) = (name(clip), key()?);
    let (mine, rest): (Vec<_>, Vec<_>) = posted().into_iter().partition(|(n, _)| *n == name);
    for (_, id) in mine {
        agent()
            .delete(format!("https://{domain}/{id}"))
            .header(KEY_HEADER, &key)
            .call()?;
    }
    let rest: String = rest.iter().map(|(n, id)| format!("{n}\t{id}\n")).collect();
    std::fs::write(file("posted"), rest)?;
    Ok(())
}
