//! Finds new releases on GitHub, downloads PodBridge.exe, checks it against the SHA-256 digest GitHub publishes for the
//! asset, and swaps it in. The running exe cannot be overwritten but can be renamed, so the old file is moved aside, the
//! new one copied in its place and started; it deletes the old one on launch.

use crate::{log, settings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;
use std::{env, fmt, fs, io, thread};
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

/// "owner/repository" whose releases are installed.
const REPOSITORY: &str = "Brian95852/PodBridge";

pub const AFTER_UPDATE_ARGUMENT: &str = "--after-update";
const ASSET_NAME: &str = "PodBridge.exe";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    pub fn current() -> Version {
        // Without "-dev" and the like.
        let version = env!("CARGO_PKG_VERSION").split('-').next().unwrap_or_default();
        Version::parse(version).expect("version in Cargo.toml")
    }

    fn parse(text: &str) -> Option<Version> {
        let mut parts = text.trim_start_matches(['v', 'V']).split('.').map(|p| p.parse().ok());
        let version = Version(parts.next()??, parts.next()??, parts.next().unwrap_or(Some(0))?);
        parts.all(|p| p.is_some()).then_some(version)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

#[derive(Debug, PartialEq)]
pub struct UpdateInfo {
    pub version: Version,
    url: String,
    sha256: String,
    size: u64,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    browser_download_url: String,
    digest: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StagedFile {
    version: String,
    sha256: String,
}

type Result<T> = std::result::Result<T, String>;

fn folder() -> PathBuf {
    settings::folder().join("update")
}

fn staged_exe() -> PathBuf {
    folder().join(ASSET_NAME)
}

fn staged_info() -> PathBuf {
    folder().join("update.json")
}

fn get(url: &str, timeout: Duration) -> Result<ureq::Body> {
    let tls = TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build();
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .tls_config(tls)
        .https_only(true)
        .timeout_global(Some(timeout))
        .user_agent(format!("PodBridge/{}", Version::current()))
        .build()
        .into();
    Ok(agent.get(url).call().map_err(|e| e.to_string())?.into_body())
}

/// The latest release if it is newer than this build and has a verifiable PodBridge.exe.
pub fn check() -> Result<Option<UpdateInfo>> {
    let url = format!("https://api.github.com/repos/{REPOSITORY}/releases/latest");
    let json = get(&url, Duration::from_secs(30))?.read_to_string().map_err(|e| e.to_string())?;
    Ok(parse_release(&json, Version::current()))
}

fn parse_release(json: &str, current: Version) -> Option<UpdateInfo> {
    let release: Release = serde_json::from_str(json).ok()?;
    let version = Version::parse(&release.tag_name)?;
    if release.draft || release.prerelease || version <= current {
        return None;
    }
    let asset = release.assets.into_iter().find(|a| a.name == ASSET_NAME)?;
    // Without GitHub's digest the download cannot be verified, so it is not installed automatically.
    let sha256 = asset.digest?.strip_prefix("sha256:")?.to_uppercase();
    Some(UpdateInfo { version, url: asset.browser_download_url, sha256, size: asset.size })
}

/// Downloads and verifies the update into the staging folder. False if it does not match.
pub fn download(update: &UpdateInfo) -> Result<bool> {
    if staged().is_some_and(|(version, _)| version == update.version) {
        return Ok(true);
    }
    let partial = folder().join("PodBridge.exe.download");
    let io = |e: io::Error| e.to_string();
    fs::create_dir_all(folder()).map_err(io)?;
    let mut body = get(&update.url, Duration::from_secs(600))?;
    // One byte more than announced is enough to notice a file that is too long.
    let mut reader = body.as_reader();
    io::copy(&mut io::Read::take(&mut reader, update.size + 1), &mut fs::File::create(&partial).map_err(io)?)
        .map_err(io)?;

    let bytes = fs::read(&partial).map_err(io)?;
    if bytes.len() as u64 != update.size || sha256(&bytes) != update.sha256 {
        let _ = fs::remove_file(&partial);
        log!("Update {}: download did not match GitHub's SHA-256, discarded", update.version);
        return Ok(false);
    }
    fs::rename(&partial, staged_exe()).map_err(io)?;
    let info = StagedFile { version: update.version.to_string(), sha256: update.sha256.clone() };
    fs::write(staged_info(), serde_json::to_string(&info).map_err(|e| e.to_string())?).map_err(io)?;
    log!("Update {} downloaded and verified", update.version);
    Ok(true)
}

/// A verified update waiting in the staging folder that is newer than this build, with its hash.
pub fn staged() -> Option<(Version, String)> {
    let info: StagedFile = serde_json::from_str(&fs::read_to_string(staged_info()).ok()?).ok()?;
    let version = Version::parse(&info.version).filter(|v| *v > Version::current())?;
    staged_exe().exists().then_some((version, info.sha256))
}

/// Puts the staged exe in place of the running one and starts it. The caller must exit right after success; the new
/// process waits for this one to release the single-instance lock.
pub fn apply() -> Result<()> {
    let (version, expected) = staged().ok_or("no update ready")?;
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    // Checked again right before running it: the staging folder is writable by this user.
    if sha256(&fs::read(staged_exe()).map_err(|e| e.to_string())?) != expected {
        discard();
        return Err("staged file changed after download".into());
    }
    let old = exe.with_extension("old.exe");
    let _ = fs::remove_file(&old);
    // Fails in a folder that needs administrator rights, such as Program Files.
    fs::rename(&exe, &old).map_err(|e| e.to_string())?;
    if let Err(e) = fs::copy(staged_exe(), &exe) {
        let _ = fs::rename(&old, &exe); // Put the working version back.
        return Err(e.to_string());
    }
    discard();
    log!("Updated {} -> {version}, restarting", Version::current());
    Command::new(exe).arg(AFTER_UPDATE_ARGUMENT).spawn().map_err(|e| e.to_string())?;
    Ok(())
}

/// Removes the previous version's exe once the old process is gone.
pub fn clean_up_old_version() {
    let Ok(exe) = env::current_exe() else { return };
    thread::spawn(move || {
        let old = exe.with_extension("old.exe");
        for _ in 0..20 {
            if !old.exists() || fs::remove_file(&old).is_ok() {
                return;
            }
            thread::sleep(Duration::from_secs(1));
        }
    });
}

fn discard() {
    let _ = fs::remove_file(staged_exe());
    let _ = fs::remove_file(staged_info());
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02X}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r#"{"name":"PodBridge.exe","size":123,"browser_download_url":"https://example.invalid/PodBridge.exe","digest":"sha256:ab12cd"}"#;
    const ZIP: &str = r#"{"name":"PodBridge-BrowserExtension.zip","size":5,"browser_download_url":"https://example.invalid/x.zip","digest":"sha256:ff"}"#;

    fn parse(tag: &str, assets: &str, draft: bool) -> Option<UpdateInfo> {
        let json = format!(r#"{{"tag_name":"{tag}","draft":{draft},"prerelease":false,"assets":[{assets}]}}"#);
        parse_release(&json, Version(2, 1, 0))
    }

    #[test]
    fn release_parsing() {
        let newer = parse("v2.2.0", &format!("{ZIP},{EXE}"), false).unwrap();
        assert_eq!((newer.version, newer.size, newer.sha256.as_str()), (Version(2, 2, 0), 123, "AB12CD"));
        assert!(parse("v2.1.0", EXE, false).is_none() && parse("v2.0.0", EXE, false).is_none());
        assert!(parse("v3.0.0", ZIP, false).is_none());
        assert!(parse("v3.0.0", &EXE.replace("\"sha256:ab12cd\"", "null"), false).is_none());
        assert!(parse("v3.0.0", EXE, true).is_none());
        assert!(Version::parse("v10.0") > Version::parse("9.9.9") && Version::parse("latest").is_none());
    }
}
