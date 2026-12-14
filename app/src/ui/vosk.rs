use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

use anyhow::{bail, Result};
use azul_core::voice;
use sha2::{Digest, Sha256};

use super::cloud;

pub const URL: &str = "https://github.com/cerebrite/azul/releases/download/v1.6.1/vosk.zip";
const SIZE: u64 = 55_172_062;
const SHA256: &str = "209515705f7d0f4512b1377628d104de2208ebe885fdcc63ca1dcbc4c1d9a396";
const NO_WINDOW: u32 = 0x0800_0000;

pub fn download(url: &str, progress: impl Fn(u32)) -> Result<()> {
    let dir = voice::dir();
    fs::create_dir_all(&dir)?;
    let zip = dir.join("vosk.zip");
    let response = cloud::agent().get(url).config().timeout_global(None).build().call()?;
    let mut body = response.into_body().into_reader();
    let mut file = File::create(&zip)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let (mut done, mut shown) = (0u64, 0u32);
    loop {
        let read = body.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        hash.update(&buffer[..read]);
        done += read as u64;
        let percent = (done * 100 / SIZE).min(100) as u32;
        if percent != shown {
            shown = percent;
            progress(percent);
        }
    }
    drop(file);
    if format!("{:x}", hash.finalize()) != SHA256 {
        bail!("The download is corrupt");
    }
    let tar = PathBuf::from(std::env::var_os("SystemRoot").unwrap_or_default()).join("System32").join("tar.exe");
    let status = Command::new(tar)
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&dir)
        .creation_flags(NO_WINDOW)
        .status()?;
    if !status.success() {
        bail!("Could not unpack the download");
    }
    Ok(())
}
