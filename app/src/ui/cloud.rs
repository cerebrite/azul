use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use azul_core::config::default_config_path;
use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};

pub const KEY_HEADER: &str = "X-Azul-Key";
const LIFETIME: u64 = 48 * 3600;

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
        .filter_map(|line| {
            let mut fields = line.split('\t');
            Some((fields.next()?.to_string(), fields.next()?.to_string()))
        })
        .collect()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

fn find<'a>(list: &'a str, name: &str, bytes: u64, now: u64) -> Option<&'a str> {
    list.lines().rev().find_map(|line| {
        let mut fields = line.split('\t');
        let (entry, id) = (fields.next()?, fields.next()?);
        let at: u64 = fields.next()?.parse().ok()?;
        let size: u64 = fields.next()?.parse().ok()?;
        (entry == name && size == bytes && now.saturating_sub(at) < LIFETIME).then_some(id)
    })
}

pub fn link(clip: &Path, bytes: u64, domain: &str) -> Option<String> {
    let list = std::fs::read_to_string(file("posted")).ok()?;
    find(&list, &name(clip), bytes, now()).map(|id| format!("https://{domain}/{id}"))
}

pub fn record(clip: &Path, url: &str, bytes: u64) -> Result<()> {
    let id = url.rsplit('/').next().unwrap_or_default();
    let mut list = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file("posted"))?;
    writeln!(list, "{}\t{id}\t{}\t{bytes}", name(clip), now())?;
    Ok(())
}

pub fn remove(clip: &Path, domain: &str) -> Result<()> {
    let (name, key) = (name(clip), key()?);
    for (_, id) in posted().into_iter().filter(|(n, _)| *n == name) {
        agent()
            .delete(format!("https://{domain}/{id}"))
            .header(KEY_HEADER, &key)
            .call()?;
    }
    let rest: String = std::fs::read_to_string(file("posted"))
        .unwrap_or_default()
        .lines()
        .filter(|line| line.split('\t').next() != Some(name.as_str()))
        .map(|line| format!("{line}\n"))
        .collect();
    std::fs::write(file("posted"), rest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reuses_only_a_live_link_for_the_same_file() {
        let list = "a.mp4\told\na.mp4\tid\t1000\t5\n";
        assert_eq!(super::find(list, "a.mp4", 5, 1001), Some("id"));
        assert_eq!(super::find(list, "a.mp4", 6, 1001), None);
        assert_eq!(super::find(list, "b.mp4", 5, 1001), None);
        assert_eq!(super::find(list, "a.mp4", 5, 1000 + super::LIFETIME), None);
    }
}
