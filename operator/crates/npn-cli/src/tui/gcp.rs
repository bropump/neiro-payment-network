use crate::language::tr;
use super::{pointer::Pointer, theme, ui};
use anyhow::Result;
use crossterm::event::KeyCode;
use npn_core::{data_dir, gcp, privy_store};
use ratatui::{
    layout::Rect,
    widgets::{Paragraph, Wrap},
    Frame,
};
use solana_sdk::pubkey::Pubkey;
use tokio::task::JoinHandle;

#[derive(Default)]
pub struct Dialog {
    fields: [String; 5],
    focus: usize,
    help: bool,
    saved: Option<Pubkey>,
    verified: Option<Pubkey>,
    busy: Option<JoinHandle<Result<Pubkey>>>,
    error: String,
    confirm_forget: bool,
    review_visible: std::cell::Cell<bool>,
    pub restart: bool,
}

impl Drop for Dialog {
    fn drop(&mut self) {
        if let Some(task) = self.busy.take() {
            task.abort();
        }
    }
}

impl Dialog {
    pub fn open() -> Result<Self> {
        let saved = privy_store::saved_gcp(&data_dir()?)?;
        let mut dialog = Self::default();
        if let Some(wallet) = saved {
            dialog.paste(&wallet.key_version.unwrap_or_default());
            dialog.saved = Some(wallet.address);
        }
        Ok(dialog)
    }

    pub fn focus(&mut self, field: usize) {
        if self.saved.is_none() && self.busy.is_none() && field < 5 {
            self.focus = field;
            self.help = false;
        }
    }

    fn invalidate(&mut self) {
        self.verified = None;
        self.review_visible.set(false);
        self.help = false;
        self.error.clear();
    }

    fn name(&self) -> Result<String> {
        gcp::resource_name(&self.fields.join("/"))
    }

    pub fn paste(&mut self, value: &str) {
        if self.saved.is_some() || self.busy.is_some() {
            return;
        }
        self.invalidate();
        let value = value.trim();
        if value.contains('/') {
            if let Ok(name) = gcp::resource_name(value) {
                let segments: Vec<_> = name.split('/').collect();
                self.fields = std::array::from_fn(|i| segments[2 * i + 1].to_owned());
                self.focus = 4;
            } else {
                self.fields = Default::default();
                self.focus = 0;
                self.error =
                    tr("Copy the Google key version name, including the version number.").into();
            }
        } else if !value.is_empty()
            && value.len() <= 128
            && value
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            self.fields[self.focus] = value.to_owned();
        } else {
            self.fields[self.focus].clear();
            self.error = tr("Enter a public key ID only. Never paste credentials.").into();
        }
    }

    pub fn key(&mut self, key: KeyCode) -> Result<()> {
        if self.busy.is_some() {
            return Ok(());
        }
        if self.saved.is_some() {
            if key == KeyCode::Char('d') {
                self.confirm_forget = true;
            }
            if self.confirm_forget && key == KeyCode::Enter && self.review_visible.replace(false) {
                privy_store::forget_gcp(&data_dir()?)?;
                self.restart = true;
            }
            return Ok(());
        }
        match key {
            KeyCode::F(2) => {
                self.help = !self.help;
                self.review_visible.set(false);
            }
            KeyCode::Tab | KeyCode::Down => self.focus((self.focus + 1) % 5),
            KeyCode::BackTab | KeyCode::Up => self.focus((self.focus + 4) % 5),
            KeyCode::Enter if self.help => self.help = false,
            KeyCode::Enter => {
                if let Some(address) = self.verified {
                    if !self.review_visible.replace(false) {
                        return Ok(());
                    }
                    privy_store::activate_gcp(&data_dir()?, address, &self.name()?)?;
                    self.restart = true;
                } else if let Some(i) = self.fields.iter().position(String::is_empty) {
                    self.focus(i);
                    self.error =
                        tr("Complete the selected field, or paste the entire key version name.").into();
                } else if let Ok(name) = self.name() {
                    self.error.clear();
                    self.busy = Some(tokio::spawn(async move { gcp::verify(&name).await }));
                } else {
                    self.focus(4);
                    self.error = tr("Check the key details. Version must be a positive number.").into();
                }
            }
            KeyCode::Backspace => {
                self.invalidate();
                self.fields[self.focus].pop();
            }
            KeyCode::Delete => {
                self.invalidate();
                self.fields[self.focus].clear();
            }
            KeyCode::Char(c)
                if self.fields[self.focus].len() < 128
                    && (c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) =>
            {
                self.invalidate();
                self.fields[self.focus].push(c);
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn poll(&mut self) {
        if !self.busy.as_ref().is_some_and(JoinHandle::is_finished) {
            return;
        }
        if let Some(job) = self.busy.take() {
            match job.await {
                Ok(Ok(addr)) => {
                    self.verified = Some(addr);
                    self.review_visible.set(false);
                }
                Ok(Err(err)) => self.error = err.to_string(),
                Err(_) => self.error = tr("Verification interrupted. Try again.").to_string(),
            }
        }
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, hit: &mut Pointer) {
        self.review_visible.set(false);
        let width = area.width.min(72);
        let height = area.height.min(19);
        let panel = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let body = ui::dialog(frame, panel, "Google Cloud KMS");
        if body.width < 36 || body.height < 12 {
            frame.render_widget(Paragraph::new(tr("Enlarge the terminal or press Esc.")), body);
            return;
        }
        let line = |y, h| Rect::new(body.x, body.y + y, body.width, h);
        let reviewing = self.verified.is_some() || self.confirm_forget;
        let editing = self.saved.is_none() && self.busy.is_none();
        let hint = if self.saved.is_some() {
            tr("Saved Google Cloud key")
        } else if reviewing {
            tr("Review your Google Cloud key")
        } else {
            tr("Paste the key version name or fill in the fields")
        };
        frame.render_widget(
            Paragraph::new(hint)
                .wrap(Wrap { trim: true })
                .style(theme::strong()),
            line(0, 2),
        );
        for (i, label) in [tr("Project"), tr("Location"), tr("Key ring"), tr("Key"), tr("Version")]
            .iter()
            .enumerate()
        {
            let row = line(i as u16 + 2, 1);
            let focused = editing && self.focus == i;
            let value = &self.fields[i];
            let room = usize::from(body.width) - 15;
            let shown = if value.is_empty() {
                "—".into()
            } else if value.len() > room {
                format!("…{}", &value[value.len() - room + 1..])
            } else {
                value.clone()
            };
            let text = format!("{} {label:<10} {shown}", if focused { "›" } else { " " });
            frame.render_widget(
                Paragraph::new(text).style(if focused {
                    theme::accent_bold()
                } else {
                    theme::strong()
                }),
                row,
            );
            if editing {
                hit.bind(row, super::pointer::HitAction::FormField(i));
            }
        }
        let (message, action, key) = if self.help {
            (tr("Use Google Application Default Credentials. On a PC run gcloud auth application-default login. On a server use its attached identity.").to_owned(),tr("[Enter] Back"),KeyCode::Enter)
        } else if let Some(addr) = self.saved {
            if self.confirm_forget {
                (
                    localized!("{addr}\nForget this connection? Google keeps the key.", addr),
                    tr("[Enter] Forget"),
                    KeyCode::Enter,
                )
            } else {
                (
                    localized!("{addr}\nSwitch wallets in Manage wallets.", addr),
                    tr("[d] Forget connection"),
                    KeyCode::Char('d'),
                )
            }
        } else if let Some(addr) = self.verified {
            (
                localized!("{addr}\nVerified. Switch signer and restart?", addr),
                tr("[Enter] Use wallet"),
                KeyCode::Enter,
            )
        } else if self.busy.is_some() {
            (
                tr("Verifying an off-chain signature…").into(),
                "",
                KeyCode::Null,
            )
        } else {
            (
                tr("Use an Ed25519 signing key. Verification spends no SOL.").into(),
                if self.fields.iter().any(String::is_empty) {
                    tr("[Enter] Next")
                } else {
                    tr("[Enter] Verify")
                },
                KeyCode::Enter,
            )
        };
        let ok = self.error.is_empty() || self.help;
        let message = if ok {
            message.as_str()
        } else {
            self.error.as_str()
        };
        frame.render_widget(
            Paragraph::new(message)
                .wrap(Wrap { trim: true })
                .style(if ok {
                    theme::strong()
                } else {
                    theme::rose_bold()
                }),
            line(7, body.height - 8),
        );
        self.review_visible
            .set(ok && reviewing && !self.help && body.height >= 12);
        let mut footer = line(body.height - 1, 1);
        let close = Rect {
            width: 12,
            ..footer
        };
        ui::action(frame, close, hit, KeyCode::Esc.into(), tr("[Esc] Close"), false);
        if editing && !reviewing && !self.help {
            let help = Rect::new(footer.x + 12, footer.y, 12, 1);
            ui::action(frame, help, hit, KeyCode::F(2).into(), tr("[F2] Help"), false);
            footer.x += 12;
            footer.width -= 12;
        }
        if !action.is_empty() {
            footer.x += 12;
            footer.width -= 12;
            ui::action(frame, footer, hit, key.into(), action, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn paste_resets_review_and_never_uses_an_old_key_after_a_bad_paste() {
        let mut dialog = Dialog::default();
        dialog.paste("project/global/keys/sol/3");
        assert_eq!(
            dialog.name().unwrap(),
            "projects/project/locations/global/keyRings/keys/cryptoKeys/sol/cryptoKeyVersions/3"
        );
        dialog.verified = Some(Pubkey::new_unique());
        dialog.review_visible.set(true);
        dialog.paste("https://untrusted.invalid/key");
        assert!(
            dialog.name().is_err() && dialog.verified.is_none() && !dialog.review_visible.get()
        );
    }

    #[test]
    fn cloud_signer_changes_require_a_visible_review_even_after_resize() {
        let address = Pubkey::new_unique();
        let mut dialog = Dialog::default();
        dialog.verified = Some(address);
        let mut hit = Pointer::default();
        for forget in [false, true] {
            if forget {
                dialog.verified = None;
                dialog.saved = Some(address);
                dialog.confirm_forget = true;
            }
            for (width, height, visible) in [(46, 16, true), (32, 10, false)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                terminal
                    .draw(|frame| dialog.render(frame, frame.area(), &mut hit))
                    .unwrap();
                assert_eq!(dialog.review_visible.get(), visible);
                if visible {
                    let screen = terminal
                        .backend()
                        .buffer()
                        .content
                        .iter()
                        .map(|cell| cell.symbol())
                        .collect::<String>();
                    assert!(screen.contains(if forget {
                        "[Enter] Forget"
                    } else {
                        "[Enter] Use wallet"
                    }));
                    assert!(screen.contains(&address.to_string()[..10]));
                } else {
                    dialog.key(KeyCode::Enter).unwrap();
                    assert!(!dialog.restart);
                }
            }
        }
    }
}
