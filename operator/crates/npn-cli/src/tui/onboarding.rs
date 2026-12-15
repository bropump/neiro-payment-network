//! Full-screen visual Ratatui onboarding wizard.
//! Replaces raw stdin/rpassword shell prompts with a guided, masked, paste-friendly TUI:
//!   Step 1: Connect Solana Mainnet RPC (with live verification spinner)
//!   Step 2: Unlock existing encrypted storage OR choose/create operator wallet
//!   Step 3: Seamless handoff into the live Dashboard TUI.

use super::{pointer, theme, Screen};
use crate::language::tr;
use anyhow::{anyhow, Context, Result};
use crossterm::{
    event::{
        self, EnableBracketedPaste, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
        MouseEventKind,
    },
    execute,
    terminal::{enable_raw_mode, EnterAlternateScreen},
};
use npn_core::{
    config::OperatorConfig,
    data_dir,
    operator_signer::OperatorSigner,
    privy_store,
    OperatorWallet,
};
use ratatui::{
    backend::CrosstermBackend,
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph, Wrap},
    Frame, Terminal,
};
use solana_sdk::signature::Keypair;
use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::mpsc;
use zeroize::{Zeroize, Zeroizing};

pub struct OnboardingResult {
    pub config: OperatorConfig,
    pub signer: OperatorSigner,
    pub recovery: Option<super::app::RecoveryWallet>,
    pub node_key: Arc<Keypair>,
}

pub struct OnboardingRequest<'a> {
    pub cfg: OperatorConfig,
    pub wallet_file: Option<&'a Path>,
    pub portable: bool,
    pub is_container: bool,
    pub has_rpc: bool,
    pub remote: Option<privy_store::Selection>,
    pub local: Option<OperatorWallet>,
    pub node_passphrase_env: Option<Zeroizing<String>>,
    pub wallet_passphrase_env: Option<Zeroizing<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum WalletOption {
    CreateNew,
    RestoreMnemonic,
    RestoreBase58,
    RestoreBackup,
    GoogleCloudKms,
    Privy,
    #[cfg(target_os = "macos")]
    ImportMac,
}

impl WalletOption {
    fn all(is_container: bool) -> Vec<Self> {
        let mut items = vec![
            Self::CreateNew,
            Self::RestoreMnemonic,
            Self::RestoreBase58,
            Self::RestoreBackup,
            Self::GoogleCloudKms,
            Self::Privy,
        ];
        #[cfg(target_os = "macos")]
        if !is_container {
            items.insert(4, Self::ImportMac);
        }
        let _ = is_container;
        items
    }

    fn label(self) -> &'static str {
        match self {
            Self::CreateNew => "Create new wallet (recommended)",
            Self::RestoreMnemonic => "Restore from 12/24-word recovery phrase",
            Self::RestoreBase58 => "Restore from Base58 private key",
            Self::RestoreBackup => "Restore encrypted .npn-wallet backup file",
            Self::GoogleCloudKms => "Connect Google Cloud KMS (best for cloud servers)",
            Self::Privy => "Connect Privy server wallet",
            #[cfg(target_os = "macos")]
            Self::ImportMac => "Use existing Mac wallet",
        }
    }

    fn description(self, is_container: bool) -> &'static str {
        match self {
            Self::CreateNew if is_container => {
                "Generates a fresh Solana wallet encrypted with your passphrase on /data (Argon2id + AES-256-GCM)."
            }
            Self::CreateNew => {
                "Generates a fresh Solana operator wallet saved securely in your OS Keychain."
            }
            Self::RestoreMnemonic => "Import an existing 12 or 24 word Solana recovery phrase.",
            Self::RestoreBase58 => "Import an existing Solana private key in Base58 format.",
            Self::RestoreBackup => "Open an existing encrypted .npn-wallet backup with its passphrase.",
            Self::GoogleCloudKms => {
                "Hardware-backed Ed25519 signing (~$0.06/mo). Private key never touches this server."
            }
            Self::Privy if is_container => {
                "Managed Privy server wallet. On Railway/Bunny, set NPN_PRIVY_APP_ID, NPN_PRIVY_APP_SECRET & NPN_PRIVY_WALLET_ID in Variables."
            }
            Self::Privy => "Connect an existing Solana wallet managed by Privy (saved in OS Keychain).",
            #[cfg(target_os = "macos")]
            Self::ImportMac => "Open the NPN Kora wallet previously stored on this Mac.",
        }
    }
}

enum AsyncOutcome {
    RpcChecked(Result<String, String>),
    GcpVerified(Result<(String, solana_sdk::pubkey::Pubkey), String>),
    PrivyVerified(Result<(solana_sdk::pubkey::Pubkey, privy_store::Credentials), String>),
}

enum Step {
    /// Step 1: Enter and verify Solana mainnet HTTPS RPC URL
    RpcInput {
        input: Zeroizing<String>,
        verifying: bool,
        error: Option<String>,
    },
    /// Unlock existing encrypted wallet/installation key (returning user on VPS/Railway/Bunny)
    Unlock {
        needs_wallet: bool,
        needs_node: bool,
        passphrase: Zeroizing<String>,
        error: Option<String>,
    },
    /// Step 2: Choose wallet method
    WalletChoose {
        selected: usize,
        error: Option<String>,
    },
    /// Step 2b: Create single unified passphrase to encrypt container wallet + RPC
    SetPassphrase {
        passphrase: Zeroizing<String>,
        confirm: Zeroizing<String>,
        active_field: usize,
        pending_wallet: OperatorWallet,
        created_fresh: bool,
        error: Option<String>,
    },
    /// Step 2c: Enter 12/24-word phrase or Base58 private key
    SecretInput {
        is_mnemonic: bool,
        input: Zeroizing<String>,
        error: Option<String>,
    },
    /// Step 2d: Restore encrypted backup file (path + passphrase)
    BackupRestore {
        path: String,
        passphrase: Zeroizing<String>,
        active_field: usize,
        error: Option<String>,
    },
    /// Step 2e: Google Cloud KMS key version path
    GcpInput {
        key_version: String,
        verifying: bool,
        verified: Option<(String, solana_sdk::pubkey::Pubkey)>,
        error: Option<String>,
    },
    /// Step 2f: Privy credentials (Mac/desktop) or container env guidance
    PrivyInput {
        fields: [Zeroizing<String>; 4],
        active_field: usize,
        verifying: bool,
        verified: Option<(solana_sdk::pubkey::Pubkey, privy_store::Credentials)>,
        error: Option<String>,
    },
    /// Step 3: Fresh wallet summary (shows address + recovery words once before dashboard)
    CreatedSummary {
        address: String,
        mnemonic: Option<Zeroizing<String>>,
        is_container: bool,
        copied: bool,
        ready: Option<OnboardingResult>,
    },
}

fn masked(s: &str, max_dots: usize) -> String {
    let n = s.chars().count();
    if n == 0 {
        String::new()
    } else {
        format!("{} ({n} chars)", "•".repeat(n.min(max_dots)))
    }
}

fn render_stepper(frame: &mut Frame, area: Rect, current: u8, has_rpc: bool) {
    let s1 = if current > 1 || has_rpc {
        Span::styled("✓ 1. Solana RPC", theme::accent_bold())
    } else {
        Span::styled("● 1. Solana RPC", theme::sky_bold())
    };
    let s2 = match current {
        1 => Span::styled("○ 2. Operator Wallet", theme::muted_style()),
        2 => Span::styled("● 2. Operator Wallet", theme::sky_bold()),
        _ => Span::styled("✓ 2. Operator Wallet", theme::accent_bold()),
    };
    let s3 = if current >= 3 {
        Span::styled("● 3. Launch Dashboard", theme::accent_bold())
    } else {
        Span::styled("○ 3. Launch Dashboard", theme::muted_style())
    };
    let sep = Span::styled("   ━━   ", theme::border_style());
    frame.render_widget(
        Paragraph::new(Line::from(vec![s1, sep.clone(), s2, sep, s3]))
            .alignment(ratatui::layout::Alignment::Center),
        area,
    );
}

fn render_input_box(frame: &mut Frame, area: Rect, label: &str, display: &str, focused: bool, placeholder: &str) {
    let border = if focused {
        theme::active_border_style()
    } else {
        theme::border_style()
    };
    let title_style = if focused { theme::sky_bold() } else { theme::muted_style() };
    let block = Block::default()
        .title(Span::styled(format!(" {label} "), title_style))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(border)
        .style(theme::bg_style());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let line = if display.is_empty() {
        Line::styled(placeholder, theme::muted_style())
    } else if focused {
        Line::from(vec![
            Span::styled(display, theme::strong()),
            Span::styled("▏", theme::sky_bold()),
        ])
    } else {
        Line::styled(display, theme::strong())
    };
    frame.render_widget(Paragraph::new(line), inner);
}

fn render_wizard(
    frame: &mut Frame,
    step: &Step,
    is_container: bool,
    has_rpc: bool,
    rpc_display: &str,
    hit: &mut pointer::Pointer,
    tick: u64,
) {
    let area = frame.area();
    hit.begin_frame(false);
    frame.render_widget(Block::default().style(theme::bg_style()), area);

    let step_num = match step {
        Step::RpcInput { .. } => 1,
        Step::CreatedSummary { .. } => 3,
        _ => 2,
    };

    // Centered Obsidian setup card
    let card_w = area.width.saturating_sub(4).clamp(42, 76);
    let card_h = area.height.saturating_sub(2).clamp(16, 26);
    let card = Rect::new(
        area.x + area.width.saturating_sub(card_w) / 2,
        area.y + area.height.saturating_sub(card_h) / 2,
        card_w,
        card_h,
    );

    let outer = Block::default()
        .title(Line::from(vec![
            Span::styled(" ◆ NPN Kora ", theme::accent_bold()),
            Span::styled(format!("v{} ", crate::update::CURRENT_VERSION), theme::muted_style()),
            Span::styled("· Setup ", theme::sky_bold()),
        ]))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::active_border_style())
        .style(theme::panel_style());
    let inner = outer.inner(card);
    frame.render_widget(outer, card);
    if inner.width < 24 || inner.height < 10 {
        return;
    }
    let padded = Rect::new(
        inner.x + 2,
        inner.y + 1,
        inner.width.saturating_sub(4),
        inner.height.saturating_sub(2),
    );
    let [stepper_row, _, content_area, footer_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(padded);

    render_stepper(frame, stepper_row, step_num, has_rpc);

    match step {
        Step::RpcInput { input, verifying, error } => {
            let [heading, desc, box_row, status_row] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            frame.render_widget(
                Paragraph::new("Connect your Solana mainnet RPC").style(theme::strong()),
                heading,
            );
            frame.render_widget(
                Paragraph::new(
                    "Paste a private HTTPS RPC endpoint (e.g. Helius free plan). Input is masked and stored encrypted — never plaintext.",
                )
                .style(theme::muted_style())
                .wrap(Wrap { trim: true }),
                desc,
            );
            render_input_box(
                frame,
                box_row,
                "Solana Mainnet HTTPS RPC URL",
                &masked(input, 36),
                !*verifying,
                "Paste https://mainnet.helius-rpc.com/?api-key=…",
            );
            if *verifying {
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} Verifying Solana mainnet RPC endpoint…",
                        theme::spinner(tick)
                    ))
                    .style(theme::sky_bold()),
                    status_row,
                );
            } else if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(format!("! {err}"))
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: true }),
                    status_row,
                );
            } else {
                frame.render_widget(
                    Paragraph::new("Tip: Cmd+V / Ctrl+Shift+V to paste · Ctrl+U to clear")
                        .style(theme::muted_style()),
                    status_row,
                );
            }
            frame.render_widget(
                Paragraph::new("[Enter] Verify & Continue    [Esc] Quit").style(theme::muted_style()),
                footer_row,
            );
        }
        Step::Unlock { needs_wallet, needs_node, passphrase, error } => {
            let [heading, desc, box_row, status_row] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            let title = if *needs_wallet && *needs_node {
                "Unlock your encrypted operator"
            } else if *needs_wallet {
                "Unlock your encrypted operator wallet"
            } else {
                "Unlock your encrypted RPC & node identity"
            };
            frame.render_widget(Paragraph::new(title).style(theme::strong()), heading);
            frame.render_widget(
                Paragraph::new(
                    "Enter the passphrase you created during setup. It stays in RAM only and is never written to disk.",
                )
                .style(theme::muted_style())
                .wrap(Wrap { trim: true }),
                desc,
            );
            render_input_box(
                frame,
                box_row,
                "Operator Passphrase",
                &masked(passphrase, 32),
                true,
                "Type your passphrase and press Enter",
            );
            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(format!("! {err}"))
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: true }),
                    status_row,
                );
            }
            frame.render_widget(
                Paragraph::new("[Enter] Unlock & Launch Dashboard    [Esc] Quit")
                    .style(theme::muted_style()),
                footer_row,
            );
        }
        Step::WalletChoose { selected, error } => {
            let options = WalletOption::all(is_container);
            let list_h = options.len() as u16;
            let [heading, sub, list_area, _, hint_area] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Length(list_h),
                Constraint::Length(1),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            frame.render_widget(
                Paragraph::new("Choose your operator wallet").style(theme::strong()),
                heading,
            );
            let rpc_note = if rpc_display.is_empty() {
                "Mainnet RPC ready".to_owned()
            } else {
                format!("RPC ready: {rpc_display}")
            };
            frame.render_widget(Paragraph::new(rpc_note).style(theme::accent_bold()), sub);

            for (i, opt) in options.iter().enumerate() {
                let row = Rect::new(list_area.x, list_area.y + i as u16, list_area.width, 1);
                let key = KeyCode::Char((b'1' + i as u8) as char);
                hit.bind(row, key);
                let is_sel = i == *selected;
                let style = if hit.hovered(row) {
                    theme::hover_style()
                } else if is_sel {
                    theme::nav_style()
                } else {
                    theme::muted_style()
                };
                let cursor = if is_sel { "›" } else { " " };
                frame.render_widget(
                    Paragraph::new(format!("{cursor} [{}] {}", i + 1, opt.label())).style(style),
                    row,
                );
            }
            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(format!("! {err}"))
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: true }),
                    hint_area,
                );
            } else if let Some(opt) = options.get(*selected) {
                frame.render_widget(
                    Paragraph::new(opt.description(is_container))
                        .style(theme::muted_style())
                        .wrap(Wrap { trim: true }),
                    hint_area,
                );
            }
            frame.render_widget(
                Paragraph::new("↑↓ Choose    [Enter] Continue    [Esc] Quit")
                    .style(theme::muted_style()),
                footer_row,
            );
        }
        Step::SetPassphrase {
            passphrase,
            confirm,
            active_field,
            error,
            ..
        } => {
            let [heading, desc, f1, f2, status_row] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            frame.render_widget(
                Paragraph::new("Create one passphrase to lock this server").style(theme::strong()),
                heading,
            );
            frame.render_widget(
                Paragraph::new(
                    "Encrypts both your operator wallet and RPC URL on /data (Argon2id + AES-256-GCM). Never saved to disk.",
                )
                .style(theme::muted_style())
                .wrap(Wrap { trim: true }),
                desc,
            );
            render_input_box(
                frame,
                f1,
                "Passphrase",
                &masked(passphrase, 32),
                *active_field == 0,
                "Choose a strong passphrase (8+ characters)",
            );
            render_input_box(
                frame,
                f2,
                "Confirm Passphrase",
                &masked(confirm, 32),
                *active_field == 1,
                "Re-type passphrase to confirm",
            );
            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(format!("! {err}"))
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: true }),
                    status_row,
                );
            } else if !passphrase.is_empty() && !confirm.is_empty() {
                if passphrase.as_str() == confirm.as_str() {
                    frame.render_widget(
                        Paragraph::new("✓ Passphrases match").style(theme::accent_bold()),
                        status_row,
                    );
                } else {
                    frame.render_widget(
                        Paragraph::new("Passphrases do not match yet").style(theme::amber_bold()),
                        status_row,
                    );
                }
            }
            frame.render_widget(
                Paragraph::new("[Tab] Next field    [Enter] Save & Continue    [Esc] Back")
                    .style(theme::muted_style()),
                footer_row,
            );
        }
        Step::SecretInput { is_mnemonic, input, error } => {
            let [heading, desc, box_row, status_row] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            let (title, label, ph) = if *is_mnemonic {
                (
                    "Restore from recovery phrase",
                    "12 or 24-word Recovery Phrase (hidden)",
                    "Paste space-separated recovery words",
                )
            } else {
                (
                    "Restore from Base58 private key",
                    "Solana Base58 Secret Key (hidden)",
                    "Paste Base58 private key",
                )
            };
            frame.render_widget(Paragraph::new(title).style(theme::strong()), heading);
            frame.render_widget(
                Paragraph::new("Input is masked and zeroized from memory immediately after import.")
                    .style(theme::muted_style())
                    .wrap(Wrap { trim: true }),
                desc,
            );
            render_input_box(frame, box_row, label, &masked(input, 36), true, ph);
            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(format!("! {err}"))
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: true }),
                    status_row,
                );
            }
            frame.render_widget(
                Paragraph::new("[Enter] Import Wallet    [Esc] Back").style(theme::muted_style()),
                footer_row,
            );
        }
        Step::BackupRestore {
            path,
            passphrase,
            active_field,
            error,
        } => {
            let [heading, f1, f2, status_row] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            frame.render_widget(
                Paragraph::new("Restore encrypted .npn-wallet backup").style(theme::strong()),
                heading,
            );
            render_input_box(
                frame,
                f1,
                "Backup File Path",
                path,
                *active_field == 0,
                "/path/to/operator.npn-wallet",
            );
            render_input_box(
                frame,
                f2,
                "Backup Passphrase",
                &masked(passphrase, 32),
                *active_field == 1,
                "Enter backup passphrase",
            );
            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(format!("! {err}"))
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: true }),
                    status_row,
                );
            }
            frame.render_widget(
                Paragraph::new("[Tab] Next field    [Enter] Restore    [Esc] Back")
                    .style(theme::muted_style()),
                footer_row,
            );
        }
        Step::GcpInput {
            key_version,
            verifying,
            verified,
            error,
        } => {
            let [heading, desc, box_row, status_row] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(3),
                Constraint::Length(3),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            frame.render_widget(
                Paragraph::new("Connect Google Cloud KMS").style(theme::strong()),
                heading,
            );
            frame.render_widget(
                Paragraph::new(
                    "Paste your Ed25519 key version path (projects/…/locations/…/keyRings/…/cryptoKeys/…/cryptoKeyVersions/1). Uses GOOGLE_APPLICATION_CREDENTIALS.",
                )
                .style(theme::muted_style())
                .wrap(Wrap { trim: true }),
                desc,
            );
            render_input_box(
                frame,
                box_row,
                "KMS Key Version Path",
                key_version,
                !*verifying && verified.is_none(),
                "projects/my-proj/locations/global/keyRings/npn/cryptoKeys/op/cryptoKeyVersions/1",
            );
            if *verifying {
                frame.render_widget(
                    Paragraph::new(format!(
                        "{} Verifying Ed25519 key with Google Cloud KMS…",
                        theme::spinner(tick)
                    ))
                    .style(theme::sky_bold()),
                    status_row,
                );
            } else if let Some((_, addr)) = verified {
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::styled(format!("✓ Verified KMS signer: {addr}"), theme::accent_bold()),
                        Line::styled(
                            "Press Enter to launch the dashboard with this hardware-backed signer.",
                            theme::muted_style(),
                        ),
                    ]),
                    status_row,
                );
            } else if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(format!("! {err}"))
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: true }),
                    status_row,
                );
            }
            let foot = if verified.is_some() {
                "[Enter] Confirm & Launch Dashboard    [Esc] Back"
            } else {
                "[Enter] Verify KMS Key    [Esc] Back"
            };
            frame.render_widget(Paragraph::new(foot).style(theme::muted_style()), footer_row);
        }
        Step::PrivyInput {
            fields,
            active_field,
            verifying,
            verified,
            error,
        } => {
            if is_container {
                let [heading, body] = Layout::vertical([
                    Constraint::Length(2),
                    Constraint::Fill(1),
                ])
                .areas(content_area);
                frame.render_widget(
                    Paragraph::new("Privy on Railway / Bunny / Docker").style(theme::strong()),
                    heading,
                );
                frame.render_widget(
                    Paragraph::new(vec![
                        Line::styled(
                            "Containers don't have an OS Keychain, so NPN refuses to save Privy API secrets to disk.",
                            theme::amber_bold(),
                        ),
                        Line::raw(""),
                        Line::styled(
                            "Set these encrypted Variables in Railway / Bunny and redeploy:",
                            theme::strong(),
                        ),
                        Line::styled("  NPN_PRIVY_APP_ID", theme::sky_bold()),
                        Line::styled("  NPN_PRIVY_APP_SECRET", theme::sky_bold()),
                        Line::styled("  NPN_PRIVY_WALLET_ID", theme::sky_bold()),
                        Line::styled("  NPN_PRIVY_AUTH_KEY   (optional)", theme::muted_style()),
                    ])
                    .wrap(Wrap { trim: true }),
                    body,
                );
                frame.render_widget(
                    Paragraph::new("[Esc] Back to wallet choices").style(theme::muted_style()),
                    footer_row,
                );
            } else {
                let [heading, f0, f1, f2, f3, status_row] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(3),
                    Constraint::Length(3),
                    Constraint::Length(3),
                    Constraint::Length(3),
                    Constraint::Fill(1),
                ])
                .areas(content_area);
                frame.render_widget(
                    Paragraph::new("Connect Privy server wallet").style(theme::strong()),
                    heading,
                );
                render_input_box(frame, f0, "Privy App ID", &fields[0], *active_field == 0, "cl...");
                render_input_box(frame, f1, "Privy App Secret", &masked(&fields[1], 28), *active_field == 1, "hidden");
                render_input_box(frame, f2, "Privy Wallet ID", &fields[2], *active_field == 2, "wallet id");
                render_input_box(frame, f3, "Auth Key (optional)", &masked(&fields[3], 28), *active_field == 3, "optional");
                if *verifying {
                    frame.render_widget(
                        Paragraph::new(format!("{} Verifying Privy wallet…", theme::spinner(tick)))
                            .style(theme::sky_bold()),
                        status_row,
                    );
                } else if let Some((addr, _)) = verified {
                    frame.render_widget(
                        Paragraph::new(format!("✓ Verified Privy wallet: {addr} — press Enter to launch"))
                            .style(theme::accent_bold()),
                        status_row,
                    );
                } else if let Some(err) = error {
                    frame.render_widget(
                        Paragraph::new(format!("! {err}"))
                            .style(theme::rose_bold())
                            .wrap(Wrap { trim: true }),
                        status_row,
                    );
                }
                frame.render_widget(
                    Paragraph::new("[Tab] Next field    [Enter] Verify / Launch    [Esc] Back")
                        .style(theme::muted_style()),
                    footer_row,
                );
            }
        }
        Step::CreatedSummary {
            address,
            mnemonic,
            is_container,
            copied,
            ..
        } => {
            let [heading, addr_row, words_area, tip_area] = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(2),
                Constraint::Length(5),
                Constraint::Fill(1),
            ])
            .areas(content_area);
            frame.render_widget(
                Paragraph::new("✓ Operator wallet created & encrypted").style(theme::accent_bold()),
                heading,
            );
            let copy_note = if *copied { "  (copied)" } else { "" };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled("Address: ", theme::muted_style()),
                    Span::styled(address.as_str(), theme::sky_bold()),
                    Span::styled(copy_note, theme::accent_bold()),
                ])),
                addr_row,
            );
            if let Some(words) = mnemonic {
                let block = Block::default()
                    .title(Span::styled(" Recovery Phrase — Save Offline Now ", theme::amber_bold()))
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .border_style(theme::border_style());
                let inner = block.inner(words_area);
                frame.render_widget(block, words_area);
                frame.render_widget(
                    Paragraph::new(words.as_str())
                        .style(theme::strong())
                        .wrap(Wrap { trim: true }),
                    inner,
                );
            }
            let tip = if *is_container {
                "Tip: To keep running unattended across Railway/Bunny restarts, also add your passphrase as NPN_WALLET_PASSPHRASE and NPN_NODE_PASSPHRASE in platform Variables."
            } else {
                "Fund this address with ~0.01 SOL (or swap NEIRO via NPN) to publish your mainnet listing."
            };
            frame.render_widget(
                Paragraph::new(tip)
                    .style(theme::muted_style())
                    .wrap(Wrap { trim: true }),
                tip_area,
            );
            frame.render_widget(
                Paragraph::new("[c] Copy address    [Enter] Launch Dashboard")
                    .style(theme::accent_bold()),
                footer_row,
            );
        }
    }
}

fn finalize_with_wallet(
    mut cfg: OperatorConfig,
    wallet_file: Option<&Path>,
    portable: bool,
    pending_rpc: Option<&Zeroizing<String>>,
    wallet: OperatorWallet,
    wallet_passphrase: Option<&str>,
    node_passphrase: Option<&str>,
) -> Result<OnboardingResult> {
    let root = data_dir()?;
    let effective_node_pass = node_passphrase.or(wallet_passphrase);
    let node_key = if portable || cfg.rpc_is_encrypted() || root.join(npn_core::node::ENCRYPTED_NODE).try_exists()? {
        npn_core::node::load_or_create(&root, effective_node_pass)?
    } else {
        npn_core::node::load_or_create(&root, None)?
    };
    if let Some(rpc_url) = pending_rpc {
        cfg.set_rpc(rpc_url, if portable || cfg.rpc_is_encrypted() { Some(node_key.as_ref()) } else { None })?;
        cfg.save()?;
    } else {
        if cfg.migrate_rpc(&node_key, portable)? {
            cfg.save()?;
        }
        cfg.unlock_rpc(&node_key)?;
    }
    if let Some(path) = wallet_file {
        if !path.try_exists()? {
            let pass = wallet_passphrase.context("Passphrase required to save encrypted wallet")?;
            wallet.save_encrypted_backup_file(path, pass)?;
        }
    } else {
        wallet.save_active()?;
    }
    use solana_sdk::signature::Signer;
    cfg.node_id = Some(node_key.pubkey());
    let recovery = Some(super::app::RecoveryWallet::from_storage(
        &wallet,
        wallet_file.map(Path::to_owned),
    ));
    Ok(OnboardingResult {
        config: cfg,
        signer: wallet.keypair().into(),
        recovery,
        node_key,
    })
}

fn finalize_with_remote(
    mut cfg: OperatorConfig,
    portable: bool,
    pending_rpc: Option<&Zeroizing<String>>,
    selection: privy_store::Selection,
    signer: OperatorSigner,
    passphrase: Option<&str>,
) -> Result<OnboardingResult> {
    let _ = selection;
    let root = data_dir()?;
    let node_pass = if let Some(p) = passphrase {
        Some(Zeroizing::new(p.to_owned()))
    } else if portable {
        Some(crate::container_node_passphrase(&root)?)
    } else {
        None
    };
    let node_key = npn_core::node::load_or_create(&root, node_pass.as_deref().map(|s| s.as_str()))?;
    if let Some(rpc_url) = pending_rpc {
        cfg.set_rpc(rpc_url, if portable || cfg.rpc_is_encrypted() { Some(node_key.as_ref()) } else { None })?;
        cfg.save()?;
    } else {
        if cfg.migrate_rpc(&node_key, portable)? {
            cfg.save()?;
        }
        cfg.unlock_rpc(&node_key)?;
    }
    use solana_sdk::signature::Signer;
    cfg.node_id = Some(node_key.pubkey());
    Ok(OnboardingResult {
        config: cfg,
        signer,
        recovery: None,
        node_key,
    })
}

fn edit_text(dst: &mut String, code: KeyCode, mods: KeyModifiers) {
    match code {
        KeyCode::Char('u') if mods.contains(KeyModifiers::CONTROL) => dst.clear(),
        KeyCode::Backspace => {
            dst.pop();
        }
        KeyCode::Char(c) if !c.is_control() && !mods.contains(KeyModifiers::CONTROL) => dst.push(c),
        _ => {}
    }
}

/// Run the instant full-screen visual onboarding wizard until RPC + Wallet + Node Key are ready.
pub async fn run_onboarding(req: OnboardingRequest<'_>) -> Result<OnboardingResult> {
    let root = data_dir()?;
    let cfg = req.cfg;
    let wallet_file = req.wallet_file;
    let portable = req.portable;
    let is_container = req.is_container;

    let wallet_file_exists = wallet_file.is_some_and(|p| p.try_exists().unwrap_or(false));
    let node_encrypted_exists = root.join(npn_core::node::ENCRYPTED_NODE).try_exists().unwrap_or(false);
    let mut has_rpc = req.has_rpc;
    let mut pending_rpc: Option<Zeroizing<String>> = None;
    let mut rpc_display = if has_rpc { cfg.rpc_display_url() } else { String::new() };
    let mut remote = req.remote;
    let mut local = req.local;
    let mut unlocked_node_pass: Option<Zeroizing<String>> = req.node_passphrase_env;

    // Determine initial screen cleanly:
    // 1. If RPC is missing -> Step 1 (RpcInput)
    // 2. Else if existing encrypted wallet or encrypted node key needs passphrase -> Unlock
    // 3. Else if no wallet yet -> Step 2 (WalletChoose)
    let needs_unlock_wallet = remote.is_none() && local.is_none() && wallet_file_exists;
    let needs_unlock_node = node_encrypted_exists && unlocked_node_pass.is_none();

    let mut step = if !has_rpc {
        Step::RpcInput {
            input: Zeroizing::new(String::new()),
            verifying: false,
            error: None,
        }
    } else if needs_unlock_wallet || needs_unlock_node {
        Step::Unlock {
            needs_wallet: needs_unlock_wallet,
            needs_node: needs_unlock_node,
            passphrase: Zeroizing::new(String::new()),
            error: None,
        }
    } else {
        Step::WalletChoose {
            selected: 0,
            error: None,
        }
    };

    enable_raw_mode()?;
    let mut out = io::stdout();
    execute!(
        out,
        EnterAlternateScreen,
        EnableMouseCapture,
        EnableBracketedPaste,
        crossterm::cursor::Hide
    )?;
    let _screen = Screen;
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    let mut hit = pointer::Pointer::default();
    let mut cursor = pointer::TerminalPointer::default();
    let (tx, mut rx) = mpsc::unbounded_channel::<AsyncOutcome>();
    let mut tick: u64 = 0;

    let signal_quit = Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        let flag = signal_quit.clone();
        tokio::spawn(async move {
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            if let Some(s) = sigterm.as_mut() {
                s.recv().await;
            }
            flag.store(true, Ordering::Release);
        });
    }

    loop {
        if signal_quit.load(Ordering::Acquire) {
            anyhow::bail!(tr("Setup cancelled"));
        }

        // Drain async verification results (RPC probe, GCP KMS verify, Privy verify)
        while let Ok(outcome) = rx.try_recv() {
            match outcome {
                AsyncOutcome::RpcChecked(Ok(display)) => {
                    has_rpc = true;
                    rpc_display = display;
                    if let Step::RpcInput { input, .. } = &step {
                        pending_rpc = Some(input.clone());
                    }
                    // Transition straight into Step 2 (or Unlock if wallet already exists on /data)
                    if remote.is_some() {
                        let choice = remote.take().unwrap();
                        let signer = privy_store::signer(&root, &choice).await?;
                        return finalize_with_remote(
                            cfg,
                            portable,
                            pending_rpc.as_ref(),
                            choice,
                            signer,
                            unlocked_node_pass.as_deref().map(|s| s.as_str()),
                        );
                    } else if let Some(w) = local.take() {
                        return finalize_with_wallet(
                            cfg,
                            wallet_file,
                            portable,
                            pending_rpc.as_ref(),
                            w,
                            req.wallet_passphrase_env.as_deref().map(|s| s.as_str()),
                            unlocked_node_pass.as_deref().map(|s| s.as_str()),
                        );
                    } else if wallet_file_exists || (node_encrypted_exists && unlocked_node_pass.is_none()) {
                        step = Step::Unlock {
                            needs_wallet: wallet_file_exists,
                            needs_node: node_encrypted_exists && unlocked_node_pass.is_none(),
                            passphrase: Zeroizing::new(String::new()),
                            error: None,
                        };
                    } else {
                        step = Step::WalletChoose {
                            selected: 0,
                            error: None,
                        };
                    }
                }
                AsyncOutcome::RpcChecked(Err(msg)) => {
                    if let Step::RpcInput { verifying, error, .. } = &mut step {
                        *verifying = false;
                        *error = Some(msg);
                    }
                }
                AsyncOutcome::GcpVerified(Ok((name, addr))) => {
                    if let Step::GcpInput { verifying, verified, error, .. } = &mut step {
                        *verifying = false;
                        *verified = Some((name, addr));
                        *error = None;
                    }
                }
                AsyncOutcome::GcpVerified(Err(msg)) => {
                    if let Step::GcpInput { verifying, error, .. } = &mut step {
                        *verifying = false;
                        *error = Some(msg);
                    }
                }
                AsyncOutcome::PrivyVerified(Ok((addr, creds))) => {
                    if let Step::PrivyInput { verifying, verified, error, .. } = &mut step {
                        *verifying = false;
                        *verified = Some((addr, creds));
                        *error = None;
                    }
                }
                AsyncOutcome::PrivyVerified(Err(msg)) => {
                    if let Step::PrivyInput { verifying, error, .. } = &mut step {
                        *verifying = false;
                        *error = Some(msg);
                    }
                }
            }
        }

        tick = tick.wrapping_add(1);
        term.draw(|frame| {
            render_wizard(frame, &step, is_container, has_rpc, &rpc_display, &mut hit, tick)
        })?;
        cursor.update(hit.focus().is_some())?;

        if !event::poll(Duration::from_millis(90))? {
            continue;
        }
        match event::read()? {
            Event::Paste(raw) => {
                let pasted = raw.trim().to_owned();
                match &mut step {
                    Step::RpcInput { input, verifying, error } if !*verifying => {
                        input.zeroize();
                        input.push_str(&pasted);
                        *error = None;
                    }
                    Step::Unlock { passphrase, error, .. } => {
                        passphrase.zeroize();
                        passphrase.push_str(&pasted);
                        *error = None;
                    }
                    Step::SetPassphrase { passphrase, confirm, active_field, error, .. } => {
                        let dst = if *active_field == 0 { passphrase } else { confirm };
                        dst.zeroize();
                        dst.push_str(&pasted);
                        *error = None;
                    }
                    Step::SecretInput { input, error, .. } => {
                        input.zeroize();
                        input.push_str(&pasted);
                        *error = None;
                    }
                    Step::BackupRestore { path, passphrase, active_field, error } => {
                        if *active_field == 0 {
                            *path = pasted;
                        } else {
                            passphrase.zeroize();
                            passphrase.push_str(&pasted);
                        }
                        *error = None;
                    }
                    Step::GcpInput { key_version, verifying, verified, error } if !*verifying => {
                        *key_version = pasted;
                        *verified = None;
                        *error = None;
                    }
                    Step::PrivyInput { fields, active_field, verifying, verified, error }
                        if !*verifying && !is_container =>
                    {
                        fields[*active_field].zeroize();
                        fields[*active_field].push_str(&pasted);
                        *verified = None;
                        *error = None;
                    }
                    _ => {}
                }
            }
            Event::Mouse(m) => {
                if let Step::WalletChoose { selected, .. } = &mut step {
                    if let Some(pointer::HitAction::Key(KeyCode::Char(d))) = hit.track(m) {
                        let idx = usize::from(d as u8 - b'1');
                        let opts = WalletOption::all(is_container);
                        if idx < opts.len() {
                            *selected = idx;
                            // Clicking an option opens it immediately
                            if let Some(next_step) = open_wallet_option(opts[idx], wallet_file, portable, is_container, &cfg, pending_rpc.as_ref())? {
                                match next_step {
                                    OptionNext::Step(s) => step = s,
                                    OptionNext::Done(res) => return Ok(res),
                                }
                            }
                        }
                    } else if matches!(m.kind, MouseEventKind::ScrollDown | MouseEventKind::ScrollUp) {
                        let len = WalletOption::all(is_container).len();
                        *selected = if matches!(m.kind, MouseEventKind::ScrollDown) {
                            (*selected + 1) % len
                        } else {
                            (*selected + len - 1) % len
                        };
                    }
                }
            }
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    anyhow::bail!(tr("Setup cancelled"));
                }
                match &mut step {
                    Step::RpcInput { input, verifying, error } => {
                        if *verifying {
                            continue;
                        }
                        match k.code {
                            KeyCode::Esc => anyhow::bail!(tr("Setup cancelled")),
                            KeyCode::Enter => {
                                let url = input.trim().to_owned();
                                if url.is_empty() {
                                    *error = Some("Paste your Solana mainnet HTTPS RPC URL first.".into());
                                    continue;
                                }
                                *verifying = true;
                                *error = None;
                                let tx = tx.clone();
                                tokio::spawn(async move {
                                    let probe = npn_core::test_rpc_endpoint(&url).await;
                                    let res = if probe.ok {
                                        Ok(probe.display_url)
                                    } else {
                                        Err(probe.detail)
                                    };
                                    let _ = tx.send(AsyncOutcome::RpcChecked(res));
                                });
                            }
                            _ => {
                                edit_text(input, k.code, k.modifiers);
                                *error = None;
                            }
                        }
                    }
                    Step::Unlock {
                        needs_wallet,
                        needs_node,
                        passphrase,
                        error,
                    } => match k.code {
                        KeyCode::Esc => anyhow::bail!(tr("Setup cancelled")),
                        KeyCode::Enter => {
                            if passphrase.is_empty() {
                                *error = Some("Enter your passphrase.".into());
                                continue;
                            }
                            let pass = passphrase.as_str();
                            let try_unlock = (|| -> Result<OnboardingResult> {
                                if *needs_node {
                                    let _ = npn_core::node::load_or_create(&root, Some(pass))?;
                                }
                                let unlocked_wallet = if *needs_wallet {
                                    let p = wallet_file.context("Missing wallet file path")?;
                                    Some(OperatorWallet::restore_encrypted_backup_file(p, pass)?)
                                } else {
                                    local.clone()
                                };
                                let node_pass = if *needs_node {
                                    Some(pass)
                                } else {
                                    unlocked_node_pass.as_deref().map(|s| s.as_str())
                                };
                                if let Some(w) = unlocked_wallet {
                                    finalize_with_wallet(
                                        cfg.clone(),
                                        wallet_file,
                                        portable,
                                        pending_rpc.as_ref(),
                                        w,
                                        Some(pass),
                                        node_pass,
                                    )
                                } else if let Some(choice) = &remote {
                                    let _ = choice;
                                    Err(anyhow!("USE_REMOTE_UNLOCK"))
                                } else {
                                    Err(anyhow!("NEED_WALLET_CHOOSE"))
                                }
                            })();
                            match try_unlock {
                                Ok(res) => return Ok(res),
                                Err(e) if e.to_string() == "USE_REMOTE_UNLOCK" => {
                                    let choice = remote.take().unwrap();
                                    let signer = privy_store::signer(&root, &choice).await?;
                                    return finalize_with_remote(
                                        cfg,
                                        portable,
                                        pending_rpc.as_ref(),
                                        choice,
                                        signer,
                                        Some(pass),
                                    );
                                }
                                Err(e) if e.to_string() == "NEED_WALLET_CHOOSE" => {
                                    if *needs_node {
                                        unlocked_node_pass = Some(Zeroizing::new(pass.to_owned()));
                                    }
                                    step = Step::WalletChoose {
                                        selected: 0,
                                        error: None,
                                    };
                                }
                                Err(_) => {
                                    passphrase.zeroize();
                                    *error = Some("Wrong passphrase — please try again.".into());
                                }
                            }
                        }
                        _ => {
                            edit_text(passphrase, k.code, k.modifiers);
                            *error = None;
                        }
                    },
                    Step::WalletChoose { selected, error } => {
                        let opts = WalletOption::all(is_container);
                        match k.code {
                            KeyCode::Esc | KeyCode::Char('q') => anyhow::bail!(tr("Setup cancelled")),
                            KeyCode::Up | KeyCode::Char('k') => {
                                *selected = (*selected + opts.len() - 1) % opts.len();
                                *error = None;
                            }
                            KeyCode::Down | KeyCode::Char('j') => {
                                *selected = (*selected + 1) % opts.len();
                                *error = None;
                            }
                            KeyCode::Char(d)
                                if ('1'..='9').contains(&d)
                                    && usize::from(d as u8 - b'1') < opts.len() =>
                            {
                                *selected = usize::from(d as u8 - b'1');
                                *error = None;
                            }
                            KeyCode::Enter => {
                                match open_wallet_option(
                                    opts[*selected],
                                    wallet_file,
                                    portable,
                                    is_container,
                                    &cfg,
                                    pending_rpc.as_ref(),
                                ) {
                                    Ok(Some(OptionNext::Step(s))) => step = s,
                                    Ok(Some(OptionNext::Done(res))) => return Ok(res),
                                    Ok(None) => {}
                                    Err(e) => *error = Some(e.to_string()),
                                }
                            }
                            _ => {}
                        }
                    }
                    Step::SetPassphrase {
                        passphrase,
                        confirm,
                        active_field,
                        pending_wallet,
                        created_fresh,
                        error,
                    } => match k.code {
                        KeyCode::Esc => {
                            step = Step::WalletChoose {
                                selected: 0,
                                error: None,
                            };
                        }
                        KeyCode::Tab | KeyCode::Down | KeyCode::BackTab | KeyCode::Up => {
                            *active_field = 1 - *active_field;
                        }
                        KeyCode::Enter => {
                            if *active_field == 0 && confirm.is_empty() {
                                *active_field = 1;
                                continue;
                            }
                            if passphrase.len() < 4 {
                                *error = Some("Use at least 4 characters for your passphrase.".into());
                                continue;
                            }
                            if passphrase.as_str() != confirm.as_str() {
                                *error = Some("Passphrases do not match.".into());
                                continue;
                            }
                            let wallet = pending_wallet.clone();
                            let fresh = *created_fresh;
                            let address = wallet.pubkey().to_string();
                            let mnemonic = wallet.mnemonic_phrase().map(|m| Zeroizing::new(m.to_owned()));
                            match finalize_with_wallet(
                                cfg.clone(),
                                wallet_file,
                                portable,
                                pending_rpc.as_ref(),
                                wallet,
                                Some(passphrase.as_str()),
                                unlocked_node_pass.as_deref().map(|s| s.as_str()),
                            ) {
                                Ok(res) => {
                                    if fresh {
                                        step = Step::CreatedSummary {
                                            address,
                                            mnemonic,
                                            is_container,
                                            copied: false,
                                            ready: Some(res),
                                        };
                                    } else {
                                        return Ok(res);
                                    }
                                }
                                Err(e) => *error = Some(e.to_string()),
                            }
                        }
                        _ => {
                            let dst = if *active_field == 0 { passphrase } else { confirm };
                            edit_text(dst, k.code, k.modifiers);
                            *error = None;
                        }
                    },
                    Step::SecretInput {
                        is_mnemonic,
                        input,
                        error,
                    } => match k.code {
                        KeyCode::Esc => {
                            step = Step::WalletChoose {
                                selected: if *is_mnemonic { 1 } else { 2 },
                                error: None,
                            };
                        }
                        KeyCode::Enter => {
                            let imported = if *is_mnemonic {
                                OperatorWallet::from_mnemonic(input.trim())
                            } else {
                                OperatorWallet::from_base58_secret(input.trim())
                            };
                            match imported {
                                Ok(w) => {
                                    if wallet_file.is_some() || portable {
                                        step = Step::SetPassphrase {
                                            passphrase: Zeroizing::new(String::new()),
                                            confirm: Zeroizing::new(String::new()),
                                            active_field: 0,
                                            pending_wallet: w,
                                            created_fresh: false,
                                            error: None,
                                        };
                                    } else {
                                        return finalize_with_wallet(
                                            cfg,
                                            wallet_file,
                                            portable,
                                            pending_rpc.as_ref(),
                                            w,
                                            None,
                                            unlocked_node_pass.as_deref().map(|s| s.as_str()),
                                        );
                                    }
                                }
                                Err(e) => *error = Some(e.to_string()),
                            }
                        }
                        _ => {
                            edit_text(input, k.code, k.modifiers);
                            *error = None;
                        }
                    },
                    Step::BackupRestore {
                        path,
                        passphrase,
                        active_field,
                        error,
                    } => match k.code {
                        KeyCode::Esc => {
                            step = Step::WalletChoose {
                                selected: 3,
                                error: None,
                            };
                        }
                        KeyCode::Tab | KeyCode::Down | KeyCode::BackTab | KeyCode::Up => {
                            *active_field = 1 - *active_field;
                        }
                        KeyCode::Enter => {
                            if *active_field == 0 && passphrase.is_empty() {
                                *active_field = 1;
                                continue;
                            }
                            let p = PathBuf::from(path.trim());
                            match OperatorWallet::restore_encrypted_backup_file(&p, passphrase.as_str()) {
                                Ok(w) => {
                                    if wallet_file.is_some() || portable {
                                        return finalize_with_wallet(
                                            cfg,
                                            wallet_file,
                                            portable,
                                            pending_rpc.as_ref(),
                                            w,
                                            Some(passphrase.as_str()),
                                            unlocked_node_pass.as_deref().map(|s| s.as_str()),
                                        );
                                    } else {
                                        return finalize_with_wallet(
                                            cfg,
                                            wallet_file,
                                            portable,
                                            pending_rpc.as_ref(),
                                            w,
                                            None,
                                            unlocked_node_pass.as_deref().map(|s| s.as_str()),
                                        );
                                    }
                                }
                                Err(e) => *error = Some(e.to_string()),
                            }
                        }
                        _ => {
                            if *active_field == 0 {
                                edit_text(path, k.code, k.modifiers);
                            } else {
                                edit_text(passphrase, k.code, k.modifiers);
                            }
                            *error = None;
                        }
                    },
                    Step::GcpInput {
                        key_version,
                        verifying,
                        verified,
                        error,
                    } => {
                        if *verifying {
                            continue;
                        }
                        match k.code {
                            KeyCode::Esc => {
                                step = Step::WalletChoose {
                                    selected: 4,
                                    error: None,
                                };
                            }
                            KeyCode::Enter => {
                                if let Some((name, addr)) = verified.clone() {
                                    if privy_store::saved_gcp(&root)?.is_none() {
                                        privy_store::activate_gcp(&root, addr, &name)?;
                                    } else {
                                        privy_store::select_gcp(&root, addr)?;
                                    }
                                    let sel = privy_store::selected(&root)?.context("Missing KMS selection")?;
                                    let signer = privy_store::signer(&root, &sel).await?;
                                    return finalize_with_remote(
                                        cfg,
                                        portable,
                                        pending_rpc.as_ref(),
                                        sel,
                                        signer,
                                        unlocked_node_pass.as_deref().map(|s| s.as_str()),
                                    );
                                }
                                match npn_core::gcp::resource_name(key_version.trim()) {
                                    Ok(canonical) => {
                                        *verifying = true;
                                        *error = None;
                                        let tx = tx.clone();
                                        tokio::spawn(async move {
                                            let res = npn_core::gcp::verify_expected(&canonical, None)
                                                .await
                                                .map(|addr| (canonical, addr))
                                                .map_err(|e| e.to_string());
                                            let _ = tx.send(AsyncOutcome::GcpVerified(res));
                                        });
                                    }
                                    Err(e) => *error = Some(e.to_string()),
                                }
                            }
                            _ => {
                                edit_text(key_version, k.code, k.modifiers);
                                *verified = None;
                                *error = None;
                            }
                        }
                    }
                    Step::PrivyInput {
                        fields,
                        active_field,
                        verifying,
                        verified,
                        error,
                    } => {
                        if *verifying {
                            continue;
                        }
                        if is_container {
                            if matches!(k.code, KeyCode::Esc | KeyCode::Enter) {
                                step = Step::WalletChoose {
                                    selected: 0,
                                    error: None,
                                };
                            }
                            continue;
                        }
                        match k.code {
                            KeyCode::Esc => {
                                step = Step::WalletChoose {
                                    selected: 0,
                                    error: None,
                                };
                            }
                            KeyCode::Tab | KeyCode::Down => *active_field = (*active_field + 1) % 4,
                            KeyCode::BackTab | KeyCode::Up => *active_field = (*active_field + 3) % 4,
                            KeyCode::Enter => {
                                if let Some((addr, creds)) = verified.take() {
                                    privy_store::activate(
                                        &root,
                                        addr,
                                        privy_store::Source::Keyring,
                                        &creds,
                                    )?;
                                    let sel = privy_store::selected(&root)?.context("Missing Privy selection")?;
                                    let signer = privy_store::signer(&root, &sel).await?;
                                    return finalize_with_remote(
                                        cfg,
                                        portable,
                                        pending_rpc.as_ref(),
                                        sel,
                                        signer,
                                        None,
                                    );
                                }
                                let creds = privy_store::Credentials {
                                    app_id: fields[0].trim().to_owned(),
                                    app_secret: fields[1].trim().to_owned(),
                                    wallet_id: fields[2].trim().to_owned(),
                                    auth_key: fields[3].trim().to_owned(),
                                };
                                if creds.app_id.is_empty() || creds.app_secret.is_empty() || creds.wallet_id.is_empty() {
                                    *error = Some("Fill in App ID, App Secret, and Wallet ID.".into());
                                    continue;
                                }
                                *verifying = true;
                                *error = None;
                                let tx = tx.clone();
                                tokio::spawn(async move {
                                    let res = creds
                                        .verify()
                                        .await
                                        .map(|addr| (addr, creds))
                                        .map_err(|e| e.to_string());
                                    let _ = tx.send(AsyncOutcome::PrivyVerified(res));
                                });
                            }
                            _ => {
                                edit_text(&mut fields[*active_field], k.code, k.modifiers);
                                *verified = None;
                                *error = None;
                            }
                        }
                    }
                    Step::CreatedSummary {
                        address,
                        copied,
                        ready,
                        ..
                    } => match k.code {
                        KeyCode::Char('c') => {
                            if super::copy_public_text(address).is_ok() {
                                *copied = true;
                            }
                        }
                        KeyCode::Enter | KeyCode::Esc => {
                            if let Some(res) = ready.take() {
                                return Ok(res);
                            }
                        }
                        _ => {}
                    },
                }
            }
            _ => {}
        }
    }
}

enum OptionNext {
    Step(Step),
    Done(OnboardingResult),
}

fn open_wallet_option(
    option: WalletOption,
    wallet_file: Option<&Path>,
    portable: bool,
    is_container: bool,
    cfg: &OperatorConfig,
    pending_rpc: Option<&Zeroizing<String>>,
) -> Result<Option<OptionNext>> {
    match option {
        WalletOption::CreateNew => {
            let w = OperatorWallet::generate_new()?;
            if wallet_file.is_some() || portable {
                Ok(Some(OptionNext::Step(Step::SetPassphrase {
                    passphrase: Zeroizing::new(String::new()),
                    confirm: Zeroizing::new(String::new()),
                    active_field: 0,
                    pending_wallet: w,
                    created_fresh: true,
                    error: None,
                })))
            } else {
                let address = w.pubkey().to_string();
                let mnemonic = w.mnemonic_phrase().map(|m| Zeroizing::new(m.to_owned()));
                let res = finalize_with_wallet(cfg.clone(), wallet_file, portable, pending_rpc, w, None, None)?;
                Ok(Some(OptionNext::Step(Step::CreatedSummary {
                    address,
                    mnemonic,
                    is_container,
                    copied: false,
                    ready: Some(res),
                })))
            }
        }
        WalletOption::RestoreMnemonic => Ok(Some(OptionNext::Step(Step::SecretInput {
            is_mnemonic: true,
            input: Zeroizing::new(String::new()),
            error: None,
        }))),
        WalletOption::RestoreBase58 => Ok(Some(OptionNext::Step(Step::SecretInput {
            is_mnemonic: false,
            input: Zeroizing::new(String::new()),
            error: None,
        }))),
        WalletOption::RestoreBackup => Ok(Some(OptionNext::Step(Step::BackupRestore {
            path: String::new(),
            passphrase: Zeroizing::new(String::new()),
            active_field: 0,
            error: None,
        }))),
        WalletOption::GoogleCloudKms => Ok(Some(OptionNext::Step(Step::GcpInput {
            key_version: String::new(),
            verifying: false,
            verified: None,
            error: None,
        }))),
        WalletOption::Privy => Ok(Some(OptionNext::Step(Step::PrivyInput {
            fields: [
                Zeroizing::new(String::new()),
                Zeroizing::new(String::new()),
                Zeroizing::new(String::new()),
                Zeroizing::new(String::new()),
            ],
            active_field: 0,
            verifying: false,
            verified: None,
            error: None,
        }))),
        #[cfg(target_os = "macos")]
        WalletOption::ImportMac => {
            let w = crate::import_mac_with_auth(&npn_core::NativeOwnerAuthorizer)?;
            let res = finalize_with_wallet(cfg.clone(), wallet_file, portable, pending_rpc, w, None, None)?;
            Ok(Some(OptionNext::Done(res)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;

    fn render_step(step: &Step, is_container: bool, has_rpc: bool) -> String {
        let mut term = Terminal::new(TestBackend::new(90, 28)).unwrap();
        let mut hit = pointer::Pointer::default();
        term.draw(|f| render_wizard(f, step, is_container, has_rpc, "https://helius/***", &mut hit, 0))
            .unwrap();
        term.backend()
            .buffer()
            .content()
            .chunks(90)
            .map(|r| r.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn visual_onboarding_renders_every_step_cleanly() {
        let s1 = render_step(
            &Step::RpcInput {
                input: Zeroizing::new("https://mainnet.helius-rpc.com/?api-key=secret".into()),
                verifying: false,
                error: None,
            },
            true,
            false,
        );
        assert!(s1.contains("1. Solana RPC") && s1.contains("Connect your Solana mainnet RPC"));
        assert!(!s1.contains("secret"));

        let s2 = render_step(
            &Step::WalletChoose {
                selected: 0,
                error: None,
            },
            true,
            true,
        );
        assert!(s2.contains("Choose your operator wallet") && s2.contains("Create new wallet"));
        assert!(s2.contains("Google Cloud KMS"));

        let s3 = render_step(
            &Step::Unlock {
                needs_wallet: true,
                needs_node: true,
                passphrase: Zeroizing::new(String::new()),
                error: None,
            },
            true,
            true,
        );
        assert!(s3.contains("Unlock your encrypted operator"));
    }
}
