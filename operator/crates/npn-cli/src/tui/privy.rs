use crate::language::tr;
use super::{pointer::Pointer, theme, ui};
use crossterm::event::KeyCode;
use npn_core::privy_store::{self, Credentials, Source};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    widgets::{Paragraph, Wrap},
    Frame,
};
use solana_sdk::pubkey::Pubkey;
use tokio::task::JoinHandle;
use zeroize::Zeroizing;

const LABELS: [&str; 4] = [
    "App ID",
    "App secret",
    "Privy Wallet ID",
    "Auth key (optional)",
];

#[derive(Default)]
pub struct Dialog {
    fields: [Zeroizing<String>; 4],
    selected: usize,
    verified: Option<Credentials>,
    active: Option<Pubkey>,
    confirm_disconnect: bool,
    pub restart: bool,
    storage_error: Option<String>,
    task: Option<JoinHandle<anyhow::Result<Pubkey>>>,
    result: Option<Result<Pubkey, String>>,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

impl Dialog {
    pub fn open() -> anyhow::Result<Self> {
        let mut dialog = Self::default();
        dialog.active = privy_store::saved(&npn_core::data_dir()?)?.map(|s| s.address);
        Ok(dialog)
    }

    fn editable(&self) -> bool {
        self.active.is_none() && self.task.is_none() && !matches!(self.result, Some(Ok(_)))
    }

    pub fn focus(&mut self, field: usize) {
        if self.editable() && field < LABELS.len() {
            self.selected = field;
        }
    }

    pub fn paste(&mut self, value: &str) {
        if !self.editable() {
            return;
        }
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        if !value.bytes().all(|c| c.is_ascii_graphic()) || value.len() > 8192 {
            self.result = Some(Err(
                tr("Enter a single credential of up to 8192 characters.").into()
            ));
            return;
        }
        self.fields[self.selected] = Zeroizing::new(value.to_owned());
        self.result = None;
    }

    fn ready(&self) -> bool {
        self.fields[..3].iter().all(|f| !f.is_empty())
    }

    pub fn key(&mut self, key: KeyCode, node_key: Option<&solana_sdk::signature::Keypair>) {
        if self.active.is_some() {
            if key == KeyCode::Char('d') {
                self.confirm_disconnect = true;
            }
            if self.confirm_disconnect && key == KeyCode::Enter {
                match npn_core::data_dir().and_then(|root| privy_store::disconnect(&root)) {
                    Ok(()) => self.restart = true,
                    Err(e) => self.storage_error = Some(e.to_string()),
                }
            }
            return;
        }
        if let (KeyCode::Enter, Some(Ok(address)), Some(verified)) =
            (key, &self.result, &self.verified)
        {
            let in_container = std::env::var_os("NPN_CONTAINER").as_deref()
                == Some(std::ffi::OsStr::new("1"));
            let saved = npn_core::data_dir().and_then(|root| {
                if in_container {
                    let node = node_key
                        .ok_or_else(|| anyhow::anyhow!("Installation key is not unlocked"))?;
                    privy_store::activate_encrypted(&root, *address, node, verified)
                } else {
                    match privy_store::activate(&root, *address, Source::Keyring, verified) {
                        Ok(()) => Ok(()),
                        Err(e) => {
                            if let Some(node) = node_key {
                                let _ = privy_store::disconnect(&root);
                                privy_store::activate_encrypted(&root, *address, node, verified)
                            } else {
                                Err(e)
                            }
                        }
                    }
                }
            });
            match saved {
                Ok(()) => {
                    self.verified = None;
                    self.restart = true;
                }
                Err(e) => self.storage_error = Some(e.to_string()),
            }
            return;
        }
        if !self.editable() {
            return;
        }
        match key {
            KeyCode::Tab | KeyCode::Down => self.focus((self.selected + 1) % LABELS.len()),
            KeyCode::BackTab | KeyCode::Up => {
                self.focus((self.selected + LABELS.len() - 1) % LABELS.len())
            }
            KeyCode::Backspace => {
                self.fields[self.selected].pop();
                self.result = None;
            }
            KeyCode::Delete => {
                self.fields[self.selected] = Default::default();
                self.result = None;
            }
            KeyCode::Char(c) if c.is_ascii_graphic() => {
                if self.fields[self.selected].len() < 8192 {
                    self.fields[self.selected].push(c);
                    self.result = None;
                } else {
                    self.result = Some(Err(
                        tr("Each credential can contain up to 8192 characters.").into()
                    ));
                }
            }
            KeyCode::Enter if self.ready() => {
                let [app_id, secret, wallet_id, auth_key] =
                    self.fields.each_ref().map(|f| f.as_str().to_owned());
                self.result = None;
                self.task = Some(tokio::spawn(npn_core::privy::verify_signer(
                    app_id, secret, wallet_id, auth_key,
                )));
            }
            KeyCode::Enter => {
                self.selected = self.fields[..3]
                    .iter()
                    .position(|f| f.is_empty())
                    .unwrap_or(0);
            }
            _ => {}
        }
    }

    pub async fn poll(&mut self) {
        if !self.task.as_ref().is_some_and(|job| job.is_finished()) {
            return;
        }
        if let Some(job) = self.task.take() {
            let result = match job.await {
                Ok(result) => result.map_err(|e| e.to_string()),
                Err(_) => Err(tr("The test was interrupted. Try again.").into()),
            };
            if result.is_ok() {
                let [app_id, app_secret, wallet_id, auth_key] =
                    std::mem::take(&mut self.fields).map(|mut f| std::mem::take(&mut *f));
                self.verified = Some(Credentials {
                    app_id,
                    app_secret,
                    wallet_id,
                    auth_key,
                });
            }
            self.result = Some(result);
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, hit: &mut Pointer) {
        let width = area.width.saturating_sub(2).min(64);
        if width < 24 || area.height < 9 {
            let inner = ui::dialog(frame, area, tr("Privy wallet"));
            frame.render_widget(Paragraph::new(tr("Enlarge the terminal or press Esc.")), inner);
            return;
        }
        let in_container = std::env::var_os("NPN_CONTAINER").as_deref()
            == Some(std::ffi::OsStr::new("1"));
        let editable = self.editable();
        let message = if let Some(error) = &self.storage_error {
            error.clone()
        } else if let Some(address) = self.active {
            if self.confirm_disconnect {
                localized!("Forget credentials for {address}? You will need to reconnect to use Privy again.", address)
            } else {
                localized!("Saved Privy wallet\n{address}\nPrivy signs operator payments, swaps and withdrawals.", address)
            }
        } else {
            match &self.result {
            Some(Ok(address)) if in_container => format!("Signature verified\n{address}\nUse wallet saves encrypted credentials (AES-256-GCM) and restarts NPN with this address."),
            Some(Ok(address)) => localized!("Signature verified\n{address}\nUse wallet saves credentials in the OS credential store and restarts NPN with this address.", address),
            Some(Err(error)) => error.clone(),
            None if self.task.is_some() => tr("Contacting Privy and checking the signature…").into(),
            None if self.selected == 1 => tr("Paste a full-access App Secret from this Privy app. Pasting replaces this field.").into(),
            None if self.selected == 2 => tr("In your Privy dashboard, open Wallets, select your Solana wallet and copy Wallet ID.").into(),
            None => tr("Use your own Privy app. Verify the wallet, then choose whether to save it as your operator signer.").into(),
        }
        };
        let body_width = width.saturating_sub(4);
        let lines: u16 = message
            .lines()
            .flat_map(|line| ui::wrap_lines(line, body_width))
            .map(|line| (line.chars().count() as u16).div_ceil(body_width))
            .sum();
        let msg = Paragraph::new(message)
            .wrap(Wrap { trim: true })
            .style(if self.storage_error.is_some() {
                theme::rose_bold()
            } else {
                match self.result {
                    Some(Ok(_)) => theme::accent_bold(),
                    Some(Err(_)) => theme::rose_bold(),
                    _ => theme::muted_style(),
                }
            });
        let form_height = if editable { 5 } else { 0 };
        let height = (lines + form_height + 4).min(area.height);
        let rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let inner = ui::dialog(frame, rect, tr("Privy wallet")).inner(ratatui::layout::Margin {
            horizontal: 1,
            vertical: 0,
        });
        let [status, form, _, footer] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(form_height),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(msg, status);
        if editable {
            for (i, label) in LABELS.iter().enumerate() {
                let label = tr(label);
                let row =
                    Rect::new(form.x, form.y + 1 + i as u16, form.width, 1).intersection(form);
                let value = if matches!(i, 1 | 3) && !self.fields[i].is_empty() {
                    "••••••••"
                } else {
                    self.fields[i].as_str()
                };
                let label = format!("{label:<19}");
                ui::input_field(frame, row, hit, i, self.selected, &label, value);
            }
        }
        let [close, gap, submit] = Layout::horizontal([
            Constraint::Length(12),
            Constraint::Fill(1),
            Constraint::Length(19),
        ])
        .areas(footer);
        ui::action(frame, close, hit, KeyCode::Esc.into(), tr("[Esc] Close"), false);
        if self.active.is_some() {
            if self.confirm_disconnect {
                ui::action(
                    frame,
                    submit,
                    hit,
                    KeyCode::Enter.into(),
                    tr("[Enter] Confirm"),
                    true,
                );
            } else {
                ui::action(
                    frame,
                    submit,
                    hit,
                    KeyCode::Char('d').into(),
                    tr("[d] Forget Privy"),
                    false,
                );
            }
        } else if self.verified.is_some() {
            ui::action(
                frame,
                submit,
                hit,
                KeyCode::Enter.into(),
                tr("[Enter] Use wallet"),
                true,
            );
        }
        if editable {
            if gap.width >= 11 {
                frame.render_widget(
                    Paragraph::new(tr("Tab · next"))
                        .centered()
                        .style(theme::muted_style()),
                    gap,
                );
            }
            if self.ready() {
                ui::action(
                    frame,
                    submit,
                    hit,
                    KeyCode::Enter.into(),
                    tr("[Enter] Verify"),
                    true,
                );
            } else {
                frame.render_widget(
                    Paragraph::new(tr("Verify"))
                        .centered()
                        .style(theme::muted_style()),
                    submit,
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn screen(dialog: &Dialog, w: u16, h: u16) -> (String, Pointer) {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut hit = Pointer::default();
        term.draw(|f| dialog.render(f, f.area(), &mut hit)).unwrap();
        let out = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        (out, hit)
    }

    #[test]
    fn pasting_a_credential_replaces_the_old_value_on_retry() {
        let mut d = Dialog::default();
        d.focus(1);
        d.key(KeyCode::Char('x'), None);
        d.key(KeyCode::Char('y'), None);
        assert_eq!(d.fields[1].as_str(), "xy");
        d.result = Some(Err("Wallet lookup failed (HTTP 401).".into()));
        d.paste("   corrected-secret\n");
        assert_eq!(d.fields[1].as_str(), "corrected-secret");
        assert!(d.result.is_none());
        d.paste(" ");
        d.paste("invalid\ncredential");
        assert_eq!(d.fields[1].as_str(), "corrected-secret");
        let (display, _) = screen(&d, 46, 16);
        assert!(!display.contains("corrected-secret"));
    }

    #[test]
    fn form_requires_credentials_and_masks_secrets_at_supported_sizes() {
        for (w, h) in [(46, 16), (80, 24), (125, 34)] {
            let mut d = Dialog::default();
            assert!(!screen(&d, w, h).1.has_action(KeyCode::Enter));
            for (i, value) in [
                "app-fixture",
                "secret-do-not-display",
                "wallet-fixture",
                "auth-do-not-display",
            ]
            .iter()
            .enumerate()
            {
                d.focus(i);
                d.paste(value);
            }
            let (out, hit) = screen(&d, w, h);
            assert!(
                out.contains("Verify")
                    && out.contains("app-fixture")
                    && out.contains("wallet-fixture")
            );
            assert!(!out.contains("secret-do-not-display") && !out.contains("auth-do-not-display"));
            assert!(hit.has_action(KeyCode::Enter));
            d.focus(1);
            d.key(KeyCode::Delete, None);
            assert!(!d.ready());
            d.paste("multi\nline");
            assert!(!d.ready());
        }
    }

    #[tokio::test]
    async fn successful_result_displays_verified_address_and_clears_the_form() {
        let mut d = Dialog::default();
        d.focus(1);
        d.paste("dummy-credential");
        let address = Pubkey::new_unique();
        d.task = Some(tokio::spawn(async move { Ok(address) }));
        while d.task.is_some() {
            tokio::task::yield_now().await;
            d.poll().await;
        }
        let (out, hit) = screen(&d, 80, 24);
        assert!(out.contains("Signature verified") && out.contains(&address.to_string()));
        assert!(hit.has_action(KeyCode::Enter) && d.fields.iter().all(|f| f.is_empty()));
        assert!(d.verified.is_some());
    }
}
