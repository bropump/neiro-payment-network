pub mod native;
use anyhow::{bail, ensure, Context, Result};
use semver::Version;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const KORA_RELEASES: &str =
    "https://api.github.com/repos/solana-foundation/kora/releases?per_page=100";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    prerelease: bool,
}

fn latest_stable(releases: &[Release]) -> Option<Version> {
    releases
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Version::parse(r.tag_name.strip_prefix('v')?).ok())
        .filter(|v| v.pre.is_empty())
        .max()
}

#[derive(Default)]
pub struct Upstream {
    cached: Option<(reqwest::header::HeaderValue, Version)>,
}
impl Upstream {
    pub async fn check(&mut self) -> Result<(bool, String)> {
        use reqwest::header::{ETAG, IF_NONE_MATCH};
        let installed = npn_core::kora_version().await?.version;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(8))
            .user_agent(concat!("npn-operator/", env!("CARGO_PKG_VERSION")))
            .build()?;
        let mut request = client.get(KORA_RELEASES);
        if let Some((tag, _)) = &self.cached {
            request = request.header(IF_NONE_MATCH, tag);
        }
        let response = request.send().await?.error_for_status()?;
        let latest = if response.status() == reqwest::StatusCode::NOT_MODIFIED {
            self.cached
                .as_ref()
                .context("Missing Kora release cache")?
                .1
                .clone()
        } else {
            let tag = response.headers().get(ETAG).cloned();
            let latest = latest_stable(&response.json::<Vec<Release>>().await?)
                .context("No stable Kora release found")?;
            self.cached = tag.map(|value| (value, latest.clone()));
            latest
        };
        let behind = latest > Version::parse(&installed)?;
        let message = if behind {
            format!("Kora {latest} available · bundled {installed} · needs an NPN rebuild")
        } else {
            format!("NPN {CURRENT_VERSION} · Kora {installed} · Latest stable Kora {latest}")
        };
        Ok((behind, message))
    }
}

fn inbox() -> Result<std::path::PathBuf> {
    let dir = npn_core::data_dir()?.join("updates");
    npn_core::config::ensure_secure_dir(&dir)?;
    Ok(dir)
}

// Hints only. A filesystem event must never run code or confer trust in a file.
fn newest(dir: &Path) -> Result<Option<Version>> {
    let current = Version::parse(CURRENT_VERSION)?;
    Ok(std::fs::read_dir(dir)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            if !entry.file_type().ok()?.is_file() {
                return None;
            }
            let name = entry.file_name();
            let version = Version::parse(
                name.to_str()?
                    .strip_prefix("npn-")?
                    .strip_suffix(std::env::consts::EXE_SUFFIX)?,
            )
            .ok()?;
            (version.pre.is_empty() && version.build.is_empty() && version > current)
                .then_some(version)
        })
        .max())
}

pub fn candidate() -> Result<Option<(Version, std::path::PathBuf)>> {
    let dir = inbox()?;
    Ok(newest(&dir)?.map(|v| {
        let path = dir.join(format!("npn-{v}{}", std::env::consts::EXE_SUFFIX));
        (v, path)
    }))
}

pub fn watch() -> Result<(notify::RecommendedWatcher, std::sync::mpsc::Receiver<()>)> {
    watch_dir(&inbox()?)
}

fn watch_dir(dir: &Path) -> Result<(notify::RecommendedWatcher, std::sync::mpsc::Receiver<()>)> {
    use notify::{Event, RecursiveMode, Watcher};
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
        if result.is_ok_and(|event| !event.kind.is_access()) {
            let _ = tx.try_send(());
        }
    })?;
    watcher.watch(dir, RecursiveMode::NonRecursive)?;
    Ok((watcher, rx))
}

fn copy_verified(source: &Path, mut out: std::fs::File, expected: &str) -> Result<()> {
    ensure!(
        expected.len() == 64 && expected.bytes().all(|c| c.is_ascii_hexdigit()),
        "Expected a SHA-256 digest (64 hex characters)"
    );
    let mut input = std::fs::File::open(source)?;
    let mut hash = Sha256::new();
    let mut buf = [0; 65536];
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
        out.write_all(&buf[..n])?;
    }
    out.sync_all()?;
    ensure!(
        format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected),
        "SHA-256 mismatch. Installation stopped."
    );
    Ok(())
}

pub fn install_local(source: &Path, expected: &str, stage: bool) -> Result<()> {
    install_verified(source, expected, stage, None)
}

fn install_verified(source: &Path, expected: &str, stage: bool, signed_version: Option<&Version>) -> Result<()> {
    // Only staged, verified bytes may be executed or installed.
    let directory = tempfile::tempdir()?;
    let staged = directory
        .path()
        .join(if cfg!(windows) { "npn.exe" } else { "npn" });
    copy_verified(source, std::fs::File::create_new(&staged)?, expected)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(0o755))?;
    }
    let probe = std::process::Command::new(&staged)
        .arg("--version")
        .output()
        .context("This package cannot run on this OS and CPU")?;
    ensure!(
        probe.status.success(),
        "The verified binary failed its version check"
    );
    let output = std::str::from_utf8(&probe.stdout)?.trim();
    let version = Version::parse(
        output
            .strip_prefix("npn ")
            .context("Expected an NPN executable")?,
    )?;
    ensure!(signed_version.is_none_or(|v| v == &version), "Binary version differs from signed release");
    if version <= Version::parse(CURRENT_VERSION)?
        || !version.pre.is_empty()
        || !version.build.is_empty()
    {
        bail!("Expected a newer stable NPN version, received {version}");
    }
    if stage {
        let dir = inbox()?;
        let target = dir.join(format!("npn-{version}{}", std::env::consts::EXE_SUFFIX));
        let tmp = tempfile::NamedTempFile::new_in(&dir)?;
        copy_verified(&staged, tmp.reopen()?, expected)?;
        tmp.persist(&target)?;
        println!("NPN {version} ready at {}. Install with npn update --install --sha256 <trusted digest>.",target.display());
        return Ok(());
    }
    self_replace::self_replace(&staged).context("Could not replace the installed executable")?;
    if signed_version.is_some() {
        println!("Starting NPN {version}…");
    } else {
        println!("Installed NPN {version}. Start npn again to use it.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_rust_stable_tags_count() {
        let data = r#"[{"tag_name":"ts-sdk-v9.9.9","draft":false,"prerelease":false},{"tag_name":"v3.2.0-beta.1","draft":false,"prerelease":false},{"tag_name":"v4.0.0","draft":true,"prerelease":false},{"tag_name":"v3.1.0","draft":false,"prerelease":false}]"#;
        assert_eq!(
            latest_stable(&serde_json::from_str::<Vec<Release>>(data).unwrap()),
            Some(Version::new(3, 1, 0))
        );
    }
    #[test]
    fn reject_changed_package_before_execution() {
        let directory = tempfile::tempdir().unwrap();
        let package = directory.path().join("package");
        std::fs::write(&package, b"changed").unwrap();
        assert!(install_local(&package, &"0".repeat(64), false)
            .unwrap_err()
            .to_string()
            .contains("mismatch"));
    }
}

#[cfg(test)]
mod notices {
    use super::*;
    #[test]
    fn only_new_stable_candidates_are_announced_without_executing_them() {
        let d = tempfile::tempdir().unwrap();
        let name = |version: &str| {
            d.path()
                .join(format!("npn-{version}{}", std::env::consts::EXE_SUFFIX))
        };
        for v in [
            CURRENT_VERSION,
            "0.1.0",
            "999.1.0-alpha",
            "999.1.0+build",
            "garbage",
        ] {
            std::fs::write(name(v), b"invalid").unwrap();
        }
        assert_eq!(newest(d.path()).unwrap(), None);
        let (_watcher, events) = watch_dir(d.path()).unwrap();
        std::fs::write(name("888.1.3"), b"dummy data").unwrap();
        events.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(newest(d.path()).unwrap(), Some(Version::new(888, 1, 3)));
        std::fs::remove_file(name("888.1.3")).unwrap();
        assert_eq!(newest(d.path()).unwrap(), None);
    }
}
