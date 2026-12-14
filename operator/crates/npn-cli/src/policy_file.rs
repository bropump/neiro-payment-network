use anyhow::{anyhow, ensure, Context, Result};
use npn_core::{
    config::{config_file_path, write_secure_file},
    policy, OperatorConfig,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

pub fn locate() -> Result<PathBuf> {
    let path = policy::path()?;
    let legacy = OperatorConfig::load_from(&config_file_path()?)?;
    policy::ensure_file(&path, &legacy)?;
    Ok(path)
}

pub fn check(path: &Path) -> Result<()> {
    policy::read(path, solana_sdk::pubkey::Pubkey::new_from_array([1; 32]))?;
    Ok(())
}

pub fn edit(path: &Path) -> Result<bool> {
    // Publish only validated edits. A bad save or interrupted editor cannot break the next start.
    let before = fs::read(path)?;
    let parent = path.parent().context("Missing Kora policy directory")?;
    let draft_dir = tempfile::Builder::new()
        .prefix(".npn-edit-")
        .tempdir_in(parent)?;
    let draft = draft_dir.path().join("kora.toml");
    write_secure_file(&draft, &before)?;
    let preferred = env::var("VISUAL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| env::var("EDITOR").ok().filter(|s| !s.trim().is_empty()));
    let use_default = preferred.is_none();
    let editor = preferred.unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "nano" }.into());
    let args = if Path::new(&editor).is_file() {
        vec![editor]
    } else {
        shlex::split(&editor).context("Invalid quoting in VISUAL or EDITOR")?
    };
    let (binary, args) = args
        .split_first()
        .ok_or_else(|| anyhow!("Set EDITOR to a terminal editor"))?;
    let run = |program: &str, args: &[String]| Command::new(program)
        .env_remove("KORA_REDIS_URL")
        .args(args).arg(&draft).status();
    let status = run(binary, args)
        .or_else(|err| {
            if !cfg!(windows) && use_default && err.kind() == std::io::ErrorKind::NotFound {
                run("vi", &[])
            } else {
                Err(err)
            }
        })
        .context("Could not open the editor. Set VISUAL or EDITOR to your editor command.")?;
    ensure!(status.success(), "Editor exited unsuccessfully");
    let after = fs::read(&draft)?;
    if after == before {
        return Ok(false);
    }
    check(&draft).map_err(|error| anyhow!("Policy edit rejected. {:#}", error.root_cause()))?;
    ensure!(
        fs::read(path)? == before,
        "Another editor changed kora.toml. Reopen it to edit the latest version."
    );
    write_secure_file(path, &after)?;
    Ok(true)
}
