use crate::language::tr;
use super::{
    pointer::{HitAction, Pointer},
    theme, ui,
};
use anyhow::{ensure, Result};
use crossterm::event::KeyCode;
use npn_core::{
    swap::SwapStatus,
    withdrawal::{Asset, WithdrawalReceipt, WithdrawalReview},
    EngineHandle, EngineSnapshot, OwnerAuthorizer,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::{Paragraph, Wrap},
    Frame,
};
use std::cell::Cell;
use tokio::sync::mpsc;

enum Update {
    Review(WithdrawalReview),
    Receipt(WithdrawalReceipt),
    Error(String),
}

pub struct WithdrawalDialog {
    asset: Asset,
    to: String,
    amount: String,
    max: bool,
    field: usize,
    review: Option<WithdrawalReview>,
    receipt: Option<WithdrawalReceipt>,
    busy: Option<&'static str>,
    notice: String,
    inbox: Option<mpsc::UnboundedReceiver<Update>>,
    review_visible: Cell<bool>,
}
impl WithdrawalDialog {
    pub fn open(engine: &EngineHandle) -> Result<Self> {
        let receipt = engine.withdrawal.last_receipt()?;
        let mut d = Self::from_receipt(receipt);
        if d.pending() {
            d.watch(engine);
        }
        Ok(d)
    }
    pub(super) fn from_receipt(receipt: Option<WithdrawalReceipt>) -> Self {
        Self {
            asset: Asset::Sol,
            to: String::new(),
            amount: String::new(),
            max: false,
            field: 0,
            review: None,
            receipt,
            busy: None,
            notice: String::new(),
            inbox: None,
            review_visible: Cell::new(false),
        }
    }
    fn pending(&self) -> bool {
        self.receipt
            .as_ref()
            .is_some_and(|r| r.status == SwapStatus::Pending)
    }
    fn review_ready(&self, s: &EngineSnapshot) -> bool {
        let Ok(dest) = self.to.parse::<solana_sdk::pubkey::Pubkey>() else {
            return false;
        };
        if (s.balances_known && s.sol_lamports == 0)
            || dest == solana_sdk::pubkey::Pubkey::default()
            || !dest.is_on_curve()
            || self.to == s.pubkey
        {
            return false;
        }
        let balance = if self.asset == Asset::Sol {
            s.sol_lamports
        } else {
            s.neiro_raw
        };
        (self.max && (!s.balances_known || balance > 0))
            || (!self.max
                && self
                    .asset
                    .amount(&self.amount)
                    .is_ok_and(|amount| !s.balances_known || amount <= balance))
    }
    pub fn focus(&mut self, field: usize) {
        if self.review.is_none() && self.busy.is_none() {
            self.field = field.min(1);
        }
    }
    pub fn paste(&mut self, value: &str) {
        if self.review.is_some() || self.busy.is_some() || self.pending() {
            return;
        }
        let text = value.trim();
        if self.field == 0 {
            self.to.clear();
            if text.len() <= 44 && text.bytes().all(|c| c.is_ascii_alphanumeric()) {
                self.to.push_str(text);
                self.notice.clear();
            } else {
                self.notice = tr("Paste one complete Solana wallet address.").into();
            }
        } else {
            self.max = false;
            self.amount.clear();
            if text.len() <= 24 && self.asset.amount(text).is_ok() {
                self.amount.push_str(text);
                self.notice.clear();
            } else {
                self.notice = tr("Paste one valid amount.").into();
            }
        }
    }

    fn channel(&mut self, label: &'static str) -> mpsc::UnboundedSender<Update> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.inbox = Some(rx);
        self.busy = Some(label);
        self.notice.clear();
        tx
    }
    pub fn tick(&mut self) {
        let Some(rx) = &mut self.inbox else { return };
        loop {
            match rx.try_recv() {
                Ok(Update::Review(q)) => {
                    self.review = Some(q);
                    self.review_visible.set(false);
                    self.busy = None;
                }
                Ok(Update::Receipt(r)) => {
                    self.busy = None;
                    self.receipt = Some(r);
                    self.notice.clear();
                }
                Ok(Update::Error(err)) => {
                    self.notice = err;
                    self.busy = None;
                }
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    self.inbox = None;
                    self.busy = None;
                    return;
                }
                Err(mpsc::error::TryRecvError::Empty) => return,
            }
        }
    }
    fn watch(&mut self, engine: &EngineHandle) {
        if self.inbox.is_none() {
            let tx = self.channel(tr("Checking receipt…"));
            tokio::spawn(watch(engine.clone(), tx, true));
        }
    }
    pub fn key(&mut self, key: KeyCode, engine: &EngineHandle, auth: &dyn OwnerAuthorizer) {
        if let Err(e) = self.handle(key, engine, auth) {
            self.notice = e.to_string();
        }
    }
    fn handle(
        &mut self,
        key: KeyCode,
        engine: &EngineHandle,
        auth: &dyn OwnerAuthorizer,
    ) -> Result<()> {
        if key == KeyCode::F(5) {
            if let Some(r) = &self.receipt {
                self.notice = localized!("Orb receipt link {}.",
                    super::copy_public_text(&format!("https://orbmarkets.io/tx/{}", r.signature))?
                );
            }
            return Ok(());
        }
        if self.busy.is_some() {
            return Ok(());
        }
        if self.pending() {
            if key == KeyCode::Enter {
                self.watch(engine);
            }
            return Ok(());
        }
        if self.review.is_some() {
            if key == KeyCode::Backspace {
                self.review = None;
                self.review_visible.set(false);
                self.notice.clear();
            } else if key == KeyCode::Char('y') {
                ensure!(
                    self.review_visible.get(),
                    tr("Enlarge the terminal to read your withdrawal review.")
                );
                let approved = self.review.as_ref().unwrap().clone().approve(auth)?;
                self.review = None;
                self.review_visible.set(false);
                self.amount.clear();
                self.max = false;
                let tx = self.channel(tr("Sending approved withdrawal…"));
                let engine = engine.clone();
                tokio::spawn(async move {
                    match engine.withdrawal.submit(approved).await {
                        Ok(receipt) => {
                            let pending = receipt.status == SwapStatus::Pending;
                            let _ = tx.send(Update::Receipt(receipt));
                            if pending {
                                watch(engine, tx, false).await;
                            } else {
                                engine.wallet_receipt_changed();
                            }
                        }
                        Err(e) => {
                            let _ = tx.send(Update::Error(e.to_string()));
                        }
                    }
                });
            }
            return Ok(());
        }
        self.notice.clear();
        match key {
            KeyCode::F(2) | KeyCode::F(3) => {
                let next = if key == KeyCode::F(2) {
                    Asset::Sol
                } else {
                    Asset::Neiro
                };
                if next != self.asset {
                    self.asset = next;
                    self.amount.clear();
                    self.max = false;
                }
            }
            KeyCode::Tab | KeyCode::BackTab => self.field = 1 - self.field,
            KeyCode::F(4) => {
                self.max = true;
                self.amount.clear();
                self.field = 1;
            }
            KeyCode::Backspace if self.field == 0 => {
                self.to.pop();
            }
            KeyCode::Backspace => {
                self.max = false;
                self.amount.pop();
            }
            KeyCode::Char(c)
                if self.field == 0 && self.to.len() < 96 && c.is_ascii_alphanumeric() =>
            {
                self.to.push(c)
            }
            KeyCode::Char(c)
                if self.field == 1
                    && self.amount.len() < 48
                    && (c.is_ascii_digit() || c == '.') =>
            {
                self.max = false;
                self.amount.push(c);
            }
            KeyCode::Enter => {
                if self.to.is_empty() {
                    self.field = 0;
                    anyhow::bail!(tr("Enter the receiving wallet address."))
                }
                if !self.max && self.amount.is_empty() {
                    self.field = 1;
                    anyhow::bail!(tr("Enter an amount or choose Max."));
                }
                let requested = if self.max {
                    None
                } else {
                    Some(self.asset.amount(&self.amount)?)
                };
                let tx = self.channel(tr("Checking balances and simulating…"));
                let (service, asset, to) = (engine.withdrawal.clone(), self.asset, self.to.clone());
                tokio::spawn(async move {
                    let result = match service.review(asset, &to, requested).await {
                        Ok(q) => Update::Review(q),
                        Err(e) => Update::Error(e.to_string()),
                    };
                    let _ = tx.send(result);
                });
            }
            _ => {}
        }
        Ok(())
    }
}

async fn watch(
    engine: EngineHandle,
    tx: mpsc::UnboundedSender<Update>,
    previously_submitted: bool,
) {
    // An approved receipt still settles when its dialog closes.
    match engine
        .withdrawal
        .wait_receipt(&engine.confirmer, previously_submitted)
        .await
    {
        Ok(Some(receipt)) => {
            let settled = receipt.status != SwapStatus::Pending;
            let _ = tx.send(Update::Receipt(receipt));
            if settled {
                engine.wallet_receipt_changed();
            }
        }
        Ok(None) => {}
        Err(error) => {
            let _ = tx.send(Update::Error(error.to_string()));
        }
    }
}

pub fn render(
    f: &mut Frame,
    area: Rect,
    d: &WithdrawalDialog,
    s: &EngineSnapshot,
    hit: &mut Pointer,
) {
    let review = d.review.as_ref().map(|q| {
        withdrawal_terms(
            q.asset(),
            q.amount(),
            q.recipient().to_string(),
            q.fee(),
            q.rent(),
            q.sol_after(),
        )
    });
    draw(f, area, d, s, hit, review);
}

fn withdrawal_terms(
    asset: Asset,
    amount: u64,
    recipient: String,
    fee: u64,
    rent: u64,
    sol_after: u64,
) -> Vec<Line<'static>> {
    vec![
        Line::styled(
            localized!("Send   {}", asset.format(amount)),
            theme::accent_bold(),
        ),
        Line::styled(tr("Receiving wallet"), theme::muted_style()),
        Line::styled(recipient, theme::strong()),
        Line::from(""),
        Line::from(localized!("Network fee              {}",
            Asset::Sol.format(fee)
        )),
        Line::from(localized!("Receiving account rent   {}",
            Asset::Sol.format(rent)
        )),
        Line::from(localized!("SOL left after withdrawal   {}",
            Asset::Sol.format(sol_after)
        )),
    ]
}

fn draw(
    f: &mut Frame,
    area: Rect,
    d: &WithdrawalDialog,
    s: &EngineSnapshot,
    hit: &mut Pointer,
    review: Option<Vec<Line<'static>>>,
) {
    let width = area.width.min(68);
    let inner_width = width.saturating_sub(2).max(1);
    let line_count = |n: usize| (n as u16).div_ceil(inner_width).max(1);
    let notice = d.busy.unwrap_or(d.notice.as_str());
    let note_height = if notice.is_empty() {
        0
    } else {
        line_count(notice.chars().count()) + 1
    };
    let address_height = line_count(d.to.len().max(tr("Paste Solana wallet address").len()));
    let receipt_height = d.receipt.as_ref().map_or(0, |r| {
        2 + line_count(r.recipient.to_string().len())
            + u16::from(
                r.asset.format(r.amount).len() + 3 + r.recipient.to_string().len()
                    > inner_width as usize,
            )
    });
    let body_height = if let Some(lines) = &review {
        lines.len() as u16
    } else if d.pending() {
        6 + line_count(44)
    } else {
        6 + address_height + receipt_height
    };
    let height = area.height.min(body_height + note_height + 4);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let inner = ui::dialog(f, rect, tr("Withdraw"));
    let [body, note, _, buttons] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(note_height),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let mut actions = Vec::new();
    if let Some(lines) = review {
        let visible = body.width as usize >= lines.iter().map(|l| l.width()).max().unwrap_or(0)
            && body.height as usize >= lines.len();
        d.review_visible.set(visible);
        if visible {
            f.render_widget(Paragraph::new(lines), body);
            actions.push((tr("[y] Approve"), KeyCode::Char('y')));
        } else {
            f.render_widget(
                Paragraph::new(tr("Enlarge the terminal to see the full withdrawal review."))
                    .wrap(Wrap { trim: false }),
                body,
            );
        }
        actions.push((tr("[⌫] Edit"), KeyCode::Backspace));
    } else if let Some(r) = d
        .receipt
        .as_ref()
        .filter(|r| r.status == SwapStatus::Pending)
    {
        f.render_widget(
            Paragraph::new(vec![
                Line::styled(tr("Awaiting finality"), theme::amber_bold()),
                Line::styled(r.asset.format(r.amount), theme::strong()),
                Line::from(""),
                Line::styled(tr("Receiving wallet"), theme::muted_style()),
                Line::from(r.recipient.to_string()),
                Line::from(""),
                Line::from(tr("The receipt is saved on this computer.")),
            ])
            .wrap(Wrap { trim: false }),
            body,
        );
        actions.push((tr("[F5] Orb link"), KeyCode::F(5)));
        if d.inbox.is_none() {
            actions.push((tr("[Enter] Check"), KeyCode::Enter));
        }
    } else {
        let [asset_row, balance, dest_label, dest_box, amount_label, amount_box, receipt_box] =
            Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(2),
                Constraint::Length(1),
                Constraint::Length(address_height),
                Constraint::Length(1),
                Constraint::Length(1),
                Constraint::Fill(1),
            ])
            .areas(body);
        let editable = d.busy.is_none() && !d.pending();
        let [sol, neiro] = Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(1)
            .areas(asset_row);
        if editable {
            ui::action(
                f,
                sol,
                hit,
                KeyCode::F(2).into(),
                "[F2] SOL",
                d.asset == Asset::Sol,
            );
            ui::action(
                f,
                neiro,
                hit,
                KeyCode::F(3).into(),
                "[F3] NEIRO",
                d.asset == Asset::Neiro,
            );
        }
        let available = if s.balances_known {
            d.asset.format(if d.asset == Asset::Sol {
                s.sol_lamports
            } else {
                s.neiro_raw
            })
        } else {
            tr("Balance unavailable").into()
        };
        f.render_widget(
            Paragraph::new(localized!("Available   {available}", available)).style(theme::muted_style()),
            balance,
        );
        f.render_widget(Paragraph::new(tr("Receiving wallet")), dest_label);
        f.render_widget(
            Paragraph::new(if d.to.is_empty() {
                tr("Paste Solana wallet address")
            } else {
                &d.to
            })
            .wrap(Wrap { trim: false })
            .style(if d.field == 0 {
                theme::sky_bold().bg(theme::CONTROL)
            } else {
                theme::bg_style()
            }),
            dest_box,
        );
        f.render_widget(
            Paragraph::new(localized!("Amount in {}", d.asset.label())),
            amount_label,
        );
        let [value, max] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(12)]).spacing(1).areas(amount_box);
        f.render_widget(
            Paragraph::new(if d.max {
                tr("All available after fees")
            } else if d.amount.is_empty() {
                tr("Enter amount")
            } else {
                &d.amount
            })
            .style(if d.field == 1 {
                theme::sky_bold().bg(theme::CONTROL)
            } else {
                theme::bg_style()
            }),
            value,
        );
        if editable {
            hit.bind(dest_box, HitAction::FormField(0));
            hit.bind(value, HitAction::FormField(1));
            ui::action(
                f,
                Rect::new(max.x, max.y, max.width, 1.min(max.height)),
                hit,
                KeyCode::F(4).into(),
                tr("[F4] Max"),
                false,
            );
            actions.push((tr("[Enter] Review"), KeyCode::Enter));
        }
        if let Some(r) = &d.receipt {
            f.render_widget(
                Paragraph::new(localized!("Last withdrawal · {}\n{} → {}",
                    super::wallet_screen::status_name(r.status),
                    r.asset.format(r.amount),
                    r.recipient
                ))
                .wrap(Wrap { trim: false }),
                receipt_box,
            );
            actions.push((tr("[F5] Orb link"), KeyCode::F(5)));
        }
    }
    let notice = d.busy.unwrap_or(&d.notice);
    f.render_widget(
        Paragraph::new(notice)
            .wrap(Wrap { trim: false })
            .style(if !d.notice.is_empty() {
                theme::amber_bold()
            } else {
                theme::muted_style()
            }),
        note,
    );
    actions.push((tr("[Esc] Close"), KeyCode::Esc));
    let cols = Layout::horizontal(vec![Constraint::Fill(1); actions.len()])
        .spacing(1)
        .split(buttons);
    for ((label, key), rect) in actions.into_iter().zip(cols.iter()) {
        if key == KeyCode::Enter && !d.review_ready(s) {
            f.render_widget(
                Paragraph::new(label)
                    .centered()
                    .style(theme::muted_style().bg(theme::STRIPE)),
                *rect,
            );
            continue;
        }
        ui::action(
            f,
            *rect,
            hit,
            key.into(),
            label,
            key == KeyCode::Enter || key == KeyCode::Char('y'),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn review_is_only_clickable_when_the_filled_form_can_be_reviewed() {
        use crate::tui::app::AppState;
        use ratatui::{backend::TestBackend, Terminal};
        use solana_sdk::signature::{Keypair, Signer};
        let mut d = WithdrawalDialog::from_receipt(None);
        let mut s = AppState::sample_snapshot();
        s.balances_known = true;
        s.sol_lamports = 2_000_000_000;
        let clickable = |d: &WithdrawalDialog, s: &EngineSnapshot| {
            let mut t = Terminal::new(TestBackend::new(52, 20)).unwrap();
            let mut hit = Pointer::default();
            t.draw(|f| render(f, f.area(), d, s, &mut hit)).unwrap();
            hit.has_action(KeyCode::Enter)
        };
        assert!(!clickable(&d, &s));
        d.to = "invalid".into();
        d.amount = "1".into();
        assert!(!clickable(&d, &s));
        d.to = Keypair::new().pubkey().to_string();
        assert!(clickable(&d, &s));
        d.amount = "3".into();
        assert!(!clickable(&d, &s));
        d.max = true;
        assert!(clickable(&d, &s));
        s.sol_lamports = 0;
        assert!(!clickable(&d, &s));
    }
    #[test]
    fn paste_replaces_the_whole_field_and_never_uses_a_truncated_address() {
        let mut d = WithdrawalDialog::from_receipt(None);
        let full = "A".repeat(44);
        d.paste(&full);
        assert_eq!(d.to, full);
        d.paste(&(full.clone() + "A"));
        assert!(d.to.is_empty());
        d.paste("abc\ndef");
        assert!(d.to.is_empty());
        d.paste(&format!(" {full}\n"));
        assert_eq!(d.to, full);
        d.focus(1);
        d.paste("1.123456789");
        assert_eq!(d.amount, "1.123456789");
        d.asset = Asset::Neiro;
        d.paste("1.1234567");
        assert!(d.amount.is_empty());
        d.paste("1.123456");
        assert_eq!(d.amount, "1.123456");
    }
}
