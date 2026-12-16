//! Fresh native OS owner authentication for wallet recovery and operator-initiated swaps.
//! Background Kora sponsorship runs independently.

use std::{
    fmt,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxAuthEnv {
    pub container: bool,
    pub has_pkcheck: bool,
    pub has_desktop_session: bool,
    pub portable_wallet: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxAuthStrategy {
    /// Desktop Linux with polkit binary and active desktop session; falls back to TTY if no agent answers.
    PolkitWithFallback,
    /// Headless Linux, SSH session, or Docker container without desktop polkit.
    HeadlessTty,
}

/// Decides whether Linux owner authorization should attempt desktop Polkit first
/// or go straight to interactive headless/portable TTY confirmation.
pub fn linux_auth_strategy(env: LinuxAuthEnv) -> LinuxAuthStrategy {
    if env.container || !env.has_pkcheck || !env.has_desktop_session {
        LinuxAuthStrategy::HeadlessTty
    } else {
        LinuxAuthStrategy::PolkitWithFallback
    }
}

/// Inspects the current Linux environment for container markers, `/usr/bin/pkcheck`,
/// and desktop session variables (`DISPLAY` / `WAYLAND_DISPLAY`).
pub fn detect_linux_auth_env(portable_wallet: bool) -> LinuxAuthEnv {
    let container = std::env::var_os("NPN_CONTAINER").as_deref() == Some(std::ffi::OsStr::new("1"))
        || std::env::var_os("NPN_MANAGED_REDIS").as_deref() == Some(std::ffi::OsStr::new("1"))
        || Path::new("/.dockerenv").exists();
    let has_pkcheck = Path::new("/usr/bin/pkcheck").exists();
    let has_desktop_session = std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty());
    LinuxAuthEnv {
        container,
        has_pkcheck,
        has_desktop_session,
        portable_wallet,
    }
}

/// Returns the path to `installation-key.encrypted` ONLY when it is protected by a
/// user-chosen passphrase (i.e. no auto-generated `node-passphrase.local` sits beside it).
pub fn user_protected_node_key() -> Option<PathBuf> {
    let dir = crate::config::data_dir().ok()?;
    user_protected_node_key_in(&dir)
}

/// Directory-scoped helper for [`user_protected_node_key`] (also used in tests).
pub fn user_protected_node_key_in(dir: &Path) -> Option<PathBuf> {
    let encrypted = dir.join(crate::node::ENCRYPTED_NODE);
    let auto_pass = dir.join("node-passphrase.local");
    if encrypted.exists() && !auto_pass.exists() {
        Some(encrypted)
    } else {
        None
    }
}

/// Interactive headless/portable owner confirmation used on Docker & headless Linux.
///
/// - When `wallet_file` points to an existing encrypted `.npn-wallet`, verifies the
///   operator's wallet passphrase freshly against that file.
/// - Otherwise, when `node_key_file` points to a user-passphrase-protected
///   `installation-key.encrypted` (no sibling `node-passphrase.local`), verifies
///   the operator's installation key passphrase freshly against that file.
/// - Otherwise fails closed — plain `yes` confirmation is never accepted for
///   withdrawals, swaps, or recovery exports.
pub fn authorize_headless_with<FPass>(
    reason: &str,
    wallet_file: Option<&Path>,
    node_key_file: Option<&Path>,
    is_tty: bool,
    mut prompt_passphrase: FPass,
) -> Result<(), OwnerAuthError>
where
    FPass: FnMut(&str) -> std::io::Result<String>,
{
    if !is_tty {
        return Err(OwnerAuthError::Unavailable(
            "An interactive terminal is required for owner confirmation".into(),
        ));
    }
    let verify_file = |path: &Path, label: &str, prompt_passphrase: &mut FPass| {
        let prompt = format!("{reason}\nEnter {label} passphrase to confirm (blank to cancel): ");
        let pass = prompt_passphrase(&prompt)
            .map_err(|e| OwnerAuthError::Failed(format!("Could not read passphrase: {e}")))?;
        if pass.is_empty() {
            return Err(OwnerAuthError::Cancelled);
        }
        crate::wallet::OperatorWallet::restore_encrypted_backup_file(path, &pass)
            .map_err(|_| OwnerAuthError::Failed(format!("Incorrect {label} passphrase")))?;
        Ok(())
    };
    if let Some(path) = wallet_file.filter(|p| p.exists()) {
        return verify_file(path, "wallet", &mut prompt_passphrase);
    }
    if let Some(path) = node_key_file.filter(|p| {
        p.exists()
            && !p
                .parent()
                .is_some_and(|dir| dir.join("node-passphrase.local").exists())
    }) {
        return verify_file(path, "installation key", &mut prompt_passphrase);
    }
    Err(OwnerAuthError::Unavailable(
        "Headless owner authorization requires a wallet passphrase or a passphrase-protected installation key (plain 'yes' confirmation is disabled)".into(),
    ))
}

/// Runs a primary authorizer and invokes `fallback` ONLY when the primary reports
/// `OwnerAuthError::Unavailable` (never when the user explicitly cancelled or failed auth).
pub fn authorize_with_fallback(
    primary: Result<(), OwnerAuthError>,
    fallback: impl FnOnce() -> Result<(), OwnerAuthError>,
) -> Result<(), OwnerAuthError> {
    match primary {
        Err(OwnerAuthError::Unavailable(_)) => fallback(),
        other => other,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnerAuthError {
    Cancelled,
    Unavailable(String),
    Failed(String),
}

impl fmt::Display for OwnerAuthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => write!(f, "Owner authentication cancelled"),
            Self::Unavailable(msg) => write!(f, "Owner authentication unavailable: {msg}"),
            Self::Failed(msg) => write!(f, "Owner authentication failed: {msg}"),
        }
    }
}

impl std::error::Error for OwnerAuthError {}

/// Synchronous fresh owner-verification boundary.
/// Every recovery reveal or backup export MUST invoke `authorize` freshly.
pub trait OwnerAuthorizer: Send + Sync {
    fn authorize(&self, reason: &str) -> Result<(), OwnerAuthError>;
    fn authorize_swap(&self, reason: &str) -> Result<(), OwnerAuthError> {
        self.authorize(reason)
    }
    fn authorize_withdrawal(&self, reason: &str) -> Result<(), OwnerAuthError> {
        self.authorize(reason)
    }
}

/// Platform-native owner authorizer:
/// - macOS: `LocalAuthentication.framework` (`LAPolicyDeviceOwnerAuthentication`, Touch ID or login password)
/// - Windows: Windows Hello (`Windows.Security.Credentials.UI.UserConsentVerifier`)
/// - Linux: Polkit (`pkcheck --allow-user-interaction`)
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeOwnerAuthorizer;

#[cfg(target_os = "macos")]
mod platform {
    use super::OwnerAuthError;
    use std::ffi::{c_char, CStr, CString};

    unsafe extern "C" {
        fn npn_mac_can_authorize_owner(err_buf: *mut c_char, err_len: usize) -> i32;
        fn npn_mac_authorize_owner(
            reason_utf8: *const c_char,
            err_buf: *mut c_char,
            err_len: usize,
        ) -> i32;
    }

    fn read_err(buf: &[c_char]) -> String {
        // SAFETY: `npn_mac_*` always NUL-terminates `buf` when `buf.len() > 0`.
        let cstr = unsafe { CStr::from_ptr(buf.as_ptr()) };
        let text = cstr.to_string_lossy().trim().to_string();
        if text.is_empty() {
            "LocalAuthentication denied".to_string()
        } else {
            text
        }
    }

    /// Non-interactive probe checking whether macOS `LAPolicyDeviceOwnerAuthentication`
    /// is available on this machine (does not show a prompt).
    pub fn probe_available() -> Result<(), OwnerAuthError> {
        let mut buf = [0 as c_char; 256];
        let code = unsafe { npn_mac_can_authorize_owner(buf.as_mut_ptr(), buf.len()) };
        match code {
            0 => Ok(()),
            _ => Err(OwnerAuthError::Unavailable(read_err(&buf))),
        }
    }

    pub fn authorize(reason: &str) -> Result<(), OwnerAuthError> {
        let sanitized = reason.replace('\0', " ");
        let c_reason = CString::new(sanitized)
            .map_err(|_| OwnerAuthError::Failed("Invalid authentication prompt".into()))?;
        let mut buf = [0 as c_char; 256];
        let code =
            unsafe { npn_mac_authorize_owner(c_reason.as_ptr(), buf.as_mut_ptr(), buf.len()) };
        match code {
            0 => Ok(()),
            1 => Err(OwnerAuthError::Cancelled),
            2 => Err(OwnerAuthError::Unavailable(read_err(&buf))),
            _ => Err(OwnerAuthError::Failed(read_err(&buf))),
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::OwnerAuthError;
    use std::io::{self, IsTerminal};
    use windows::{
        core::{factory, HSTRING},
        Security::Credentials::UI::{
            UserConsentVerificationResult as Verdict, UserConsentVerifier,
            UserConsentVerifierAvailability as Availability,
        },
        Win32::{
            System::{
                Console::GetConsoleWindow,
                WinRT::{
                    IUserConsentVerifierInterop, RoInitialize, RoUninitialize,
                    RO_INIT_MULTITHREADED,
                },
            },
            UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible},
        },
    };
    use windows_future::IAsyncOperation;

    pub fn authorize(reason: &str) -> Result<(), OwnerAuthError> {
        if !io::stdin().is_terminal() {
            return Err(OwnerAuthError::Unavailable(
                "Open a local Windows terminal".into(),
            ));
        }
        // Give synchronous WinRT waits their own multithreaded apartment.
        std::thread::scope(|scope| {
            scope
                .spawn(|| verify(reason))
                .join()
                .map_err(|_| OwnerAuthError::Failed("Windows Hello interrupted".into()))?
        })
    }

    fn verify(reason: &str) -> Result<(), OwnerAuthError> {
        let unavailable = |err: windows::core::Error| OwnerAuthError::Unavailable(err.to_string());
        unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.map_err(unavailable)?;
        struct Apartment;
        impl Drop for Apartment {
            fn drop(&mut self) {
                unsafe { RoUninitialize() };
            }
        }
        let _apartment = Apartment;
        let availability = UserConsentVerifier::CheckAvailabilityAsync()
            .and_then(|op| op.get())
            .map_err(unavailable)?;
        if availability != Availability::Available {
            return Err(OwnerAuthError::Unavailable(format!(
                "Windows Hello: {availability:?}"
            )));
        }
        let console = unsafe { GetConsoleWindow() };
        if console.is_invalid() {
            return Err(OwnerAuthError::Unavailable(
                "A local console is required".into(),
            ));
        }
        // Windows Terminal hosts its pseudo-console in a separate visible window.
        let parent = if unsafe { IsWindowVisible(console) }.as_bool() {
            console
        } else {
            unsafe { GetForegroundWindow() }
        };
        if parent.is_invalid() {
            return Err(OwnerAuthError::Unavailable(
                "No window for Windows Hello".into(),
            ));
        }
        let interop =
            factory::<UserConsentVerifier, IUserConsentVerifierInterop>().map_err(unavailable)?;
        let operation: IAsyncOperation<Verdict> =
            unsafe { interop.RequestVerificationForWindowAsync(parent, &HSTRING::from(reason)) }
                .map_err(unavailable)?;
        match operation
            .get()
            .map_err(|e| OwnerAuthError::Failed(e.to_string()))?
        {
            Verdict::Verified => Ok(()),
            Verdict::Canceled => Err(OwnerAuthError::Cancelled),
            v @ (Verdict::DeviceNotPresent
            | Verdict::NotConfiguredForUser
            | Verdict::DisabledByPolicy
            | Verdict::DeviceBusy) => {
                Err(OwnerAuthError::Unavailable(format!("Windows Hello: {v:?}")))
            }
            v => Err(OwnerAuthError::Failed(format!("Windows Hello: {v:?}"))),
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{
        authorize_headless_with, authorize_with_fallback, detect_linux_auth_env,
        linux_auth_strategy, LinuxAuthStrategy, OwnerAuthError,
    };
    use std::{
        fs,
        io::{self, ErrorKind, IsTerminal, Write},
        process::Command,
    };

    fn current_uid() -> Result<u32, OwnerAuthError> {
        let status = fs::read_to_string("/proc/self/status")
            .map_err(|e| OwnerAuthError::Unavailable(format!("Cannot read process uid: {e}")))?;
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:") {
                if let Some(uid_str) = rest.split_whitespace().next() {
                    if let Ok(uid) = uid_str.parse::<u32>() {
                        return Ok(uid);
                    }
                }
            }
        }
        Err(OwnerAuthError::Unavailable(
            "Cannot determine current user id".into(),
        ))
    }

    fn process_start_time() -> Result<u64, OwnerAuthError> {
        let stat = fs::read_to_string("/proc/self/stat")
            .map_err(|e| OwnerAuthError::Unavailable(format!("Cannot read process stat: {e}")))?;
        let after_comm = stat
            .rsplit_once(')')
            .map(|(_, rest)| rest)
            .ok_or_else(|| OwnerAuthError::Unavailable("Malformed /proc/self/stat".into()))?;
        // Field 22 in /proc/self/stat is index 19 after ") " (field 3 is index 0).
        after_comm
            .split_whitespace()
            .nth(19)
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or_else(|| OwnerAuthError::Unavailable("Cannot parse process start time".into()))
    }

    fn read_tty_line(prompt: &str) -> io::Result<String> {
        let mut stderr = io::stderr();
        write!(stderr, "{prompt}")?;
        stderr.flush()?;
        let mut line = String::new();
        io::stdin().read_line(&mut line)?;
        Ok(line.trim_end_matches(['\r', '\n']).to_owned())
    }

    fn headless_tty_confirm(reason: &str) -> Result<(), OwnerAuthError> {
        let is_tty = io::stdin().is_terminal() && io::stderr().is_terminal();
        let node_key = super::user_protected_node_key();
        authorize_headless_with(reason, None, node_key.as_deref(), is_tty, read_tty_line)
    }

    pub fn authorize(reason: &str) -> Result<(), OwnerAuthError> {
        check_action_or_headless("app.neiropay.npn-operator.recover", reason)
    }

    pub fn check_action_or_headless(action: &str, reason: &str) -> Result<(), OwnerAuthError> {
        let env = detect_linux_auth_env(false);
        if linux_auth_strategy(env) == LinuxAuthStrategy::HeadlessTty {
            return headless_tty_confirm(reason);
        }
        authorize_with_fallback(check_action(action), || headless_tty_confirm(reason))
    }

    pub fn check_action(action: &str) -> Result<(), OwnerAuthError> {
        let pid = std::process::id();
        let start_time = process_start_time()?;
        let uid = current_uid()?;
        let subject = format!("{pid},{start_time},{uid}");
        if uid == 0 {
            return Err(OwnerAuthError::Unavailable(
                "Run this action as the wallet owner, without sudo".into(),
            ));
        }
        let check = |interactive: bool| {
            let mut cmd = Command::new("/usr/bin/pkcheck");
            cmd.env_clear().env("LC_ALL", "C").args([
                "--action-id",
                action,
                "--process",
                &subject,
            ]);
            if interactive {
                cmd.arg("--allow-user-interaction");
            }
            cmd.output().map_err(|e| {
                if e.kind() == ErrorKind::NotFound {
                    OwnerAuthError::Unavailable(
                        "Install polkit and the NPN operator wallet policy".into(),
                    )
                } else {
                    OwnerAuthError::Unavailable(format!("Cannot contact polkit: {e}"))
                }
            })
        };
        // Refuse grants that do not require interaction (cached or permissive system rules).
        if check(false)?.status.success() {
            return Err(OwnerAuthError::Unavailable(
                "The polkit policy must require fresh owner authentication".into(),
            ));
        }
        let result = check(true)?;
        match result.status.code() {
            Some(0) => Ok(()),
            Some(3) => Err(OwnerAuthError::Cancelled),
            Some(1) => Err(OwnerAuthError::Failed(
                "Owner verification was denied".into(),
            )),
            _ => Err(OwnerAuthError::Unavailable(
                "An active desktop authentication agent and the NPN polkit policy are required"
                    .into(),
            )),
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use super::OwnerAuthError;

    pub fn authorize(_reason: &str) -> Result<(), OwnerAuthError> {
        Err(OwnerAuthError::Unavailable(
            "Native owner authentication is unsupported on this OS".into(),
        ))
    }
}

impl OwnerAuthorizer for NativeOwnerAuthorizer {
    fn authorize(&self, reason: &str) -> Result<(), OwnerAuthError> {
        platform::authorize(reason)
    }
    #[cfg(target_os = "linux")]
    fn authorize_swap(&self, reason: &str) -> Result<(), OwnerAuthError> {
        platform::check_action_or_headless("app.neiropay.npn-operator.swap", reason)
    }
    fn authorize_withdrawal(&self, reason: &str) -> Result<(), OwnerAuthError> {
        #[cfg(target_os = "linux")]
        return platform::check_action_or_headless("app.neiropay.npn-operator.withdraw", reason);
        #[cfg(not(target_os = "linux"))]
        self.authorize(reason)
    }
}

#[cfg(target_os = "linux")]
impl NativeOwnerAuthorizer {
    /// Checks Linux desktop Polkit directly without falling back to stdin, so a caller
    /// (such as a raw-mode TUI) can suspend the screen before running headless confirmation.
    pub fn try_linux_polkit(&self, action: &str) -> Result<(), OwnerAuthError> {
        platform::check_action(action)
    }
}

#[cfg(target_os = "macos")]
impl NativeOwnerAuthorizer {
    /// Non-interactive check that macOS `LocalAuthentication` links and can query policy state.
    pub fn probe_available() -> Result<(), OwnerAuthError> {
        platform::probe_available()
    }
}

#[cfg(test)]
mod headless_tests {
    use super::*;
    use crate::wallet::OperatorWallet;

    #[test]
    fn linux_strategy_selects_headless_tty_in_containers_ssh_or_without_pkcheck() {
        assert_eq!(
            linux_auth_strategy(LinuxAuthEnv {
                container: true,
                has_pkcheck: true,
                has_desktop_session: true,
                portable_wallet: false,
            }),
            LinuxAuthStrategy::HeadlessTty
        );
        assert_eq!(
            linux_auth_strategy(LinuxAuthEnv {
                container: false,
                has_pkcheck: false,
                has_desktop_session: true,
                portable_wallet: false,
            }),
            LinuxAuthStrategy::HeadlessTty
        );
        assert_eq!(
            linux_auth_strategy(LinuxAuthEnv {
                container: false,
                has_pkcheck: true,
                has_desktop_session: false,
                portable_wallet: true,
            }),
            LinuxAuthStrategy::HeadlessTty
        );
        assert_eq!(
            linux_auth_strategy(LinuxAuthEnv {
                container: false,
                has_pkcheck: true,
                has_desktop_session: true,
                portable_wallet: false,
            }),
            LinuxAuthStrategy::PolkitWithFallback
        );
    }

    #[test]
    fn headless_wallet_file_authorizer_verifies_passphrase_and_handles_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let wallet_path = dir.path().join("operator.npn-wallet");
        let wallet = OperatorWallet::generate_new().unwrap();
        wallet
            .save_encrypted_backup_file(&wallet_path, "correct-horse-battery")
            .unwrap();

        assert_eq!(
            authorize_headless_with(
                "Withdraw 0.1 SOL",
                Some(&wallet_path),
                None,
                true,
                |_| Ok("correct-horse-battery".into()),
            ),
            Ok(())
        );
        assert!(matches!(
            authorize_headless_with(
                "Withdraw 0.1 SOL",
                Some(&wallet_path),
                None,
                true,
                |_| Ok("wrong-passphrase".into()),
            ),
            Err(OwnerAuthError::Failed(_))
        ));
        assert_eq!(
            authorize_headless_with(
                "Withdraw 0.1 SOL",
                Some(&wallet_path),
                None,
                true,
                |_| Ok(String::new()),
            ),
            Err(OwnerAuthError::Cancelled)
        );
    }

    #[test]
    fn headless_requires_installation_passphrase_and_refuses_plain_yes() {
        let dir = tempfile::tempdir().unwrap();
        let _ = crate::node::load_or_create(dir.path(), Some("installation-secret-pass")).unwrap();
        let node_key_path = user_protected_node_key_in(dir.path()).unwrap();

        // Privy / KMS headless confirmation verifies the user-chosen installation key passphrase.
        assert_eq!(
            authorize_headless_with(
                "Withdraw 0.1 SOL",
                None,
                Some(&node_key_path),
                true,
                |prompt| {
                    assert!(prompt.contains("installation key passphrase"));
                    Ok("installation-secret-pass".into())
                },
            ),
            Ok(())
        );
        assert!(matches!(
            authorize_headless_with(
                "Withdraw 0.1 SOL",
                None,
                Some(&node_key_path),
                true,
                |_| Ok("yes".into()),
            ),
            Err(OwnerAuthError::Failed(_))
        ));

        // If an auto-generated node-passphrase.local sits beside the key, fail closed (no bypass).
        std::fs::write(dir.path().join("node-passphrase.local"), "auto-generated").unwrap();
        assert!(user_protected_node_key_in(dir.path()).is_none());
        assert!(matches!(
            authorize_headless_with(
                "Withdraw 0.1 SOL",
                None,
                Some(&node_key_path),
                true,
                |_| unreachable!("must not prompt when passphrase file is auto-generated"),
            ),
            Err(OwnerAuthError::Unavailable(_))
        ));

        // Without any passphrase-protected file, never accept 'yes' — fail closed.
        assert!(matches!(
            authorize_headless_with("Leave network", None, None, true, |_| unreachable!()),
            Err(OwnerAuthError::Unavailable(_))
        ));
        assert!(matches!(
            authorize_headless_with("Leave network", None, None, false, |_| unreachable!()),
            Err(OwnerAuthError::Unavailable(_))
        ));
        // Explicit cancellation or failure from Polkit must never be bypassed by fallback.
        assert_eq!(
            authorize_with_fallback(Err(OwnerAuthError::Cancelled), || Ok(())),
            Err(OwnerAuthError::Cancelled)
        );
        assert_eq!(
            authorize_with_fallback(Err(OwnerAuthError::Failed("denied".into())), || Ok(())),
            Err(OwnerAuthError::Failed("denied".into()))
        );
        // Unavailable Polkit (e.g. headless container / missing agent) triggers fallback cleanly.
        assert_eq!(
            authorize_with_fallback(
                Err(OwnerAuthError::Unavailable("no agent".into())),
                || Ok(())
            ),
            Ok(())
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn macos_local_authentication_bridge_links_and_probes() {
        // Non-interactive policy availability probe (does not display a dialog).
        // Succeeds on Macs with passcode/Touch ID, or returns Unavailable cleanly on headless CI.
        let res = NativeOwnerAuthorizer::probe_available();
        assert!(
            res.is_ok() || matches!(res, Err(OwnerAuthError::Unavailable(_))),
            "unexpected probe result: {res:?}"
        );
    }
}
