use crate::language::tr;
use super::{pointer::Pointer, theme};
use anyhow::{ensure, Context, Result};
use crossterm::event::KeyCode;
use npn_core::{
    swap::{parse_neiro, units, SwapQuote, SwapReceipt, SwapStatus},
    EngineHandle, EngineSnapshot, OwnerAuthorizer,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::{Paragraph, Wrap},
    Frame,
};
use tokio::sync::mpsc;

enum Update {
    Quote(SwapQuote),
    Receipt(SwapReceipt),
    Error(String),
}

pub struct SwapDialog {
    amount: String,
    quote: Option<SwapQuote>,
    receipt: Option<SwapReceipt>,
    review_visible: std::cell::Cell<bool>,
    busy: Option<&'static str>,
    inbox: Option<mpsc::UnboundedReceiver<Update>>,
    notice: String,
    error: bool,
}
impl SwapDialog {
    pub fn open(engine: &EngineHandle) -> Result<Self> {
        let receipt = engine.swap.last_receipt()?;
        let mut dlg = Self {
            amount: String::new(),
            quote: None,
            review_visible: Default::default(),
            receipt,
            busy: None,
            inbox: None,
            notice: String::new(),
            error: false,
        };
        if dlg.pending() {
            dlg.watch(engine);
        }
        Ok(dlg)
    }
    fn pending(&self) -> bool {
        self.receipt
            .as_ref()
            .is_some_and(|r| r.status == SwapStatus::Pending)
    }
    pub fn tick(&mut self) {
        let Some(rx) = self.inbox.as_mut() else {
            return;
        };
        loop {
            let update = match rx.try_recv() {
                Ok(update) => update,
                Err(mpsc::error::TryRecvError::Empty) => return,
                Err(mpsc::error::TryRecvError::Disconnected) => {
                    self.inbox = None;
                    self.busy = None;
                    return;
                }
            };
            self.busy = None;
            match update {
                Update::Quote(q) => {
                    self.quote = Some(q);
                    self.notice.clear();
                    self.error = false;
                }
                Update::Receipt(r) => {
                    self.receipt = Some(r);
                    self.notice.clear();
                    self.error = false;
                }
                Update::Error(e) => {
                    self.notice = e;
                    self.error = true;
                }
            }
        }
    }
    fn channel(&mut self, label: &'static str) -> mpsc::UnboundedSender<Update> {
        let (tx, rx) = mpsc::unbounded_channel();
        self.inbox = Some(rx);
        self.busy = Some(label);
        self.notice.clear();
        self.error = false;
        tx
    }
    fn watch(&mut self, engine: &EngineHandle) {
        if self.inbox.is_some() {
            return;
        }
        let tx = self.channel(tr("Checking receipt…"));
        tokio::spawn(watch_receipt(engine.clone(), tx, true));
    }

    pub fn key(&mut self, key: KeyCode, engine: &EngineHandle, auth: &dyn OwnerAuthorizer) {
        let result = self.handle(key, engine, auth);
        if let Err(e) = result {
            self.error = true;
            self.notice = e.to_string();
        }
    }
    fn handle(
        &mut self,
        key: KeyCode,
        engine: &EngineHandle,
        auth: &dyn OwnerAuthorizer,
    ) -> Result<()> {
        if key == KeyCode::Char('c') {
            if let Some(r) = &self.receipt {
                let url = format!("https://orbmarkets.io/tx/{}", r.signature);
                self.notice = localized!("Orb receipt link {}.", super::copy_public_text(&url)?);
                self.error = false;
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
        if self.quote.is_some() {
            if key == KeyCode::Backspace {
                self.quote = None;
                self.error = false;
                self.notice.clear();
            } else if key == KeyCode::Char('y') {
                ensure!(
                    self.review_visible.get(),
                    tr("Enlarge the terminal to review this swap.")
                );
                let q = self.quote.take().context(tr("Review a fresh quote"))?;
                let approval = q.approve(auth)?;
                let tx = self.channel(tr("Submitting approved swap…"));
                let engine = engine.clone();
                tokio::spawn(async move {
                    match engine.swap.submit(approval).await {
                        Ok(receipt) => {
                            let pending = receipt.status == SwapStatus::Pending;
                            let _ = tx.send(Update::Receipt(receipt));
                            if pending {
                                watch_receipt(engine, tx, false).await;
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
        match key {
            KeyCode::Enter => {
                let amount = parse_neiro(&self.amount)?;
                let snapshot = engine.snapshot();
                ensure!(
                    snapshot.balances_known,
                    tr("Refresh the wallet balance before swapping.")
                );
                ensure!(
                    amount <= snapshot.neiro_raw,
                    tr("Amount exceeds your available NEIRO.")
                );
                let tx = self.channel(tr("Simulating your quote…"));
                let service = engine.swap.clone();
                tokio::spawn(async move {
                    let result = match service.quote(amount).await {
                        Ok(q) => Update::Quote(q),
                        Err(e) => Update::Error(e.to_string()),
                    };
                    let _ = tx.send(result);
                });
            }
            KeyCode::Char('a') => {
                self.amount = units(engine.snapshot().neiro_raw, 6);
                self.notice.clear();
            }
            KeyCode::Backspace => {
                self.amount.pop();
                self.notice.clear();
            }
            KeyCode::Char(c) if self.amount.len() < 24 && (c.is_ascii_digit() || c == '.') => {
                self.amount.push(c);
                self.notice.clear();
            }
            _ => {}
        }
        Ok(())
    }
}

async fn watch_receipt(
    engine: EngineHandle,
    tx: mpsc::UnboundedSender<Update>,
    previously_submitted: bool,
) {
    // An approved receipt still settles when its dialog closes.
    match engine
        .swap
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

pub fn render(f: &mut Frame, area: Rect, d: &SwapDialog, s: &EngineSnapshot, hit: &mut Pointer) {
    let review = d.quote.as_ref().map(|q| {
        swap_terms(
            q.amount(),
            q.expected(),
            q.minimum(),
            q.fee(),
            q.rent(),
            q.sponsor_fee_neiro(),
            q.seconds_remaining(),
        )
    });
    draw(f, area, d, s, hit, review);
}

fn swap_terms(
    amount: u64,
    expected: u64,
    minimum: u64,
    fee: u64,
    rent: u64,
    sponsor_fee_neiro: Option<u64>,
    seconds: u64,
) -> (Vec<Line<'static>>, u64) {
    let mut lines = vec![
        Line::styled(
            localized!("You pay      {} NEIRO", units(amount, 6)),
            theme::strong(),
        ),
        Line::styled(
            localized!("Estimated    {} SOL", units(expected, 9)),
            theme::accent_bold(),
        ),
        Line::from(localized!("Minimum      {} SOL", units(minimum, 9))),
        Line::from(""),
    ];
    if let Some(neiro_fee) = sponsor_fee_neiro {
        lines.push(Line::styled(
            format!("Gasless fee     {} NEIRO", units(neiro_fee, 6)),
            theme::sky_bold(),
        ));
        lines.push(Line::from("Rent fronted    0 SOL needed"));
    } else {
        lines.push(Line::from(localized!("Network fee     {} SOL", units(fee, 9))));
        lines.push(Line::from(localized!(
            "Refundable rent {} SOL",
            units(rent, 9)
        )));
    }
    lines.push(Line::styled(
        localized!("Raydium · 0.5% slippage · {seconds}s remaining", seconds),
        theme::muted_style(),
    ));
    (lines, seconds)
}

fn draw(
    f: &mut Frame,
    area: Rect,
    d: &SwapDialog,
    s: &EngineSnapshot,
    hit: &mut Pointer,
    review: Option<(Vec<Line<'static>>, u64)>,
) {
    let width = area.width.min(68);
    let inner_width = width.saturating_sub(2).max(1);
    let notice = d.busy.unwrap_or(d.notice.as_str());
    let note_height = (notice.chars().count() as u16)
        .div_ceil(inner_width)
        .saturating_add(u16::from(!notice.is_empty()));
    let max_body = area.height.saturating_sub(4 + note_height);
    let mut body = vec![
        Line::styled(
            if s.balances_known {
                localized!("Available   {} NEIRO", units(s.neiro_raw, 6))
            } else {
                tr("NEIRO balance unavailable").to_string()
            },
            theme::muted_style(),
        ),
        Line::from(""),
    ];
    let mut actions = Vec::new();
    if let Some((terms, seconds)) = review {
        body.extend(terms);
        let visible = inner_width as usize
            >= body.iter().map(|line| line.width()).max().unwrap_or(0)
            && max_body as usize >= body.len();
        d.review_visible.set(visible);
        if !visible {
            body = vec![Line::from(tr("Enlarge the terminal to review your swap."))];
        } else if seconds > 0 {
            actions.push((tr("Approve swap"), KeyCode::Char('y')));
        }
        actions.push((tr("Edit"), KeyCode::Backspace));
    } else {
        if !d.pending() {
            body.push(Line::styled(
                localized!("Amount   {} NEIRO",
                    if d.amount.is_empty() {
                        "_"
                    } else {
                        d.amount.as_str()
                    }
                ),
                theme::sky_bold().bg(theme::CONTROL),
            ));
            body.push(Line::styled(
                tr("Receive SOL in this operator wallet"),
                theme::muted_style(),
            ));
            if s.balances_known && s.neiro_raw == 0 {
                body.push(Line::from(tr("Receive NEIRO before requesting a quote.")));
            } else if !s.balances_known {
                body.push(Line::from(tr("Refresh the wallet to request a quote.")));
            } else if parse_neiro(&d.amount).is_ok_and(|amount| amount > s.neiro_raw) {
                body.push(Line::styled(
                    tr("Amount exceeds your available NEIRO."),
                    theme::amber_bold(),
                ));
            }
            if d.busy.is_none() {
                if parse_neiro(&d.amount).is_ok_and(|n| s.balances_known && n <= s.neiro_raw) {
                    actions.push((tr("Review quote"), KeyCode::Enter));
                }
                if s.balances_known && s.neiro_raw > 0 {
                    actions.push((tr("All"), KeyCode::Char('a')));
                }
            }
        }
        if let Some(r) = &d.receipt {
            let status = match r.status {
                SwapStatus::Pending => tr("Awaiting finality"),
                SwapStatus::Finalized => tr("Finalized"),
                SwapStatus::Failed => tr("Failed"),
                SwapStatus::Expired => tr("Expired"),
            };
            body.extend([
                Line::from(""),
                Line::styled(localized!("Last swap   {status}", status), theme::sky_bold()),
                Line::from(localized!("{} NEIRO   ·   minimum {} SOL",
                    units(r.amount, 6),
                    units(r.minimum, 9)
                )),
                Line::from(r.signature.to_string()),
            ]);
            if d.pending() && d.inbox.is_none() {
                actions.push((tr("Check"), KeyCode::Enter));
            }
            actions.push((tr("Orb link"), KeyCode::Char('c')));
        }
    }
    actions.push((tr("Close"), KeyCode::Esc));
    let body_height: u16 = body
        .iter()
        .map(|line| (line.width() as u16).div_ceil(inner_width).max(1))
        .sum();
    let height = area.height.min(body_height + note_height + 4);
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let within = super::ui::dialog(f, rect, tr("Swap NEIRO → SOL"));
    let rows = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(note_height),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .split(within);
    f.render_widget(Paragraph::new(body).wrap(Wrap { trim: false }), rows[0]);
    let status = d.busy.unwrap_or(d.notice.as_str());
    f.render_widget(
        Paragraph::new(status)
            .style(if d.error {
                theme::rose_bold()
            } else {
                theme::muted_style()
            })
            .wrap(Wrap { trim: false }),
        rows[1],
    );
    let cols = Layout::horizontal(vec![
        Constraint::Ratio(1, actions.len() as u32);
        actions.len()
    ])
    .spacing(1)
    .split(rows[3]);
    for ((title, key), &col) in actions.into_iter().zip(cols.iter()) {
        let key_hint = match key {
            KeyCode::Enter => "↵",
            KeyCode::Esc => "Esc",
            KeyCode::Backspace => "⌫",
            KeyCode::Char('a') => "a",
            KeyCode::Char('y') => "y",
            _ => "c",
        };
        super::ui::action(
            f,
            col,
            hit,
            key.into(),
            &format!("[{key_hint}] {title}"),
            matches!(key, KeyCode::Enter | KeyCode::Char('y')),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::AppState;
    use ratatui::{backend::TestBackend, Terminal};

    fn dialog(amount: &str) -> SwapDialog {
        SwapDialog {
            amount: amount.into(),
            quote: None,
            review_visible: Default::default(),
            receipt: None,
            busy: None,
            inbox: None,
            notice: "".into(),
            error: false,
        }
    }

    fn screen(d: &SwapDialog, s: &EngineSnapshot, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| render(frame, frame.area(), d, s, &mut Pointer::default()))
            .unwrap();
        term.backend()
            .buffer()
            .content()
            .chunks(width as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn wallet_swap_shows_exact_balance_and_only_enabled_review_actions() {
        let mut s = AppState::sample_snapshot();
        s.balances_known = true;
        s.neiro_raw = 1_000_001;
        let mut d = dialog("1");
        for (w, h) in [(80, 24), (52, 18)] {
            let text = screen(&d, &s, w, h);
            assert!(text.contains("1.000001 NEIRO"));
            assert!(text.contains("Review quote"));
            assert!(text.contains("Close"));
            assert!(!text.contains("Approve swap"));
        }
        d.amount = "1.000002".to_string();
        assert!(!screen(&d, &s, 80, 24).contains("Review quote"));
        s.balances_known = false;
        let text = screen(&d, &s, 80, 24);
        assert!(text.contains("balance unavailable"));
        assert!(!text.contains("Review quote"));
    }
}
