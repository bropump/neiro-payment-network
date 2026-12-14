// The channel is untrusted, including files in the local updates folder.
// Only the embedded publisher can authorize a target, version and executable.
use super::{inbox, install_verified, Version, CURRENT_VERSION};
use anyhow::{ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use fs2::FileExt;
use serde::Deserialize;
use std::{
    io::{Read, Write},
    path::PathBuf,
    time::Duration,
};

const TARGET: &str = env!("NPN_TARGET");
const PIN: &str = include_str!("../../../../packaging/native/publisher.pub");
const RELEASES: &str = "https://github.com/bropump/npn-operator/releases";
const LIMIT: u64 = 192 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: String,
    target: String,
    sha256: String,
    signature: String,
}

impl Manifest {
    fn verify(&self, key: &VerifyingKey) -> Result<Option<Version>> {
        ensure!(self.target == TARGET, "Wrong update platform");
        let v = Version::parse(&self.version)?;
        ensure!(
            v.pre.is_empty() && v.build.is_empty(),
            "Expected a stable version"
        );
        ensure!(
            self.sha256.len() == 64 && self.sha256.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid update digest"
        );
        let data = format!("npn-native-v1\n{TARGET}\n{v}\n{}\n", self.sha256);
        let sig = Signature::from_slice(&STANDARD.decode(&self.signature)?)?;
        key.verify_strict(data.as_bytes(), &sig)
            .context("Untrusted update signature")?;
        Ok((v > Version::parse(CURRENT_VERSION)?).then_some(v))
    }
}

enum Channel {
    Folder(PathBuf),
    Github(reqwest::Client),
}

impl Channel {
    fn open() -> Result<Self> {
        if let Some(dir) = std::env::var_os("NPN_UPDATE_DIR") {
            let path = PathBuf::from(dir);
            ensure!(path.is_absolute(), "Use an absolute update folder");
            return Ok(Self::Folder(path));
        }
        let folder = inbox()?;
        if folder.join(format!("npn-{TARGET}.json")).is_file() {
            return Ok(Self::Folder(folder));
        }
        Ok(Self::Github(
            reqwest::Client::builder()
                .https_only(true)
                .connect_timeout(Duration::from_secs(3))
                .user_agent(concat!("npn/", env!("CARGO_PKG_VERSION")))
                .build()?,
        ))
    }

    async fn candidate(&self) -> Result<Option<(Version, String)>> {
        let name = format!("npn-{TARGET}.json");
        let mut bytes = vec![];
        match self {
            Self::Folder(dir) => {
                let path = dir.join(name);
                if !path.try_exists()? {
                    return Ok(None);
                }
                ensure!(
                    path.symlink_metadata()?.is_file(),
                    "Expected a release file"
                );
                std::fs::File::open(path)?
                    .take(8193)
                    .read_to_end(&mut bytes)?;
            }
            Self::Github(client) => {
                let mut response = client
                    .get(format!("{RELEASES}/latest/download/{name}"))
                    .timeout(Duration::from_secs(4))
                    .send()
                    .await?;
                if response.status() == reqwest::StatusCode::NOT_FOUND {
                    return Ok(None);
                }
                response.error_for_status_ref()?;
                while let Some(chunk) = response.chunk().await? {
                    ensure!(
                        bytes.len() + chunk.len() <= 8192,
                        "Update metadata too large"
                    );
                    bytes.extend_from_slice(&chunk);
                }
            }
        }
        ensure!(bytes.len() <= 8192, "Update metadata too large");
        let manifest: Manifest = serde_json::from_slice(&bytes)?;
        let key = VerifyingKey::from_bytes(
            &STANDARD
                .decode(PIN.trim())?
                .try_into()
                .ok()
                .context("Bad publisher key")?,
        )?;
        Ok(manifest.verify(&key)?.map(|v| (v, manifest.sha256)))
    }

    async fn install(&self, version: Version, hash: &str) -> Result<()> {
        let name = format!("npn-{TARGET}-{version}.bin");
        let mut file = tempfile::NamedTempFile::new()?;
        match self {
            Self::Folder(dir) => {
                let path = dir.join(name);
                ensure!(
                    path.symlink_metadata()?.is_file(),
                    "Expected a release binary"
                );
                let input = std::fs::File::open(path)?;
                ensure!(
                    std::io::copy(&mut input.take(LIMIT + 1), &mut file)? <= LIMIT,
                    "Update too large"
                );
            }
            Self::Github(client) => {
                let mut response = client
                    .get(format!("{RELEASES}/download/v{version}/{name}"))
                    .timeout(Duration::from_secs(120))
                    .send()
                    .await?
                    .error_for_status()?;
                let mut size = 0u64;
                while let Some(chunk) = response.chunk().await? {
                    size += chunk.len() as u64;
                    ensure!(size <= LIMIT, "Update too large");
                    file.write_all(&chunk)?;
                }
            }
        }
        file.flush()?;
        install_verified(file.path(), hash, false, Some(&version))
    }
}

fn managed_externally() -> bool {
    std::env::var_os("NPN_CONTAINER").is_some()
        || std::env::var_os("NPN_MANAGED_REDIS").is_some()
        || std::env::var_os("NPN_TERMINAL_WORKER").is_some()
        || std::env::var_os("NPN_AFTER_UPDATE").is_some()
        || std::env::var("NPN_AUTO_UPDATE").as_deref() == Ok("0")
        || std::env::current_exe().map_or(true, |path| {
            path.ancestors()
                .any(|d| d.extension().is_some_and(|s| s == "app"))
        })
}

pub async fn available() -> Result<Option<Version>> {
    Ok(Channel::open()?.candidate().await?.map(|(v, _)| v))
}

async fn upgrade() -> Result<bool> {
    let lock = crate::run_lock()?;
    if lock.try_lock_exclusive().is_err() {
        return Ok(false);
    }
    let channel = Channel::open()?;
    let Some((v, digest)) = channel.candidate().await? else {
        return Ok(false);
    };
    eprintln!("Verifying NPN {v}…");
    channel.install(v, &digest).await?;
    Ok(true)
}

pub async fn on_start() -> Result<()> {
    if managed_externally() {
        return Ok(());
    }
    let mut launch = std::process::Command::new(std::env::current_exe()?);
    match upgrade().await {
        Ok(false) => return Ok(()),
        Err(_) => {
            eprintln!("Update unavailable or unverified. Starting NPN {CURRENT_VERSION}.");
            return Ok(());
        }
        Ok(true) => {}
    }
    launch
        .args(std::env::args_os().skip(1))
        .env("NPN_AFTER_UPDATE", "1");
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(launch.exec().into())
    }
    #[cfg(windows)]
    {
        std::process::exit(launch.status()?.code().unwrap_or(1))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn signed(version: &str) -> (VerifyingKey, Manifest) {
        let publisher = SigningKey::from_bytes(&[9; 32]);
        let sha256 = "d".repeat(64);
        let sig =
            publisher.sign(format!("npn-native-v1\n{TARGET}\n{version}\n{sha256}\n").as_bytes());
        (
            publisher.verifying_key(),
            Manifest {
                target: TARGET.into(),
                version: version.into(),
                sha256,
                signature: STANDARD.encode(sig.to_bytes()),
            },
        )
    }

    #[test]
    fn verify_release_and_platform_before_download() {
        let (key, mut m) = signed("999.0.0");
        assert_eq!(m.verify(&key).unwrap().unwrap(), Version::new(999, 0, 0));
        m.target = "another-platform".into();
        assert!(m.verify(&key).is_err());
        m.target = TARGET.into();
        m.sha256 = "0".repeat(64);
        assert!(m.verify(&key).is_err());
        let (_, mut m) = signed("999.0.0");
        m.version = "999.0.1".into();
        assert!(m.verify(&key).is_err());
        let (_, m) = signed("999.0.0");
        let pin =
            VerifyingKey::from_bytes(&STANDARD.decode(PIN.trim()).unwrap().try_into().unwrap())
                .unwrap();
        assert!(m.verify(&pin).is_err());
    }

    #[test]
    fn reject_replay_downgrade_and_prerelease() {
        for v in [CURRENT_VERSION, "0.0.1"] {
            let (key, m) = signed(v);
            assert!(m.verify(&key).unwrap().is_none());
        }
        let (key, m) = signed("999.0.0-rc.1");
        assert!(m.verify(&key).is_err());
    }

    #[tokio::test]
    async fn malformed_channel_never_runs_artifacts() {
        let tmp = tempfile::tempdir().unwrap();
        let c = Channel::Folder(tmp.path().into());
        assert!(c.candidate().await.unwrap().is_none());
        let path = tmp.path().join(format!("npn-{TARGET}.json"));
        for malformed in [vec![b'a'; 8193], b"{}".to_vec()] {
            std::fs::write(&path, malformed).unwrap();
            assert!(c.candidate().await.is_err());
        }
        let v = Version::new(999, 0, 0);
        std::fs::write(tmp.path().join(format!("npn-{TARGET}-{v}.bin")), b"corrupt").unwrap();
        let err = c.install(v, &"0".repeat(64)).await.unwrap_err();
        assert!(err.to_string().contains("SHA-256 mismatch"));
    }
}
