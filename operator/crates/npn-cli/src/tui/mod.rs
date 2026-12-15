use crate::language::tr;
mod language_picker;
mod palette;
pub mod onboarding;
pub mod app;
pub(crate) mod pointer;
mod qr;
mod swap;
mod withdrawal;
mod wallet_screen;
mod wallets;
mod theme;
mod dashboard;
mod settings;
mod policy_lists;
mod relay_picker;
mod prices;
mod privy;
mod gcp;
mod ui;
use app::{AppState,ImportMode,Modal,Tab};
use anyhow::{ensure,Context,Result};
use crossterm::{event::{self,DisableMouseCapture,EnableMouseCapture,DisableBracketedPaste,EnableBracketedPaste,Event,KeyCode,KeyEventKind,KeyModifiers,MouseEventKind},execute,terminal::{disable_raw_mode,enable_raw_mode,EnterAlternateScreen,LeaveAlternateScreen}};
use npn_core::{
    EngineCommand, EngineEvent, EngineHandle, NativeOwnerAuthorizer, OperatorConfig,
    OperatorWallet, OwnerAuthError, OwnerAuthorizer,
};
use ratatui::{backend::CrosstermBackend, Terminal};
#[cfg(target_os = "linux")]
use std::{io::IsTerminal, path::PathBuf};
use std::{
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use zeroize::{Zeroize, Zeroizing};

pub(super) fn allow_hover_mouse() -> bool {
    std::env::var_os("NPN_CONTAINER").is_none()
        && std::env::var_os("SSH_CONNECTION").is_none()
        && std::env::var_os("SSH_TTY").is_none()
}

pub(super) fn enter_screen(out: &mut impl Write, hide_cursor: bool) -> io::Result<()> {
    execute!(out, EnterAlternateScreen)?;
    if allow_hover_mouse() {
        // Local desktop: full mouse clicks + hover highlights.
        execute!(out, EnableMouseCapture)?;
    } else {
        // Over SSH / containers (Railway, Bunny): explicitly clear any stuck hover tracking
        // (1003/1002) and enable clicks + wheel (1000 + 1006) so disconnects never flood 35;x;yM.
        out.write_all(b"\x1b[?1003l\x1b[?1002l\x1b[?1000h\x1b[?1006h")?;
        out.flush()?;
    }
    if hide_cursor {
        execute!(out, crossterm::cursor::Hide)?;
    }
    Ok(())
}

struct Screen;
impl Drop for Screen {
    fn drop(&mut self) {
        let _=execute!(io::stdout(),DisableBracketedPaste,DisableMouseCapture,LeaveAlternateScreen,crossterm::cursor::Show);
        let _=disable_raw_mode();
    }
}

fn read_portable_wallet(path: &Path) -> Result<OperatorWallet> {
    // Only the masked file-password prompt runs on the normal terminal screen.
    disable_raw_mode()?;
    execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen, crossterm::cursor::Show)?;
    let result = crate::secret(tr("Unlock the source wallet file: "))
        .and_then(|password| OperatorWallet::restore_encrypted_backup_file(path, &password));
    enable_raw_mode()?;
    enter_screen(&mut io::stdout(), true)?;
    result
}

struct TuiOwnerAuthorizer {
    #[cfg(target_os = "linux")]
    portable_file: Option<PathBuf>,
    needs_redraw: AtomicBool,
}

impl TuiOwnerAuthorizer {
    fn new(_portable_file: Option<&Path>) -> Self {
        Self {
            #[cfg(target_os = "linux")]
            portable_file: _portable_file.map(Path::to_owned),
            needs_redraw: AtomicBool::new(false),
        }
    }

    #[cfg(target_os = "linux")]
    fn confirm_on_tty(&self, reason: &str) -> Result<(), OwnerAuthError> {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), DisableMouseCapture, LeaveAlternateScreen, crossterm::cursor::Show);
        let is_tty = io::stdin().is_terminal() && io::stderr().is_terminal();
        let res = npn_core::owner_auth::authorize_headless_with(
            reason,
            self.portable_file.as_deref(),
            is_tty,
            |prompt| rpassword::prompt_password(prompt),
            |prompt| {
                let mut err = io::stderr();
                write!(err, "{prompt}")?;
                err.flush()?;
                let mut answer = String::new();
                io::stdin().read_line(&mut answer)?;
                Ok(answer.trim_end_matches(['\r', '\n']).to_owned())
            },
        );
        let _ = enable_raw_mode();
        let _ = enter_screen(&mut io::stdout(), true);
        self.needs_redraw.store(true, Ordering::Release);
        res
    }

    #[cfg(target_os = "linux")]
    fn authorize_linux(&self, action: &str, reason: &str) -> Result<(), OwnerAuthError> {
        use npn_core::owner_auth::{
            authorize_with_fallback, detect_linux_auth_env, linux_auth_strategy, LinuxAuthStrategy,
        };
        let env = detect_linux_auth_env(self.portable_file.is_some());
        if linux_auth_strategy(env) == LinuxAuthStrategy::HeadlessTty {
            return self.confirm_on_tty(reason);
        }
        authorize_with_fallback(NativeOwnerAuthorizer.try_linux_polkit(action), || {
            self.confirm_on_tty(reason)
        })
    }
}

impl OwnerAuthorizer for TuiOwnerAuthorizer {
    fn authorize(&self, reason: &str) -> Result<(), OwnerAuthError> {
        #[cfg(target_os = "linux")]
        return self.authorize_linux("app.neiropay.npn-operator.recover", reason);
        #[cfg(not(target_os = "linux"))]
        NativeOwnerAuthorizer.authorize(reason)
    }

    fn authorize_swap(&self, reason: &str) -> Result<(), OwnerAuthError> {
        #[cfg(target_os = "linux")]
        return self.authorize_linux("app.neiropay.npn-operator.swap", reason);
        #[cfg(not(target_os = "linux"))]
        NativeOwnerAuthorizer.authorize_swap(reason)
    }

    fn authorize_withdrawal(&self, reason: &str) -> Result<(), OwnerAuthError> {
        #[cfg(target_os = "linux")]
        return self.authorize_linux("app.neiropay.npn-operator.withdraw", reason);
        #[cfg(not(target_os = "linux"))]
        NativeOwnerAuthorizer.authorize_withdrawal(reason)
    }
}

pub async fn run(backend: &EngineHandle, wallet: Option<app::RecoveryWallet>, cfg: OperatorConfig, file: Option<&Path>) -> Result<bool> {
    let auth = TuiOwnerAuthorizer::new(file);
    run_with_auth(backend, wallet, cfg, file, &auth, Some(&auth.needs_redraw)).await
}

pub async fn run_with_auth(
    backend: &EngineHandle,
    wallet: Option<app::RecoveryWallet>,
    cfg: OperatorConfig,
    file: Option<&Path>,
    auth: &dyn OwnerAuthorizer,
    auth_redraw: Option<&AtomicBool>,
) -> Result<bool> {
    enable_raw_mode()?;
    let _screen = Screen;
    enter_screen(&mut io::stdout(), false)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut app = AppState::new(backend.snapshot(), wallet, cfg);
    app.portable_file = file.map(Path::to_owned);
    let mut events = backend.subscribe();
    let mut receipts_dirty = true;
    let mut terminal_pointer = pointer::TerminalPointer::default();
    let local_watch = crate::update::watch().ok();
    let (local_tx, local_rx) = std::sync::mpsc::sync_channel(1);
    let (release_tx, mut release_rx) = tokio::sync::mpsc::channel(1);
    let upstream = std::sync::Arc::new(tokio::sync::Mutex::new(crate::update::Upstream::default()));
    let check_release = |manual| {
        let _ = local_tx.try_send(manual);
        let Ok(mut checker) = upstream.clone().try_lock_owned() else { return };
        let sender = release_tx.clone();
        tokio::spawn(async move {
            let result = checker.check().await;
            let _ = sender.send((manual, result)).await;
        });
    };
    let mut next_release_check = std::time::Instant::now();
    let mut bracketed_paste = false;
    let shutdown_signal = std::sync::Arc::new(AtomicBool::new(false));
    {
        let flag = shutdown_signal.clone();
        tokio::spawn(async move {
            #[cfg(unix)]
            {
                use tokio::signal::unix::{signal, SignalKind};
                let mut sigint = signal(SignalKind::interrupt()).ok();
                let mut sigterm = signal(SignalKind::terminate()).ok();
                tokio::select! {
                    _ = async {
                        if let Some(s) = sigint.as_mut() {
                            s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                    _ = async {
                        if let Some(s) = sigterm.as_mut() {
                            s.recv().await;
                        } else {
                            std::future::pending::<()>().await;
                        }
                    } => {}
                }
                flag.store(true, Ordering::Release);
            }
            #[cfg(not(unix))]
            {
                let _ = tokio::signal::ctrl_c().await;
                flag.store(true, Ordering::Release);
            }
        });
    }
    loop {
        if shutdown_signal.load(Ordering::Acquire) {
            break;
        }
        if std::time::Instant::now() >= next_release_check {
            check_release(false);
            next_release_check = std::time::Instant::now() + Duration::from_secs(15 * 60);
        }
        let manual_check = local_rx.try_recv().ok();
        if manual_check.is_some() || local_watch.as_ref().is_some_and(|(_,rx)| rx.try_recv().is_ok()) {
            match crate::update::candidate() {
                Ok(found) => {
                    app.local_update = found.map(|(v,_)| localized!("NPN {v} staged · npn update --install --sha256 <trusted digest>", v));
                    if manual_check == Some(true) {
                        app.show_toast(app.local_update.clone().unwrap_or_else(|| localized!("NPN {} · no newer local build · checking Kora…",crate::update::CURRENT_VERSION)),false);
                    }
                }
                Err(_) => {
                    app.local_update = None;
                    if manual_check == Some(true) { app.show_toast(tr("Cannot read the local updates folder"),true); }
                }
            }
        }
        if let Ok((manual, result)) = release_rx.try_recv() {
            match result {
                Ok((behind, message)) => {
                    app.kora_update = behind.then(|| message.clone());
                    if manual && app.local_update.is_none() { app.show_toast(message,false); }
                }
                Err(_) if manual => app.show_toast(tr("Unable to check upstream Kora releases"), true),
                _ => {}
            }
        }
        loop {
            let event = match events.try_recv() {
                Ok(event) => event,
                Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {
                    receipts_dirty = true;
                    continue;
                }
                Err(_) => break,
            };
            match event {
                EngineEvent::Error(s) => {
                    if let Some(Modal::Join { phase, .. }) = &mut app.modal {
                        if matches!(phase, app::JoinPhase::Submitting) {
                            *phase = app::JoinPhase::Failed(s.clone());
                        }
                    }
                    app.show_toast(s, true);
                }
                EngineEvent::Notice(s) => app.show_toast(s, false),
                EngineEvent::NetworkJoined { signature } => {
                    if let Some(Modal::Join { phase, .. }) = &mut app.modal {
                        *phase = app::JoinPhase::Confirmed(signature.clone());
                    }
                    app.show_toast(localized!("Listing confirmed {signature}", signature), false);
                }
                EngineEvent::WalletReceiptsChanged => receipts_dirty = true,
                EngineEvent::PolicySaved => return Ok(true),
                EngineEvent::RpcChanged(config) => {
                    app.config = *config;
                    app.rpc_probe = None;
                }
                EngineEvent::HostingFailed(message) => {
                    app.relay_applying = false;
                    match &mut app.modal {
                        Some(Modal::Relay(editor)) => editor.apply_failed(message),
                        _ => app.show_toast(message,true),
                    }
                }
                EngineEvent::HostingChanged(mode, origin) => {
                    if app.relay_applying {
                        app.modal=None;
                        app.relay_applying=false;
                    }
                    app.config.set_hosting(mode, origin);
                    app.show_toast(tr("Hosting saved. Review your listing to publish changes."), false);
                }
                EngineEvent::PriceResult{id,changed,result}=>{
                    if changed {
                        app.config.reload_price_settings()?;
                    }
                    let received=if let Some(Modal::Prices(dialog))=&mut app.modal {
                        dialog.complete(id,&result,&app.config)
                    }else{false};
                    if !received {
                        match result {Ok(msg)=>app.show_toast(msg,false),Err(err)=>app.show_toast(err,true)}
                    }
                }
                EngineEvent::RpcTested(result) => app.rpc_probe = Some(result),
                _ => {}
            }
        }
        if let Some(Modal::Relay(editor)) = app.modal.as_mut() {
            editor.poll().await;
        }
        if let Some(Modal::Cloud(d)) = &mut app.modal { d.poll().await; if d.restart { return Ok(true); } }
        if let Some(Modal::Privy(d)) = &mut app.modal { d.poll().await; if d.restart { return Ok(true); } }
        if let Some(Modal::Wallets(d)) = &mut app.modal { d.poll().await; if d.restart { return Ok(true); } }
        if let Some(Modal::Swap(d)) = &mut app.modal { d.tick(); }
        if let Some(Modal::Withdraw(d)) = &mut app.modal { d.tick(); }
        if app.tab == Tab::Wallet && app.modal.is_none() {
            if receipts_dirty {
                app.receipts = wallet_screen::WalletReceipts::read(backend);
                receipts_dirty = false;
            }
        } else { receipts_dirty = true; }
        app.expire_recovery(std::time::Instant::now());
        if app.modal.is_none() { app.export_target=None; }
        if std::mem::take(&mut app.needs_redraw)
            || auth_redraw.is_some_and(|flag| flag.swap(false, Ordering::AcqRel))
        {
            term.clear()?;
        }
        app.update_snapshot(backend.snapshot());
        let needs_paste = matches!(app.modal, Some(Modal::ImportWallet { .. })) || matches!(app.modal, Some(Modal::Withdraw(_) | Modal::Cloud(_) | Modal::Privy(_) | Modal::PolicyList(_)))
            || matches!(&app.modal, Some(Modal::Prices(d)) if d.editing_key());
        if needs_paste != bracketed_paste {
            if needs_paste { execute!(io::stdout(), EnableBracketedPaste)?; }
            else { execute!(io::stdout(), DisableBracketedPaste)?; }
            bracketed_paste = needs_paste;
        }
        app.frame_tick = app.frame_tick.wrapping_add(1);
        term.draw(|frame| ui::render(frame, &mut app))?;
        terminal_pointer.update(app.hit.focus().is_some())?;
        let poll_ms = if matches!(&app.modal, Some(Modal::Swap(d)) if d.is_busy())
            || matches!(
                app.modal,
                Some(Modal::Palette(_) | Modal::Join { phase: app::JoinPhase::Submitting, .. })
            )
        {
            100
        } else {
            180
        };
        if !event::poll(Duration::from_millis(poll_ms))? { continue; }
        let result = match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) { break; }
                if k.code == KeyCode::Char('k') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    if matches!(app.modal, Some(Modal::Palette(_))) {
                        app.modal = None;
                    } else if app.modal.is_none() {
                        app.modal = Some(Modal::Palette(palette::Palette::open()));
                    }
                    Ok(())
                } else if app.modal.is_some() {
                    modal(&mut app, backend, auth, k.code)
                } else {
                    key(&mut app, backend, auth, &check_release, k.code).await
                }
            }
            Event::Paste(value) => {
                let value = Zeroizing::new(value);
                match &mut app.modal {
                    Some(Modal::PolicyList(d)) => d.paste(&value),
                    Some(Modal::Withdraw(d)) => d.paste(&value),
                    Some(Modal::Prices(d)) => d.paste(&value),
                    Some(Modal::Privy(d)) => d.paste(&value),
                    Some(Modal::Cloud(d)) => d.paste(&value),
                    Some(Modal::ImportWallet{ input,passphrase,active_field,.. }) if value.len()<=16384 => {
                        let dst = if *active_field==1 { passphrase } else { input };
                        dst.zeroize();
                        dst.push_str(value.trim());
                    }
                    _ => {}
                }
                Ok(())
            }
            Event::Mouse(m) => {
                let picked = app.hit.track(m);
                if let Some(action) = picked {
                    match action {
                        pointer::HitAction::Key(k) => {
                            if app.modal.is_some() { modal(&mut app, backend, auth, k) } else { key(&mut app, backend, auth, &check_release, k).await }
                        }
                        pointer::HitAction::VerifyRelay(field) => {
                            settings::verify_relay(&mut app,field);
                            Ok(())
                        }
                        pointer::HitAction::Settings(field) => {
                            app.settings_field = field;
                            key(&mut app, backend, auth, &check_release, KeyCode::Enter).await
                        }
                        pointer::HitAction::Filter(filter) => {
                            app.activity_filter = filter; app.activity_scroll = 0; app.activity_selected = 0; Ok(())
                        }
                        pointer::HitAction::ActivityRow(index) => {
                            app.activity_selected = index;
                            Ok(())
                        }
                        pointer::HitAction::SwapPreset(pct) => {
                            let avail = app.snapshot.neiro_raw;
                            if let Some(Modal::Swap(d)) = &mut app.modal {
                                d.apply_preset(pct, avail);
                            }
                            Ok(())
                        }
                        pointer::HitAction::PaletteRow(index) => {
                            let cmd = if let Some(Modal::Palette(p)) = &mut app.modal {
                                p.select_index(index)
                            } else {
                                None
                            };
                            if let Some(cmd) = cmd {
                                app.modal = None;
                                run_palette_command(&mut app, backend, cmd)?;
                            }
                            Ok(())
                        }
                        pointer::HitAction::WalletRow(index) => {
                            if let Some(Modal::Wallets(d)) = &mut app.modal { d.focus(index); }
                            Ok(())
                        }
                        pointer::HitAction::FormField(index) => {
                            match &mut app.modal {
                                Some(Modal::Backup { active_field, .. } | Modal::ImportWallet { active_field, .. }) => *active_field = index,
                                Some(Modal::Withdraw(d)) => d.focus(index),
                                Some(Modal::Privy(d)) => d.focus(index),
                                Some(Modal::Cloud(d)) => d.focus(index),
                                _ => {}
                            }
                            Ok(())
                        }
                    }
                } else {
                    if app.modal.is_none() && app.tab == app::Tab::Activity {
                        match m.kind {
                            MouseEventKind::ScrollDown => scroll(&mut app,true),
                            MouseEventKind::ScrollUp => scroll(&mut app,false),
                            _ => {}
                        }
                    }
                    Ok(())
                }
            }
            _=>Ok(())
        };
        if let Err(e)=result {app.show_toast(e.to_string(),true);}
        if app.should_quit {break;}
    }
    Ok(false)
}

fn scroll(a:&mut AppState,down:bool) {
    let len = a.filtered_activity().len();
    if len == 0 {
        a.activity_scroll = 0;
        a.activity_selected = 0;
        return;
    }
    a.activity_selected = if down {
        (a.activity_selected + 1).min(len - 1)
    } else {
        a.activity_selected.saturating_sub(1)
    };
}
pub(crate) fn trigger_reveal_mnemonic(a: &mut AppState, auth: &dyn OwnerAuthorizer) {
    if !a.has_recovery_wallet() {
        a.show_toast(tr("Recovery requires a local wallet. Open Wallet → Manage wallets."), false);
        return;
    }
    if !a.has_mnemonic() {
        a.show_toast(
            tr("Raw-key wallet has no 12-word phrase. Press [b] to export an encrypted backup."),
            false,
        );
        return;
    }
    match a.open_reveal_mnemonic(auth) {
        Ok(()) => {}
        Err(OwnerAuthError::Cancelled) => {
            a.show_toast(tr("Owner authentication cancelled — recovery phrase kept hidden"), false);
        }
        Err(OwnerAuthError::Unavailable(msg)) => {
            a.show_toast(localized!("Owner authentication unavailable: {msg}", msg), true);
        }
        Err(OwnerAuthError::Failed(msg)) => {
            a.show_toast(localized!("Owner authentication failed: {msg}", msg), true);
        }
    }
}

pub(crate) fn trigger_backup_export(a: &mut AppState, auth: &dyn OwnerAuthorizer) {
    if !a.has_recovery_wallet() {
        a.show_toast(tr("Recovery requires a local wallet. Open Wallet → Manage wallets."), false);
        return;
    }
    match a.open_backup_modal(auth) {
        Ok(()) => {}
        Err(OwnerAuthError::Cancelled) => {
            a.show_toast(tr("Owner authentication cancelled — backup aborted"), false);
        }
        Err(OwnerAuthError::Unavailable(msg)) => {
            a.show_toast(localized!("Owner authentication unavailable: {msg}", msg), true);
        }
        Err(OwnerAuthError::Failed(msg)) => {
            a.show_toast(localized!("Owner authentication failed: {msg}", msg), true);
        }
    }
}

async fn key(a: &mut AppState, b: &EngineHandle, auth: &dyn OwnerAuthorizer, check_release: &impl Fn(bool), k: KeyCode) -> Result<()> {
    use KeyCode::*;
    match k {
        Char('1'..='4')=>{if let Char(c)=k{a.tab=app::Tab::ALL[c as usize-'1' as usize];}}
        Tab|Right=>a.tab=a.tab.next(),
        BackTab|Left=>a.tab=a.tab.prev(),
        Char('q')=>a.should_quit=true,
        Char('?')=>a.modal=Some(Modal::Help),
        Char('/')=>a.modal=Some(Modal::Palette(palette::Palette::open())),
        Char('f')=>{a.activity_filter=a.activity_filter.next();a.activity_scroll=0;a.activity_selected=0;}
        Char('j')|Char('k')|Down|Up if a.tab==app::Tab::Activity=>scroll(a,matches!(k,Char('j')|Down)),
        Char('o') if a.tab==app::Tab::Activity => {
            if let Some(sig) = a.filtered_activity().get(a.activity_selected).and_then(|item| item.signature.as_deref()) {
                let url = format!("https://orbmarkets.io/tx/{sig}");
                open_public_url(&url)?;
                a.show_toast("Opened transaction in Orb Explorer", false);
            }
        }
        Char('c') if a.tab==app::Tab::Activity => {
            if let Some(sig) = a.filtered_activity().get(a.activity_selected).and_then(|item| item.signature.as_deref()).map(str::to_owned) {
                let copied = copy_public_text(&sig)?;
                a.show_toast(format!("Signature {copied}"), false);
            } else {
                let copied = copy_public_text(&a.snapshot.pubkey)?;
                a.show_toast(format!("{} {copied}", tr("Address")), false);
            }
        }
        Up|Down if a.tab==app::Tab::Settings => settings::step(a, k == Down),
        Char('j')=>{
            ensure!(a.snapshot.balances_known, tr("Refresh the mainnet account before joining"));
            ensure!(!a.snapshot.listed_on_chain, tr("This operator is already listed"));
            let quote = a.snapshot.listing_quote.context(tr("Refresh to get the current listing cost."))?;
            a.modal=Some(Modal::Join { quote, phase: app::JoinPhase::Review });
        }
        Char('d') if matches!(a.tab, app::Tab::Wallet | app::Tab::Overview) => a.modal = Some(Modal::Receive),
        Char('r')=>b.send(EngineCommand::RefreshBalances)?,
        Char('u')=>check_release(true),
        Char('c') | Char('y') => {
            let (value, label) = if k == Char('c') { (&a.snapshot.pubkey, tr("Address")) } else { (&a.snapshot.relay_url, tr("Listing URL")) };
            let copied = copy_public_text(value)?;
            a.show_toast(format!("{label} {copied}"),false);
        }
        Char('m') if a.tab == app::Tab::Wallet => a.modal=Some(Modal::Wallets(wallets::Picker::open(a)?)),
        Char('p') if a.tab == app::Tab::Wallet => a.modal=Some(Modal::Privy(privy::Dialog::open()?)),
        Char('x') if a.tab == app::Tab::Wallet => a.modal=Some(Modal::Withdraw(withdrawal::WithdrawalDialog::open(b)?)),
        Char('w') if matches!(a.tab, app::Tab::Wallet | app::Tab::Overview) => a.modal=Some(Modal::Swap(swap::SwapDialog::open(b)?)),
        Char('s') => trigger_reveal_mnemonic(a, auth),
        Char('b') => trigger_backup_export(a, auth),
        Char('i') => open_recovery_check(a)?,
        Char('v') if a.tab == app::Tab::Wallet => {
            ensure!(a.has_recovery_wallet(), tr("This session cannot access wallet recovery."));
            a.modal=Some(Modal::Recovery{has_words:a.has_mnemonic(),backed_up:a.snapshot.has_backup,address:a.snapshot.pubkey.clone()});
        },
        F(n @ (6|7)) if a.tab==app::Tab::Wallet => {
            if let Some(url) = a.receipts.orb_link(n) {
                let copied=copy_public_text(&url)?;
                a.show_toast(localized!("Orb receipt link {copied}", copied),false);
            }
        }
        F(2) if a.tab==app::Tab::Settings => settings::verify_relay(a,a.settings_field),
        Char('e')|Enter if a.tab==app::Tab::Settings && a.settings_field==settings::SettingsField::PolicyFile => {
            let path=crate::policy_file::locate()?;
            disable_raw_mode()?;
            execute!(io::stdout(),DisableMouseCapture,LeaveAlternateScreen,crossterm::cursor::Show)?;
            let edited=crate::policy_file::edit(&path);
            enable_raw_mode()?;
            enter_screen(&mut io::stdout(), true)?;
            a.needs_redraw=true;
            edited.map_err(|error| anyhow::anyhow!("{error:#}"))?;
            b.send(EngineCommand::ReloadPolicy)?;
        }
        Char('e')|Enter if a.tab==app::Tab::Settings => settings::open(a),
        Char('t') if a.tab==app::Tab::Settings && a.settings_field==settings::SettingsField::PriceFeed =>{
            b.send(EngineCommand::Prices {id:0,action:npn_core::prices::PriceRequest::Check(a.config.price_feed)})?;
        }
        Char('t') if a.tab==app::Tab::Settings=>{
            b.send(EngineCommand::TestRpc(a.config.effective_rpc_url()?))?;
        }
        _=>{}
    }
    Ok(())
}
fn open_recovery_check(a: &mut AppState) -> Result<()> {
    ensure!(a.has_recovery_wallet(), tr("Choose a local wallet under Manage wallets for recovery."));
    show_import(a, false);
    Ok(())
}
fn show_import(a:&mut AppState, adding:bool) {
    a.modal = Some(Modal::ImportWallet {
        adding,
        mode: ImportMode::BackupFile,
        input: Zeroizing::new(String::new()),
        passphrase: Zeroizing::new(String::new()),
        active_field: 0,
        error: None,
    });
}
pub(super) fn open_public_url(url: &str) -> Result<()> {
    const PREFIX: &str = "https://orbmarkets.io/tx/";
    let sig = url
        .strip_prefix(PREFIX)
        .context("Only Orb transaction links can be opened.")?;
    ensure!(
        (64..=88).contains(&sig.len())
            && sig
                .bytes()
                .all(|b| matches!(b, b'1'..=b'9' | b'A'..=b'H' | b'J'..=b'N' | b'P'..=b'Z' | b'a'..=b'k' | b'm'..=b'z')),
        "Invalid transaction signature in URL."
    );
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("/usr/bin/open")
            .arg(url)
            .spawn()
            .context("Could not open browser")?;
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(url)
            .spawn()
            .context("Could not open browser")?;
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn()
            .context("Could not open browser")?;
        return Ok(());
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    anyhow::bail!("Opening links is not supported on this platform")
}

fn run_palette_command(
    a: &mut AppState,
    b: &EngineHandle,
    cmd: palette::PaletteCommand,
) -> Result<()> {
    use palette::PaletteCommand::*;
    match cmd {
        Swap => a.modal = Some(Modal::Swap(swap::SwapDialog::open(b)?)),
        Withdraw => a.modal = Some(Modal::Withdraw(withdrawal::WithdrawalDialog::open(b)?)),
        Receive => a.modal = Some(Modal::Receive),
        Refresh => {
            b.send(EngineCommand::RefreshBalances)?;
            a.show_toast("Refreshing wallet and listing…", false);
        }
        CopyUrl => {
            let copied = copy_public_text(&a.snapshot.relay_url)?;
            a.show_toast(format!("{} {copied}", tr("Listing URL")), false);
        }
        CopyAddress => {
            let copied = copy_public_text(&a.snapshot.pubkey)?;
            a.show_toast(format!("{} {copied}", tr("Address")), false);
        }
        Wallets => a.modal = Some(Modal::Wallets(wallets::Picker::open(a)?)),
        TabOverview => a.tab = Tab::Overview,
        TabActivity => a.tab = Tab::Activity,
        TabWallet => a.tab = Tab::Wallet,
        TabSettings => a.tab = Tab::Settings,
        Language => a.modal = Some(Modal::Language(language_picker::Picker::open())),
        Help => a.modal = Some(Modal::Help),
    }
    Ok(())
}

fn copy_public_text(value: &str) -> Result<&'static str> {
    #[cfg(target_os = "macos")]
    if std::env::var_os("SSH_CONNECTION").is_none() && std::env::var_os("SSH_TTY").is_none() {
        use std::process::{Command, Stdio};
        let mut child = Command::new("/usr/bin/pbcopy").stdin(Stdio::piped()).spawn()?;
        if let Some(mut input) = child.stdin.take() { input.write_all(value.as_bytes())?; }
        ensure!(child.wait()?.success(), tr("Clipboard unavailable"));
        return Ok(tr("copied"));
    }
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(value);
    print!("\x1b]52;c;{encoded}\x07");
    io::stdout().flush()?;
    Ok(tr("sent to terminal clipboard"))
}
fn edit(text:&mut String,k:KeyCode) {
    match k { KeyCode::Char(c) if !c.is_control()=>text.push(c),KeyCode::Backspace=>{text.pop();},_=>{} }
}
fn modal(a:&mut AppState,b:&EngineHandle,auth:&dyn OwnerAuthorizer,k:KeyCode)->Result<()> {
    use KeyCode::*;
    if a.relay_applying { return Ok(()); }
    if let Some(Modal::Prices(panel))=&mut a.modal {
        match panel.key(k) {
            Some(prices::Action::Close)=>a.modal=None,
            Some(prices::Action::Request(id,action))=>{
                if let Err(error)=b.send(EngineCommand::Prices{id,action}) { panel.complete(id,&Err(error.to_string()),&a.config); }
            }
            None=>()
        }
        return Ok(());
    }
    if matches!(&a.modal,Some(Modal::Wallets(d)) if !d.can_close()) { return Ok(()); }
    if matches!(&a.modal, Some(Modal::Join { phase: app::JoinPhase::Submitting, .. })) { return Ok(()); }
    if k==Esc {
        a.modal=None;return Ok(());
    }
    let dialog=a.modal.as_mut().unwrap();
    match dialog {
        Modal::Language(picker) => {
            if picker.key(k) {
                let saved = picker.save();
                a.modal = None;
                if saved.is_err() { a.show_toast(tr("Could not save language."),true); }
            }
        }
        Modal::Palette(picker) => {
            if let Some(cmd) = picker.key(k) {
                a.modal = None;
                run_palette_command(a, b, cmd)?;
            }
        }
        Modal::Prices(_)=>unreachable!(),
        Modal::Wallets(d) => match k {
            Char('v') => {
                if d.focus_is_active_local() {
                    a.modal=Some(Modal::Recovery{has_words:a.has_mnemonic(), backed_up:a.snapshot.has_backup,address:a.snapshot.pubkey.clone()});
                    return Ok(());
                }
                let (source, backed_up) = d.local_recovery()?;
                a.export_target=Some(source);
                let address=a.recovery_address().context(tr("Select a local wallet"))?.to_owned();
                a.modal=Some(Modal::Recovery{has_words:a.has_mnemonic(),backed_up:backed_up || (address==a.snapshot.pubkey && a.snapshot.has_backup),address});
            }
            Char('g') => a.modal=Some(Modal::Cloud(gcp::Dialog::open()?)),
            Char('p') => a.modal=Some(Modal::Privy(privy::Dialog::open()?)),
            Char('i') if a.portable_file.is_none() => show_import(a,true),
            _ => d.navigate(k, Some(b.node_key()))?,
        },
        Modal::PrivateKey(_) => {},
        Modal::Privy(d) => d.key(k, Some(b.node_key().as_ref())),
        Modal::Cloud(d) => d.key(k)?,
        Modal::Swap(d) => d.key(k,b,auth),
        Modal::Withdraw(d) => d.key(k,b,auth),
        Modal::Recovery{..} => match k {
            Char('k') => a.reveal_private_key(auth)?,
            Char('s') => trigger_reveal_mnemonic(a,auth),
            Char('b') => trigger_backup_export(a,auth),
            Char('i') => open_recovery_check(a)?,
            _ => {}
        },
        Modal::Receive if k == Char('c') => {
            let copied=copy_public_text(&a.snapshot.pubkey)?;
            a.show_toast(localized!("Wallet address {copied}", copied),false);
        }
        Modal::Help | Modal::RevealMnemonic(_) | Modal::Receive => { if matches!(k, Enter | Char('?')) { a.modal = None; } }
        Modal::Leave { quote, review_visible } => {
            if k == Enter && review_visible.get() {
                ensure!(a.snapshot.balances_known && a.snapshot.leave_quote == Some(*quote),
                    tr("Listing or balances changed. Refresh and review again."));
                auth.authorize(tr("Remove your NPN mainnet listing and return refundable rent to your operator wallet"))?;
                b.send(EngineCommand::LeaveNetwork(*quote))?;
                a.modal = None;
                a.show_toast(tr("Removing your listing on mainnet…"), false);
            }
        }
        Modal::Join { quote, phase } => {
            use app::JoinPhase;
            match phase {
                JoinPhase::Review => {
                    if k == Char('w') {
                        a.modal = Some(Modal::Swap(swap::SwapDialog::open(b)?));
                    } else if k == Enter && a.hit.has_action(Enter) && quote.shortfall(a.snapshot.sol_lamports) == 0 {
                        if !(a.snapshot.balances_known && a.snapshot.listing_quote == Some(*quote)) {
                            *phase = JoinPhase::Failed(tr("The listing or cost changed. Review it again.").to_owned());
                        } else {
                            b.send(EngineCommand::PublishReviewedListing(*quote))?;
                            *phase = JoinPhase::Submitting;
                        }
                    }
                }
                JoinPhase::Submitting => {}
                JoinPhase::Failed(_) => {
                    if k == Enter {
                        let latest = a.snapshot.listing_quote.unwrap_or(*quote);
                        *quote = latest;
                        if !a.snapshot.balances_known || latest.shortfall(a.snapshot.sol_lamports) > 0 {
                            *phase = JoinPhase::Review;
                        } else {
                            b.send(EngineCommand::PublishReviewedListing(latest))?;
                            *phase = JoinPhase::Submitting;
                        }
                    }
                }
                JoinPhase::Confirmed(sig) => match k {
                    Char('o') => {
                        let url = format!("https://orbmarkets.io/tx/{sig}");
                        open_public_url(&url)?;
                        a.show_toast("Opened transaction in Orb Explorer", false);
                    }
                    Char('c') => {
                        let copied = copy_public_text(sig)?;
                        a.show_toast(format!("Signature {copied}"), false);
                    }
                    Enter => a.modal = None,
                    _ => {}
                },
            }
        }
        Modal::Relay(picker) => {
            if let Some(relay_picker::Action::Use(command)) =
                picker.key(k, &a.snapshot.node_id, &a.snapshot.pubkey)
            {
                b.send(command)?;
                a.relay_applying = true;
                a.show_toast(tr("Applying the selected relay…"), false);
            }
        }
        Modal::PolicyList(editor) => {
            if let Some(policy) = editor.key(k, &a.config.sponsorship) {
                if policy != a.config.sponsorship {
                    b.send(EngineCommand::UpdateSponsorship(policy))?;
                    a.show_toast(tr("Applying settings…"), false);
                } else {
                    a.modal = None;
                }
            }
        }
        Modal::Setting(editor) => {
            if let Some(cmd) = editor.key(k, &a.config)? {
                b.send(cmd)?;
                a.modal=None;
                a.show_toast(tr("Applying settings…"),false);
            }
        }
        Modal::Backup { passphrase, confirm, path, active_field, error } => {
            match k {
                Tab | Down => *active_field = (*active_field + 1) % 3,
                BackTab | Up => *active_field = (*active_field + 2) % 3,
                Enter => {
                    let save_path = path.clone();
                    let pass_val = Zeroizing::new(passphrase.as_str().to_string());
                    let matches = passphrase.as_str() == confirm.as_str();
                    let result = (|| {
                        ensure!(!save_path.is_empty() && matches, tr("Check the path and matching passphrases"));
                        Ok::<_, anyhow::Error>(())
                    })();
                    match result {
                        Err(e) => *error = Some(e.to_string()),
                        Ok(()) => {
                            let written = a.save_authorized_backup(Path::new(&save_path), &pass_val);
                            if let Err(e) = written {
                                if let Some(Modal::Backup { error, .. }) = a.modal.as_mut() {
                                    *error = Some(e.to_string());
                                }
                            } else {
                                let address=a.recovery_address().context(tr("Missing backup wallet"))?;
                                if address==a.snapshot.pubkey {
                                    b.send(EngineCommand::SetHasBackup(true))?;
                                } else {
                                    npn_core::wallet_directory::record_backup(&npn_core::data_dir()?,address.parse()?,true)?;
                                }
                                a.modal = None;
                                a.show_toast(tr("Encrypted backup saved"), false);
                            }
                        }
                    }
                }
                _ => edit(match *active_field { 0 => &mut *passphrase, 1 => &mut *confirm, _ => path }, k),
            }
        }
        Modal::ImportWallet { adding, mode, input, passphrase, active_field, error } => {
            match k {
                Tab | F(1..=4) => {
                    let chosen = match k {
                        F(n) => ImportMode::METHODS.get(usize::from(n - 1)).map(|v| v.0),
                        _ => Some(mode.next()),
                    };
                    if let Some(chosen) = chosen.filter(|value| *value != *mode) {
                        *mode = chosen;
                        input.zeroize();
                        passphrase.zeroize();
                        *active_field = 0;
                        *error = None;
                    }
                }
                Down | Up if *mode == ImportMode::BackupFile => *active_field = 1 - *active_field,
                Enter => {
                    let recovered_res = (|| {
                        let recovered = match mode {
                            ImportMode::Mnemonic => OperatorWallet::from_mnemonic(input)?,
                            ImportMode::Base58 => OperatorWallet::from_base58_secret(input)?,
                            ImportMode::BackupFile => OperatorWallet::restore_encrypted_backup_file(Path::new(input.as_str()), passphrase)?,
                            ImportMode::MacKeychain => crate::import_mac_with_auth(&npn_core::NativeOwnerAuthorizer)?,
                        };
                        Ok::<_, anyhow::Error>(recovered)
                    })();
                    match recovered_res {
                        Err(e) => *error = Some(e.to_string()),
                        Ok(recovered) => {
                            if *adding {
                                let root = npn_core::data_dir()?;
                                npn_core::wallet_directory::LocalWallets::read(&root)?.add(&root, &recovered)?;
                                a.modal=Some(Modal::Wallets(wallets::Picker::open(a)?));
                                a.show_toast(tr("Local wallet saved"),false);
                            } else if a.verify_recovery_matches(&recovered) {
                                a.modal = None;
                                a.show_toast(tr("Recovery verified for this operator"), false);
                            } else if let Some(Modal::ImportWallet { error, .. }) = a.modal.as_mut() {
                                *error = Some(tr("Different wallet. The running operator's identity is preserved.").into());
                            }
                        }
                    }
                }
                _ => edit(if *active_field == 1 && matches!(mode, ImportMode::BackupFile) { &mut *passphrase } else { &mut *input }, k),
            }
        }
    }
    Ok(())
}

#[cfg(unix)]
async fn send_daemon_control(control_sock: &Path, command: &str) -> Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::UnixStream::connect(control_sock)
        .await
        .context("Daemon control socket unavailable")?;
    stream.write_all(format!("{command}\n").as_bytes()).await?;
    stream.shutdown().await?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply).await?;
    Ok(reply.trim().to_owned())
}

#[cfg(not(unix))]
async fn send_daemon_control(_control_sock: &Path, _command: &str) -> Result<String> {
    anyhow::bail!("Daemon control socket is only available on Unix hosts");
}

/// Attach the visual Ratatui TUI to an already-running `--daemon` operator via its
/// local snapshot file and owner-only Unix control socket (e.g., over `railway ssh` or Bunny Console).
pub async fn watch(snapshot_path: &Path, control_sock: &Path, config: OperatorConfig) -> Result<()> {
    let raw = std::fs::read(snapshot_path).context("Cannot read live daemon snapshot")?;
    let initial: npn_core::EngineSnapshot =
        serde_json::from_slice(&raw).context("Invalid live daemon snapshot")?;
    enable_raw_mode()?;
    let mut out = io::stdout();
    enter_screen(&mut out, true)?;
    let _screen = Screen;
    let mut terminal_pointer = pointer::TerminalPointer::default();
    let mut term = Terminal::new(CrosstermBackend::new(out))?;
    let mut app = AppState::new(initial, None, config);
    app.show_toast("Attached to running daemon (read/control via container socket)", false);

    let signal_quit = std::sync::Arc::new(AtomicBool::new(false));
    #[cfg(unix)]
    {
        let flag = signal_quit.clone();
        tokio::spawn(async move {
            let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).ok();
            let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).ok();
            tokio::select! {
                _ = async { if let Some(s) = sigint.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {},
                _ = async { if let Some(s) = sigterm.as_mut() { s.recv().await; } else { std::future::pending::<()>().await; } } => {},
            }
            flag.store(true, Ordering::Release);
        });
    }

    let mut last_read = std::time::Instant::now() - Duration::from_secs(1);
    loop {
        if signal_quit.load(Ordering::Acquire) {
            break;
        }
        if last_read.elapsed() >= Duration::from_millis(350) {
            last_read = std::time::Instant::now();
            if let Ok(bytes) = std::fs::read(snapshot_path) {
                if let Ok(snap) = serde_json::from_slice::<npn_core::EngineSnapshot>(&bytes) {
                    if let Some(Modal::Join { phase, .. }) = &mut app.modal {
                        if matches!(phase, app::JoinPhase::Submitting) {
                            if snap.listed_on_chain {
                                *phase = app::JoinPhase::Confirmed("Listed on Solana mainnet".into());
                            } else if let Some(err) = &snap.last_error {
                                *phase = app::JoinPhase::Failed(err.clone());
                            }
                        }
                    }
                    app.update_snapshot(snap);
                }
            }
        }
        app.frame_tick = app.frame_tick.wrapping_add(1);
        term.draw(|frame| ui::render(frame, &mut app))?;
        terminal_pointer.update(app.hit.focus().is_some())?;
        if !event::poll(Duration::from_millis(120))? {
            continue;
        }
        let code = match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => {
                if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
                    break;
                }
                Some(k.code)
            }
            Event::Mouse(m) => match app.hit.track(m) {
                Some(pointer::HitAction::Key(k)) => Some(k),
                Some(pointer::HitAction::Filter(filter)) => {
                    app.activity_filter = filter;
                    app.activity_scroll = 0;
                    app.activity_selected = 0;
                    None
                }
                Some(pointer::HitAction::ActivityRow(idx)) => {
                    app.activity_selected = idx;
                    None
                }
                _ => {
                    if app.modal.is_none() && app.tab == app::Tab::Activity {
                        match m.kind {
                            MouseEventKind::ScrollDown => scroll(&mut app, true),
                            MouseEventKind::ScrollUp => scroll(&mut app, false),
                            _ => {}
                        }
                    }
                    None
                }
            },
            _ => None,
        };
        let Some(k) = code else { continue };
        use KeyCode::*;
        if let Some(modal_ref) = &mut app.modal {
            if matches!(modal_ref, Modal::Join { phase: app::JoinPhase::Submitting, .. }) {
                continue;
            }
            if k == Esc {
                app.modal = None;
                continue;
            }
            match modal_ref {
                Modal::Receive if k == Char('c') => {
                    if let Ok(copied) = copy_public_text(&app.snapshot.pubkey) {
                        app.show_toast(localized!("Wallet address {copied}", copied), false);
                    }
                }
                Modal::Help | Modal::Receive if matches!(k, Enter | Char('?')) => {
                    app.modal = None;
                }
                Modal::Join { quote, phase } => match phase {
                    app::JoinPhase::Review if k == Enter && quote.shortfall(app.snapshot.sol_lamports) == 0 => {
                        *phase = app::JoinPhase::Submitting;
                        match send_daemon_control(control_sock, "join").await {
                            Ok(msg) if msg.starts_with("ok") => {
                                app.show_toast("Publishing listing via running daemon…", false);
                            }
                            Ok(msg) => {
                                *phase = app::JoinPhase::Failed(msg);
                            }
                            Err(e) => {
                                *phase = app::JoinPhase::Failed(e.to_string());
                            }
                        }
                    }
                    app::JoinPhase::Failed(_) if k == Enter => {
                        *phase = app::JoinPhase::Submitting;
                        match send_daemon_control(control_sock, "join").await {
                            Ok(msg) if msg.starts_with("ok") => {}
                            Ok(msg) => *phase = app::JoinPhase::Failed(msg),
                            Err(e) => *phase = app::JoinPhase::Failed(e.to_string()),
                        }
                    }
                    app::JoinPhase::Confirmed(_) if k == Enter => {
                        app.modal = None;
                    }
                    _ => {}
                },
                _ => {}
            }
            continue;
        }
        match k {
            Char('q') => break,
            Char('1'..='4') => {
                if let Char(c) = k {
                    app.tab = app::Tab::ALL[c as usize - '1' as usize];
                }
            }
            Tab | Right => app.tab = app.tab.next(),
            BackTab | Left => app.tab = app.tab.prev(),
            Char('?') => app.modal = Some(Modal::Help),
            Char('d') if matches!(app.tab, app::Tab::Wallet | app::Tab::Overview) => {
                app.modal = Some(Modal::Receive);
            }
            Char('f') => {
                app.activity_filter = app.activity_filter.next();
                app.activity_scroll = 0;
                app.activity_selected = 0;
            }
            Char('j') | Char('k') | Down | Up if app.tab == app::Tab::Activity => {
                scroll(&mut app, matches!(k, Char('j') | Down));
            }
            Char('c') | Char('y') => {
                let (val, label) = if k == Char('c') {
                    (&app.snapshot.pubkey, tr("Address"))
                } else {
                    (&app.snapshot.relay_url, tr("Listing URL"))
                };
                if let Ok(copied) = copy_public_text(val) {
                    app.show_toast(format!("{label} {copied}"), false);
                }
            }
            Char('r') => match send_daemon_control(control_sock, "refresh").await {
                Ok(_) => app.show_toast("Requested balance refresh from daemon", false),
                Err(e) => app.show_toast(e.to_string(), true),
            },
            Char('j') => {
                if app.snapshot.listed_on_chain {
                    app.show_toast(tr("This operator is already listed"), false);
                } else if let Some(quote) = app.snapshot.listing_quote {
                    app.modal = Some(Modal::Join {
                        quote,
                        phase: app::JoinPhase::Review,
                    });
                } else {
                    app.show_toast(tr("Refresh to get the current listing cost."), false);
                }
            }
            _ => {}
        }
    }
    Ok(())
}

const SETUP_CHOICES: &[(&str, &str)] = &[
    ("Create operator wallet", "Create a new address to collect NEIRO and pay network fees."),
    ("Restore backup file", "Open an encrypted .npn-wallet backup with its passphrase."),
    ("Restore recovery phrase", "Restore the operator address from its recovery words."),
    ("Restore private key", "Import a Solana keypair in Base58 format."),
    #[cfg(target_os = "macos")]
    ("Use existing Mac wallet", "Open the NPN Kora wallet previously stored on this Mac."),
    ("Use Privy wallet", "Connect an existing Solana wallet managed by Privy."),
    ("Use Google Cloud KMS", "Paste an Ed25519 key version path. Uses Google Application Default Credentials."),
];

fn render_setup(frame: &mut ratatui::Frame, index: usize, hit: &mut pointer::Pointer) {
    use ratatui::{layout::Rect, text::Line, widgets::{Block, Borders, Paragraph, Wrap}};
    let area = frame.area();
    frame.render_widget(Block::default().style(theme::bg_style()), area);
    let width = area.width.saturating_sub(2).min(62);
    let height = (SETUP_CHOICES.len() as u16 + 9).min(area.height);
    let rect = Rect::new(area.x+(area.width-width)/2,area.y+(area.height-height)/2,width,height);
    let panel = Block::default().style(theme::panel_style()).borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded).border_style(theme::border_style())
        .title(Line::styled(" NPN Kora ",theme::strong()));
    let body = panel.inner(rect);
    frame.render_widget(panel,rect);
    if body.width < 18 || body.height < 6 { return; }
    let row = |i| Rect::new(body.x+1,body.y+i,body.width.saturating_sub(2),1);
    frame.render_widget(Paragraph::new(tr("Choose your operator wallet")).style(theme::strong()),row(0));
    for (i,(label,_)) in SETUP_CHOICES.iter().enumerate() {
        let label=tr(label);
        let y=2+i as u16;
        if y >= body.height-1 {break;}
        let rect=row(y);
        let selected = i == index;
        hit.bind(rect, KeyCode::Char((b'1'+i as u8) as char));
        let style = if hit.hovered(rect) { theme::hover_style() } else if selected { theme::nav_style() } else { theme::muted_style() };
        let cursor = if selected { "›" } else { " " };
        frame.render_widget(Paragraph::new(format!("{cursor} [{}] {label}",i+1)).style(style),rect);
    }
    let hint = row(SETUP_CHOICES.len() as u16+3);
    if hint.y+1 < body.bottom()-1 {
        frame.render_widget(Paragraph::new(tr(SETUP_CHOICES[index].1)).style(theme::muted_style()).wrap(Wrap {trim:true}),Rect::new(hint.x,hint.y,hint.width,2));
    }
    let footer = row(body.height-1);
    frame.render_widget(Paragraph::new(tr("↑ ↓ Choose    Enter Continue    Esc Quit")).style(theme::muted_style()),footer);
}

/// First-run navigation lives in the same terminal renderer as the main UI.
pub fn setup_choice() -> Result<String> {
    enable_raw_mode()?;
    let _screen = Screen;
    enter_screen(&mut io::stdout(), false)?;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let mut index = if cfg!(target_os = "macos") { 4 } else { 0 };
    let mut hit = pointer::Pointer::default();
    let mut cursor = pointer::TerminalPointer::default();
    loop {
        hit.begin_frame(false);
        term.draw(|frame| render_setup(frame,index,&mut hit))?;
        cursor.update(hit.focus().is_some())?;
        match event::read()? {
            Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                KeyCode::Up => index = (index + SETUP_CHOICES.len() - 1) % SETUP_CHOICES.len(),
                KeyCode::Down => index = (index + 1) % SETUP_CHOICES.len(),
                KeyCode::Enter => return Ok((index + 1).to_string()),
                KeyCode::Char(d) if ('1'..='9').contains(&d) && usize::from(d as u8 - b'1') < SETUP_CHOICES.len() => index = usize::from(d as u8 - b'1'),
                KeyCode::Esc | KeyCode::Char('q') => anyhow::bail!(tr("Setup cancelled")),
                _ => {}
            },
            Event::Mouse(mouse) => if let Some(pointer::HitAction::Key(KeyCode::Char(d))) = hit.track(mouse) {
                return Ok(d.to_string());
            },
            _ => {}
        }
    }
}


#[cfg(test)]
mod localized_setup_tests {
    use super::*;
    use crate::language::TEST_LANGUAGE;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn first_run_wallet_choices_fit_in_all_languages() {
        for &locale in &crate::language::ALL[1..] {
            TEST_LANGUAGE.set(Some(locale));
            let title = tr("Choose your operator wallet");
            for (width, height) in [(46,16),(80,24),(120,36)] {
                let mut terminal = Terminal::new(TestBackend::new(width,height)).unwrap();
                let mut hit = pointer::Pointer::default();
                terminal.draw(|frame| render_setup(frame,0,&mut hit)).unwrap();
                // A wide glyph occupies a second, blank cell in TestBackend.
                let text:String=terminal.backend().buffer().content.iter().map(|c|c.symbol().trim()).collect();
                assert!(text.contains(&title.replace(' ',"")),"{locale:?} {title} at {width} {text}");
                for (i,(label,_)) in SETUP_CHOICES.iter().enumerate() {
                    assert!(text.contains(&tr(label).replace(' ',"")),"{} at {width}",tr(label));
                    assert!(hit.has_action(KeyCode::Char((b'1'+i as u8) as char)));
                }
            }
        }
        TEST_LANGUAGE.set(None);
    }
}
