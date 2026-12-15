use crate::language::tr;
use super::{
    app::AppState,
    pointer::{HitAction, Pointer},
    theme, ui,
};
use anyhow::{ensure, Context, Result};
use crossterm::event::KeyCode;
use npn_core::{data_dir, privy_store, wallet_directory::LocalWallets, OperatorWallet};
use ratatui::{
    layout::Rect,
    widgets::{Paragraph, Wrap},
    Frame,
};
use solana_sdk::{pubkey::Pubkey, signature::Keypair};
use std::{path::PathBuf, sync::Arc};
use tokio::task::JoinHandle;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Provider {
    Local,
    Portable,
    Privy,
    Cloud,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Row {
    address: Pubkey,
    provider: Provider,
}

impl Row {
    fn label(self) -> &'static str {
        match self.provider {
            Provider::Local => "Local",
            Provider::Privy => "Privy",
            Provider::Cloud => "Google KMS",
            Provider::Portable => tr("Wallet file"),
        }
    }
}

pub struct Picker {
    rows: Vec<Row>,
    active: Row,
    pub index: usize,
    review: bool,
    portable: Option<PathBuf>,
    status: String,
    switching: Option<JoinHandle<Result<Pubkey>>>,
    pub restart: bool,
}

impl Drop for Picker {
    fn drop(&mut self) {
        if let Some(task) = self.switching.take() {
            task.abort();
        }
    }
}

impl Picker {
    pub fn open(app: &AppState) -> Result<Self> {
        let root = data_dir()?;
        let portable = app.portable_file.clone();
        let mut rows = Vec::new();
        if let Some(path) = &portable {
            if path.try_exists()? {
                let b: npn_core::EncryptedWalletBackup =
                    serde_json::from_slice(&std::fs::read(path)?)?;
                rows.push(Row {
                    address: b.pubkey.parse()?,
                    provider: Provider::Portable,
                });
            }
        } else {
            for address in LocalWallets::read(&root)?.addresses(&root)? {
                rows.push(Row {
                    address,
                    provider: Provider::Local,
                });
            }
        }
        if let Some(saved) = privy_store::saved(&root)? {
            rows.push(Row {
                address: saved.address,
                provider: Provider::Privy,
            });
        }
        if let Some(saved) = privy_store::saved_gcp(&root)? { rows.push(Row { address: saved.address, provider: Provider::Cloud }); }
        let active = Row {
            address: app.snapshot.pubkey.parse()?,
            provider: if app.snapshot.gcp_wallet { Provider::Cloud } else if app.snapshot.privy_wallet {
                Provider::Privy
            } else if portable.is_some() {
                Provider::Portable
            } else {
                Provider::Local
            },
        };
        ensure!(
            rows.contains(&active),
            tr("Active wallet missing from its storage directory")
        );
        let index = rows.iter().position(|v| *v == active).unwrap_or_default();
        Ok(Self {
            rows,
            active,
            index,
            review: false,
            portable,
            status: String::new(),
            switching: None,
            restart: false,
        })
    }

    pub fn focus(&mut self, index: usize) {
        if index < self.rows.len() && self.switching.is_none() {
            self.review = false;
            self.index = index;
            self.status.clear();
        }
    }

    pub fn local_recovery(&self) -> Result<(super::app::RecoveryWallet, bool)> {
        let row = self.rows[self.index];
        ensure!(
            matches!(row.provider,Provider::Local | Provider::Portable),
            tr("This remote key stays with its provider")
        );
        let root = data_dir()?;
        let wallet = if row.provider == Provider::Portable {
            super::read_portable_wallet(self.portable.as_deref().context(tr("Missing wallet file"))?)?
        } else {
            LocalWallets::read(&root)?.open(&root, row.address)?
        };
        ensure!(wallet.pubkey() == row.address, tr("Wallet address mismatch"));
        let backed_up = npn_core::wallet_directory::backup_status(&root, row.address, false)?;
        Ok((
            super::app::RecoveryWallet::for_address(&wallet, self.portable.clone()),
            backed_up,
        ))
    }

    pub fn focus_is_active_local(&self) -> bool {
        self.rows[self.index] == self.active && matches!(self.active.provider,Provider::Local | Provider::Portable)
    }

    pub fn can_close(&self) -> bool {
        self.switching.is_none()
    }

    pub fn create(&mut self) -> Result<()> {
        ensure!(
            self.portable.is_none(),
            tr("This session uses an explicit wallet file")
        );
        let wallet = OperatorWallet::generate_new()?;
        let root = data_dir()?;
        LocalWallets::read(&root)?.add(&root, &wallet)?;
        self.rows.push(Row {
            address: wallet.pubkey(),
            provider: Provider::Local,
        });
        self.focus(self.rows.len() - 1);
        self.status = tr("Created in the OS credential store. Choose Use wallet to switch.").into();
        Ok(())
    }

    pub fn navigate(&mut self, key: KeyCode, node_key: Option<Arc<Keypair>>) -> Result<()> {
        if self.switching.is_some() {
            return Ok(());
        }
        match key {
            KeyCode::Up | KeyCode::BackTab => {
                self.focus((self.index + self.rows.len() - 1) % self.rows.len())
            }
            KeyCode::Down | KeyCode::Tab => self.focus((self.index + 1) % self.rows.len()),
            KeyCode::Char('n') => self.create()?,
            KeyCode::Enter => {
                let row = self.rows[self.index];
                if row == self.active {
                    self.status = tr("Already the active signer.").into();
                } else if !self.review {
                    self.review = true;
                    self.status.clear();
                } else {
                    let root = data_dir()?;
                    match row.provider {
                        Provider::Local => {
                            LocalWallets::read(&root)?.select(&root, row.address)?;
                            privy_store::use_local(&root)?;
                            self.restart = true;
                        }
                        Provider::Portable => {
                            let wallet = super::read_portable_wallet(
                                self.portable.as_deref().context(tr("Missing wallet file"))?,
                            )?;
                            ensure!(
                                wallet.pubkey() == row.address,
                                tr("Wallet file address changed")
                            );
                            privy_store::use_local(&root)?;
                            self.restart = true;
                        }
                        Provider::Cloud => {
                            self.switching = Some(tokio::spawn(async move {
                                privy_store::verify_gcp(&root).await
                            }));
                            self.status = tr("Verifying Google Cloud KMS…").into();
                        }
                        Provider::Privy => {
                            self.switching = Some(tokio::spawn(async move {
                                privy_store::verify_saved_with_node(&root, node_key.as_deref()).await
                            }));
                            self.status = tr("Connecting to Privy…").into();
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    pub async fn poll(&mut self) {
        if self.switching.as_ref().is_some_and(JoinHandle::is_finished) {
            if let Some(task) = self.switching.take() {
                match task.await {
                    Ok(Ok(address)) => match data_dir()
                        .and_then(|root| if self.rows[self.index].provider==Provider::Cloud { privy_store::select_gcp(&root,address) } else { privy_store::select_verified(&root, address) })
                    {
                        Ok(()) => self.restart = true,
                        Err(e) => {
                            self.review = false;
                            self.status = e.to_string();
                        }
                    },
                    _ => {
                        self.review = false;
                        self.status=tr("Could not open the saved remote signer. Check its credentials and connection.").into();
                    }
                }
            }
        }
    }

    pub fn draw(&self, frame: &mut Frame, area: Rect, hit: &mut Pointer) {
        let width = area.width.min(72);
        let height = area.height.min(15 + self.rows.len().min(7) as u16);
        let rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let inner = ui::dialog(frame, rect, tr("Manage wallets"));
        if inner.height < 12 || inner.width < 36 {
            frame.render_widget(
                Paragraph::new(tr("Enlarge the terminal to manage wallets.")),
                inner,
            );
            return;
        }
        let line = |offset: u16| Rect::new(inner.x, inner.y + offset, inner.width, 1);
        let visible = usize::from(inner.height.saturating_sub(11)).max(1);
        let start = (self.index + 1).saturating_sub(visible);
        for (i, row) in self.rows.iter().enumerate().skip(start).take(visible) {
            let at = line((i - start) as u16);
            let addr = row.address.to_string();
            let text = format!(
                "{} {:<11} {}…{}  {}",
                if i == self.index { "›" } else { " " },
                row.label(),
                &addr[..7],
                &addr[addr.len() - 5..],
                if *row == self.active { tr("Active") } else { "" }
            );
            ui::action(
                frame,
                at,
                hit,
                HitAction::WalletRow(i),
                &text,
                i == self.index,
            );
        }
        let y = inner.height - 10;
        frame.render_widget(
            Paragraph::new(self.rows[self.index].address.to_string())
                .wrap(Wrap { trim: false })
                .style(theme::strong()),
            Rect {
                height: 2,
                ..line(y)
            },
        );
        let info = if self.review && self.switching.is_none() {
            tr("Switch signer and restart? Each wallet keeps its funds and listings.")
        } else {
            self.status.as_str()
        };
        frame.render_widget(
            Paragraph::new(info)
                .wrap(Wrap { trim: true })
                .style(theme::muted_style()),
            Rect {
                height: 2,
                ..line(y + 2)
            },
        );
        if self.portable.is_none() {
            ui::action(
                frame,
                line(y + 4),
                hit,
                KeyCode::Char('n').into(),
                tr("[n] Create local wallet"),
                false,
            );
            ui::action(
                frame,
                line(y + 5),
                hit,
                KeyCode::Char('i').into(),
                tr("[i] Import local wallet"),
                false,
            );
        }
        ui::action(
            frame,
            line(y + 6),
            hit,
            KeyCode::Char('p').into(),
            tr("[p] Privy connection"),
            false,
        );
        ui::action(frame,line(y+7),hit,KeyCode::Char('g').into(),"[g] Google Cloud KMS",false);
        if matches!(self.rows[self.index].provider,Provider::Local | Provider::Portable) {
            ui::action(
                frame,
                line(y + 8),
                hit,
                KeyCode::Char('v').into(),
                tr("[v] Recovery and export"),
                false,
            );
        }
        let footer = line(y + 9);
        let close = Rect {
            width: 12,
            ..footer
        };
        ui::action(frame, close, hit, KeyCode::Esc.into(), tr("[Esc] Close"), false);
        if self.rows[self.index] != self.active {
            let submit = Rect {
                x: close.right(),
                width: footer.width - close.width,
                ..footer
            };
            ui::action(
                frame,
                submit,
                hit,
                KeyCode::Enter.into(),
                if self.review {
                    tr("[Enter] Confirm switch")
                } else {
                    tr("[Enter] Use wallet")
                },
                true,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn saved_wallets_can_be_selected_by_mouse_and_reviewed_before_switch() {
        let local = Row {
            address: Pubkey::new_unique(),
            provider: Provider::Local,
        };
        let privy = Row {
            address: Pubkey::new_unique(),
            provider: Provider::Privy,
        };
        let mut picker = Picker {
            rows: vec![privy, local],
            active: privy,
            index: 0,
            review: false,
            portable: None,
            status: String::new(),
            switching: None,
            restart: false,
        };
        picker.focus(1);
        picker.navigate(KeyCode::Enter, None).unwrap();
        assert!(picker.review && !picker.restart);
        for (width, height) in [(80, 24), (42, 17)] {
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            let mut pointer = Pointer::default();
            term.draw(|f| picker.draw(f, f.area(), &mut pointer))
                .unwrap();
            let screen = term
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            for label in [
                "Manage wallets",
                "Create local wallet",
                "Import local wallet",
                "Recovery and export",
                "Google Cloud KMS",
                "Confirm switch",
            ] {
                assert!(screen.contains(label), "Missing {label} at {width} columns");
            }
            assert!(pointer.has_action(HitAction::WalletRow(1)));
        }
        picker.navigate(KeyCode::Up, None).unwrap();
        assert!(!picker.review && !picker.restart);
    }
}
