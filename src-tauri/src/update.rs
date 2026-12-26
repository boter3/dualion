//! Looking for a newer release of this fork on GitHub (the latest published
//! release; drafts and pre-releases are not offered). Releases are tagged
//! `fork-v<upstream version>-<fork revision>`, e.g. `fork-v0.2.1-2`.
//!
//! The Windows portable build can also install the update: the ZIP of the
//! release is downloaded, its signature checked, and `Dualion.exe` swapped.
//! Windows lets a running executable be renamed, so the old one steps aside
//! as `Dualion.old.exe` and is deleted once the new one shows its UI.

use crate::error::{AppError, AppResult};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const LATEST: &str = "https://api.github.com/repos/boter3/dualion/releases/latest";

/// Release of the fork on top of the upstream version: raise it for another
/// release of the same upstream version, back to 1 after merging a new one.
/// `scripts/release-portable.ps1` reads it from here.
const FORK_REVISION: u64 = 1;

/// The signed asset of a release; its signature is `<name>.sig`.
const ASSET_SUFFIX: &str = "_x64_portable.zip";

/// Public half of the key `scripts/release-portable.ps1` signs with.
const PUBLIC_KEY: &str = "RWQKyfiV5G1bA8Ihe8zYggegFJ5XYbjWuVN/mWddMqWUC3ynPdu21qjp";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    /// The version running now.
    pub current: String,
    /// The latest released version.
    pub latest: String,
    /// Newer than the running one.
    pub available: bool,
    /// Dualion can install it itself (otherwise: download by hand).
    pub installable: bool,
    /// Release page with the downloads.
    pub url: String,
    /// Release notes (Markdown).
    pub notes: String,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

impl Release {
    /// The portable ZIP and its signature.
    fn portable(&self) -> Option<(&Asset, &Asset)> {
        let zip = self.assets.iter().find(|a| a.name.ends_with(ASSET_SUFFIX))?;
        let sig = self.assets.iter().find(|a| a.name.strip_suffix(".sig") == Some(zip.name.as_str()))?;
        Some((zip, sig))
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    // The system TLS (the only one built in).
    let tls = ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).build();
    ureq::Agent::config_builder()
        .tls_config(tls)
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_global(Some(timeout))
        .build()
        .into()
}

fn get(agent: &ureq::Agent, url: &str, accept: &str) -> AppResult<ureq::http::Response<ureq::Body>> {
    agent
        .get(url)
        .header("Accept", accept)
        // GitHub requires a User-Agent; only the app name and version.
        .header("User-Agent", concat!("Dualion/", env!("CARGO_PKG_VERSION")))
        .call()
        .map_err(|e| AppError::other(format!("Cannot reach GitHub: {e}")))
}

fn latest_url() -> String {
    // Development builds can be pointed at a test server.
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("DUALION_UPDATE_URL") {
        return url;
    }
    LATEST.to_string()
}

fn latest() -> AppResult<Release> {
    get(&agent(Duration::from_secs(15)), &latest_url(), "application/vnd.github+json")?
        .body_mut()
        .read_json()
        .map_err(|e| AppError::other(format!("Unexpected answer from GitHub: {e}")))
}

fn current_version(upstream: &str) -> String {
    format!("{upstream}-{FORK_REVISION}")
}

pub fn check(upstream: &str) -> AppResult<UpdateInfo> {
    let current = current_version(upstream);
    let r = latest()?;
    let latest = version_of_tag(&r.tag_name).to_string();
    let available = newer(&latest, &current);
    Ok(UpdateInfo {
        available,
        installable: available && r.portable().is_some() && install::possible(),
        current,
        latest,
        url: r.html_url,
        notes: r.body.unwrap_or_default(),
    })
}

/// Checks that `data` was signed with the fork's key as version `version`.
/// The version is part of the signed comment, so an older release cannot be
/// passed off as a new one. `sig` is the `.sig` file of `tauri signer`.
fn verify(data: &[u8], sig: &str, version: &str) -> AppResult<()> {
    use base64::Engine;
    let bad = |what: &str| AppError::other(format!("The update is not signed correctly: {what}"));
    let text = base64::engine::general_purpose::STANDARD.decode(sig.trim()).map_err(|_| bad("unreadable signature"))?;
    let text = String::from_utf8(text).map_err(|_| bad("unreadable signature"))?;
    let sig = minisign_verify::Signature::decode(&text).map_err(|e| bad(&e.to_string()))?;
    let key = minisign_verify::PublicKey::from_base64(PUBLIC_KEY).map_err(|e| bad(&e.to_string()))?;
    key.verify(data, &sig, false).map_err(|e| bad(&e.to_string()))?;
    let signed = sig.trusted_comment().split('\t').find_map(|f| f.strip_prefix("version:"));
    if signed != Some(version) {
        return Err(bad("made for another version"));
    }
    Ok(())
}

pub use install::{finish, install, wait_for_previous};

#[cfg(windows)]
mod install {
    use super::*;
    use crate::error::ErrorCode;
    use std::io::{Cursor, Read};
    use std::path::{Path, PathBuf};

    /// Set for the new process: id of the old one, which is about to exit.
    const PREVIOUS: &str = "DUALION_UPDATED_FROM";
    const MAX_ZIP: u64 = 300 << 20;
    const MAX_EXE: u64 = 500 << 20;

    /// `Dualion.exe` -> `Dualion.old.exe`.
    fn sibling(exe: &Path, tag: &str) -> PathBuf {
        let stem = exe.file_stem().unwrap_or_default().to_string_lossy();
        exe.with_file_name(format!("{stem}.{tag}.exe"))
    }

    /// Only the portable build in a writable folder replaces itself.
    pub fn possible() -> bool {
        if !cfg!(target_arch = "x86_64") || crate::detect_portable_dir().is_none() {
            return false;
        }
        let Ok(exe) = std::env::current_exe() else { return false };
        let probe = sibling(&exe, "new");
        let ok = std::fs::write(&probe, b"").is_ok();
        let _ = std::fs::remove_file(&probe);
        ok
    }

    /// Downloads, checks and swaps in version `version`, then starts it; the
    /// caller exits afterwards. `busy` is asked right before the swap.
    pub fn install(upstream: &str, version: &str, busy: impl Fn() -> bool, progress: impl FnMut(u64, u64)) -> AppResult<()> {
        let r = latest()?;
        let found = version_of_tag(&r.tag_name);
        if found != version || !newer(found, &current_version(upstream)) {
            return Err(AppError::other("The latest release has changed, check for updates again."));
        }
        let (zip, sig) = r.portable().ok_or_else(|| AppError::unsupported("The release has no signed portable build."))?;
        if !possible() {
            return Err(AppError::unsupported("Dualion cannot replace itself in this folder."));
        }
        let agent = agent(Duration::from_secs(30 * 60));
        let sig = get(&agent, &sig.browser_download_url, "application/octet-stream")?
            .body_mut()
            .with_config()
            .limit(16 << 10)
            .read_to_string()
            .map_err(|e| AppError::other(format!("Download failed: {e}")))?;
        let data = download(&agent, &zip.browser_download_url, progress)?;
        verify(&data, &sig, version)?;
        let program = extract(&data)?;

        let exe = std::env::current_exe()?;
        let new = sibling(&exe, "new");
        std::fs::write(&new, &program).map_err(|e| {
            let _ = std::fs::remove_file(&new);
            AppError::io(e, &new)
        })?;
        if busy() {
            let _ = std::fs::remove_file(&new);
            return Err(AppError::new(ErrorCode::Busy, "File operations are still running."));
        }
        swap(&exe, &new, |exe| {
            std::process::Command::new(exe).env(PREVIOUS, std::process::id().to_string()).spawn().map(|_| ())
        })
    }

    fn download(agent: &ureq::Agent, url: &str, mut progress: impl FnMut(u64, u64)) -> AppResult<Vec<u8>> {
        let mut res = get(agent, url, "application/octet-stream")?;
        let total = res.body().content_length().unwrap_or(0);
        let mut reader = res.body_mut().as_reader().take(MAX_ZIP + 1);
        let mut data = Vec::new();
        let mut buf = vec![0u8; 256 << 10];
        loop {
            let n = reader.read(&mut buf).map_err(|e| AppError::other(format!("Download failed: {e}")))?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            progress(data.len() as u64, total);
        }
        if data.len() as u64 > MAX_ZIP {
            return Err(AppError::other("The update is too large."));
        }
        Ok(data)
    }

    /// `Dualion.exe` out of the release ZIP.
    fn extract(zip: &[u8]) -> AppResult<Vec<u8>> {
        let mut zip = zip::ZipArchive::new(Cursor::new(zip))?;
        for i in 0..zip.len() {
            let f = zip.by_index(i)?;
            if f.name()?.rsplit(['/', '\\']).next() != Some("Dualion.exe") {
                continue;
            }
            let mut out = Vec::new();
            f.take(MAX_EXE).read_to_end(&mut out)?;
            if out.starts_with(b"MZ") {
                return Ok(out);
            }
        }
        Err(AppError::other("The update does not contain Dualion.exe."))
    }

    /// Puts `new` in the place of `exe` and starts it. When anything fails,
    /// the original is back in its place.
    fn swap(exe: &Path, new: &Path, start: impl Fn(&Path) -> std::io::Result<()>) -> AppResult<()> {
        let old = sibling(exe, "old");
        let done = (|| {
            if old.exists() {
                std::fs::remove_file(&old).map_err(|e| AppError::io(e, &old))?;
            }
            std::fs::rename(exe, &old).map_err(|e| AppError::io(e, exe))?;
            std::fs::rename(new, exe).and_then(|_| start(exe)).map_err(|e| {
                let _ = std::fs::remove_file(exe);
                let _ = std::fs::rename(&old, exe);
                AppError::io(e, exe)
            })
        })();
        if done.is_err() {
            let _ = std::fs::remove_file(new);
        }
        done
    }

    /// Called first thing after start: the old process still writes its
    /// settings and index while it exits.
    pub fn wait_for_previous() {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        let Ok(pid) = std::env::var(PREVIOUS) else { return };
        // Not for programs started from Dualion.
        std::env::remove_var(PREVIOUS);
        let Ok(pid) = pid.parse::<u32>() else { return };
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                WaitForSingleObject(h, 15_000);
                let _ = CloseHandle(h);
            }
        }
    }

    /// The UI is up, so the version replaced by an update can go.
    pub fn finish() {
        if crate::detect_portable_dir().is_none() {
            return;
        }
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::fs::remove_file(sibling(&exe, "old"));
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn setup(name: &str) -> (PathBuf, PathBuf, PathBuf) {
            let dir = std::env::temp_dir().join(format!("dualion-update-{name}-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&dir).unwrap();
            let (exe, new) = (dir.join("Dualion.exe"), dir.join("Dualion.new.exe"));
            std::fs::write(&exe, "1").unwrap();
            std::fs::write(&new, "2").unwrap();
            // Left over from an earlier update.
            std::fs::write(dir.join("Dualion.old.exe"), "0").unwrap();
            (dir, exe, new)
        }

        #[test]
        fn swaps_the_executable() {
            let (dir, exe, new) = setup("ok");
            swap(&exe, &new, |_| Ok(())).unwrap();
            assert_eq!(std::fs::read(&exe).unwrap(), b"2");
            assert_eq!(std::fs::read(dir.join("Dualion.old.exe")).unwrap(), b"1");
            assert!(!new.exists());
            std::fs::remove_dir_all(dir).unwrap();
        }

        #[test]
        fn restores_the_executable_when_the_new_one_does_not_start() {
            let (dir, exe, new) = setup("fail");
            assert!(swap(&exe, &new, |_| Err(std::io::Error::other("no"))).is_err());
            assert_eq!(std::fs::read(&exe).unwrap(), b"1");
            assert!(!new.exists() && !dir.join("Dualion.old.exe").exists());
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}

#[cfg(not(windows))]
mod install {
    use super::*;

    pub fn possible() -> bool {
        false
    }

    pub fn install(_upstream: &str, _version: &str, _busy: impl Fn() -> bool, _progress: impl FnMut(u64, u64)) -> AppResult<()> {
        Err(AppError::unsupported("Only the Windows portable build updates itself."))
    }

    pub fn wait_for_previous() {}

    pub fn finish() {}
}

/// "fork-v0.2.1-2" -> "0.2.1-2".
fn version_of_tag(tag: &str) -> &str {
    tag.trim_start_matches("fork-").trim_start_matches(['v', 'V'])
}

/// "0.1.10-1" > "0.1.9-3" > "0.1.9-2" > "0.1.9"; anything after `+` is
/// ignored, and so is a suffix that is not a number.
fn newer(latest: &str, current: &str) -> bool {
    fn parts(v: &str) -> (Vec<u64>, u64) {
        let v = v.split('+').next().unwrap_or("");
        let (version, revision) = v.split_once('-').unwrap_or((v, ""));
        let mut nums: Vec<u64> = version.split('.').map(|p| p.trim().parse().unwrap_or(0)).collect();
        // "1.0" equals "1.0.0".
        while nums.last() == Some(&0) {
            nums.pop();
        }
        (nums, revision.trim().parse().unwrap_or(0))
    }
    parts(latest) > parts(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(newer("0.1.10", "0.1.9"));
        assert!(newer("0.2.0", "0.1.99"));
        assert!(newer("1.0", "0.9.9"));
        assert!(!newer("0.1.9", "0.1.9"));
        assert!(!newer("0.1.8", "0.1.9"));
        assert!(!newer("0.1.9-beta", "0.1.9"));
        assert!(!newer("1.0.0", "1.0"));
    }

    #[test]
    fn compares_fork_revisions() {
        assert!(newer("0.2.1-2", "0.2.1-1"));
        assert!(newer("0.2.1-10", "0.2.1-9"));
        assert!(newer("0.2.2-1", "0.2.1-5"));
        assert!(!newer("0.2.1-1", "0.2.1-1"));
        assert!(!newer("0.2.1-5", "0.2.2-1"));
    }

    #[test]
    fn reads_versions_from_tags() {
        assert_eq!(version_of_tag("fork-v0.2.1-2"), "0.2.1-2");
        assert_eq!(version_of_tag("v0.2.1"), "0.2.1");
    }

    /// "dualion update signature test" signed as version 0.2.1-2.
    const SIG: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRS3lmaVY1RzFiQTFROTc3MCs4SW9hcG1RT05DRytlS2ZBUVYrNDF6eEc2a1N2U2NOYVQ2UEU4eG9ZaW9SL2hUTHVsNTRFUzZRQlA0bXBZSkRZaW02Q1NaV2tUM3ptYlFjPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MzI1NDg0CWZpbGU6dC5iaW4JdmVyc2lvbjowLjIuMS0yCnhTdUVXVjhiRi9YTGZRMjAvdXRYUjlmcHRzTXdvU3ZRUUxZUGk0OStISHdjcjh2VWdUTTlGRkdRZENlZTdwaXN0cGFYbE5UM1F4NTlENktuSTZMdENnPT0K";

    #[test]
    fn checks_signatures() {
        let data = b"dualion update signature test";
        verify(data, SIG, "0.2.1-2").unwrap();
        assert!(verify(b"dualion update signature tesT", SIG, "0.2.1-2").is_err());
        assert!(verify(data, SIG, "0.2.1-3").is_err());
        assert!(verify(data, "", "0.2.1-2").is_err());
    }
}
