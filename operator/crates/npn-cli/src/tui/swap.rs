use super::{
    pointer::{HitAction, Pointer},
    theme, ui,
};
use crate::language::tr;
use anyhow::{ensure, Context, Result};
use crossterm::event::KeyCode;
use npn_core::{
    swap::{parse_neiro, units, SwapQuote, SwapReceipt, SwapStatus},
    EngineHandle, EngineSnapshot, OwnerAuthorizer,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, LineGauge, Padding, Paragraph, Wrap},
    Frame,
};
use tokio::sync::mpsc;

const GASLESS_HINT_SOL_LAMPORTS: u64 = 1_200_000;

enum Update {
    Quote(SwapQuote),
    Receipt(SwapReceipt),
    Error(String),
}

pub struct SwapDialog {
    amount: String,
    last_requested: Option<u64>,
    quote: Option<SwapQuote>,
    receipt: Option<SwapReceipt>,
    show_complete: bool,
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
            last_requested: None,
            quote: None,
            review_visible: Default::default(),
            receipt,
            show_complete: false,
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

    pub fn is_busy(&self) -> bool {
        self.busy.is_some() || self.pending()
    }

    fn pending(&self) -> bool {
        self.receipt
            .as_ref()
            .is_some_and(|r| r.status == SwapStatus::Pending)
    }

    pub fn apply_preset(&mut self, percent: u8, available_neiro_raw: u64) {
        if self.busy.is_some() || self.quote.is_some() || self.pending() || self.show_complete {
            return;
        }
        if available_neiro_raw == 0 {
            return;
        }
        let target = if percent >= 100 {
            available_neiro_raw
        } else {
            (u128::from(available_neiro_raw) * u128::from(percent) / 100) as u64
        };
        if target > 0 {
            self.amount = units(target, 6);
            self.notice.clear();
            self.error = false;
        }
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
                    self.show_complete = false;
                    self.notice.clear();
                    self.error = false;
                }
                Update::Receipt(r) => {
                    let done = r.status != SwapStatus::Pending;
                    if done {
                        // Clear stale input so the modal never flashes "exceeds balance" after a swap!
                        self.amount.clear();
                        self.show_complete = true;
                    }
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

    fn start_quote(&mut self, amount: u64, engine: &EngineHandle) {
        self.last_requested = Some(amount);
        self.quote = None;
        self.show_complete = false;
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
        if key == KeyCode::Char('o') {
            if let Some(r) = &self.receipt {
                let url = format!("https://orbmarkets.io/tx/{}", r.signature);
                super::open_public_url(&url)?;
                self.notice = "Opened receipt in Orb Explorer.".to_string();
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
        if self.show_complete {
            if matches!(key, KeyCode::Char('n') | KeyCode::Enter) {
                self.show_complete = false;
                self.notice.clear();
                self.error = false;
            }
            return Ok(());
        }
        if let Some(q_ref) = self.quote.as_ref() {
            if key == KeyCode::Backspace {
                self.quote = None;
                self.error = false;
                self.notice.clear();
            } else if key == KeyCode::Char('r') && q_ref.seconds_remaining() == 0 {
                if let Some(amount) = self.last_requested {
                    let snapshot = engine.snapshot();
                    let clamped = amount.min(snapshot.neiro_raw);
                    ensure!(clamped > 0, tr("Receive NEIRO before requesting a quote."));
                    self.start_quote(clamped, engine);
                }
            } else if key == KeyCode::Char('y') {
                ensure!(
                    self.review_visible.get(),
                    tr("Enlarge the terminal to review this swap.")
                );
                let q = self.quote.take().context(tr("Review a fresh quote"))?;
                let approval = q.approve(auth)?;
                self.amount.clear();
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
                self.start_quote(amount, engine);
            }
            KeyCode::Char('a') => {
                self.apply_preset(100, engine.snapshot().neiro_raw);
            }
            KeyCode::Backspace => {
                self.amount.pop();
                self.notice.clear();
                self.error = false;
            }
            KeyCode::Char(c) if self.amount.len() < 24 && (c.is_ascii_digit() || c == '.') => {
                self.amount.push(c);
                self.notice.clear();
                self.error = false;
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

fn short_sig(sig: &str) -> String {
    if sig.len() > 18 {
        format!("{}…{}", &sig[..9], &sig[sig.len() - 7..])
    } else {
        sig.to_string()
    }
}

fn step_line(step: u8, done_ok: bool, busy: bool, tick: u64) -> Line<'static> {
    let s1 = if step == 1 {
        Span::styled("● 1 Amount", theme::sky_bold())
    } else {
        Span::styled("✓ 1 Amount", theme::accent_bold())
    };
    let s2 = if step == 2 {
        Span::styled("● 2 Review", theme::sky_bold())
    } else if step > 2 {
        Span::styled("✓ 2 Review", theme::accent_bold())
    } else {
        Span::styled("○ 2 Review", theme::muted_style())
    };
    let s3 = if step == 3 && busy {
        Span::styled(
            format!("{} 3 Confirming", theme::spinner(tick)),
            theme::amber_bold(),
        )
    } else if step == 3 && done_ok {
        Span::styled("✓ 3 Finalized", theme::accent_bold())
    } else if step == 3 {
        Span::styled("! 3 Receipt", theme::rose_bold())
    } else {
        Span::styled("○ 3 Done", theme::muted_style())
    };
    Line::from(vec![
        s1,
        Span::styled("  ──  ", theme::border_style()),
        s2,
        Span::styled("  ──  ", theme::border_style()),
        s3,
    ])
}

pub fn render(
    f: &mut Frame,
    area: Rect,
    d: &SwapDialog,
    s: &EngineSnapshot,
    hit: &mut Pointer,
    tick: u64,
) {
    let p = theme::palette();
    let width = area.width.min(68).max(40).min(area.width);
    let accent = if d.show_complete {
        match d.receipt.as_ref().map(|r| r.status) {
            Some(SwapStatus::Finalized) => p.emerald,
            Some(SwapStatus::Failed | SwapStatus::Expired) => p.rose,
            _ => p.sky,
        }
    } else if d.quote.as_ref().and_then(|q| q.sponsor_fee_neiro()).is_some()
        || (s.balances_known && s.sol_lamports < GASLESS_HINT_SOL_LAMPORTS && d.quote.is_none())
    {
        p.violet
    } else {
        p.sky
    };

    let desired_h: u16 = if d.show_complete {
        15
    } else if d.quote.is_some() {
        17
    } else if d.pending() {
        14
    } else if d.receipt.is_some() {
        18
    } else {
        16
    };
    let height = desired_h.min(area.height);
    let rect = Rect::new(
        area.x + area.width.saturating_sub(width) / 2,
        area.y + area.height.saturating_sub(height) / 2,
        width,
        height,
    );
    let inner = ui::dialog_padded(f, rect, tr("Swap NEIRO → SOL"), accent);
    if inner.height < 6 || inner.width < 20 {
        d.review_visible.set(false);
        return;
    }

    let step = if d.show_complete || d.pending() {
        3
    } else if d.quote.is_some() {
        2
    } else {
        1
    };
    let done_ok = d
        .receipt
        .as_ref()
        .is_some_and(|r| r.status == SwapStatus::Finalized);

    let [steps_row, sep_gap, content_area, status_row, btn_row] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
        Constraint::Length(2),
        Constraint::Length(1),
    ])
    .areas(inner);
    let _ = sep_gap;

    f.render_widget(
        Paragraph::new(step_line(step, done_ok, d.is_busy(), tick)),
        steps_row,
    );

    let mut actions: Vec<(&'static str, KeyCode)> = Vec::new();

    if d.show_complete {
        if let Some(r) = &d.receipt {
            render_complete(f, content_area, r);
            actions.push(("Open Orb", KeyCode::Char('o')));
            actions.push((tr("Orb link"), KeyCode::Char('c')));
            actions.push(("New swap", KeyCode::Char('n')));
        }
    } else if d.pending() {
        if let Some(r) = &d.receipt {
            render_pending(f, content_area, r, tick);
            if d.inbox.is_none() {
                actions.push((tr("Check"), KeyCode::Enter));
            }
            actions.push(("Open Orb", KeyCode::Char('o')));
            actions.push((tr("Orb link"), KeyCode::Char('c')));
        }
    } else if let Some(q) = &d.quote {
        let secs = q.seconds_remaining();
        let visible = render_review(f, content_area, q, secs);
        d.review_visible.set(visible);
        if visible {
            if secs > 0 {
                actions.push((tr("Approve swap"), KeyCode::Char('y')));
            } else {
                actions.push(("Refresh quote", KeyCode::Char('r')));
            }
        }
        actions.push((tr("Edit"), KeyCode::Backspace));
    } else {
        render_amount_step(f, content_area, d, s, hit, tick);
        if d.busy.is_none() {
            if parse_neiro(&d.amount).is_ok_and(|n| s.balances_known && n <= s.neiro_raw) {
                actions.push((tr("Review quote"), KeyCode::Enter));
            }
            if s.balances_known && s.neiro_raw > 0 {
                actions.push((tr("All"), KeyCode::Char('a')));
            }
            if d.receipt.is_some() {
                actions.push(("Open Orb", KeyCode::Char('o')));
            }
        }
    }
    actions.push((tr("Close"), KeyCode::Esc));

    // Status / spinner / notice line
    if let Some(busy_label) = d.busy {
        let spin = Line::from(vec![
            Span::styled(format!("{} ", theme::spinner(tick)), theme::sky_bold()),
            Span::styled(busy_label, theme::strong()),
        ]);
        f.render_widget(Paragraph::new(spin), status_row);
    } else if !d.notice.is_empty() {
        f.render_widget(
            Paragraph::new(d.notice.as_str())
                .style(if d.error {
                    theme::rose_bold()
                } else {
                    theme::accent_bold()
                })
                .wrap(Wrap { trim: false }),
            status_row,
        );
    }

    // Bottom action bar — size each button cleanly to its label weight so primary CTAs never truncate.
    let labels: Vec<(String, KeyCode, bool)> = actions
        .into_iter()
        .map(|(title, key)| {
            let key_hint = match key {
                KeyCode::Enter => "↵",
                KeyCode::Esc => "Esc",
                KeyCode::Backspace => "⌫",
                KeyCode::Char('a') => "a",
                KeyCode::Char('y') => "y",
                KeyCode::Char('o') => "o",
                KeyCode::Char('n') => "n",
                KeyCode::Char('r') => "r",
                _ => "c",
            };
            let primary = matches!(key, KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('r'));
            (format!("[{key_hint}] {title}"), key, primary)
        })
        .collect();
    let constraints: Vec<Constraint> = labels
        .iter()
        .map(|(label, _, _)| Constraint::Fill((label.chars().count() as u16 + 2).max(8)))
        .collect();
    let cols = Layout::horizontal(constraints)
        .spacing(1)
        .split(btn_row);
    for ((label, key, primary), &col) in labels.into_iter().zip(cols.iter()) {
        ui::action(f, col, hit, key.into(), &label, primary);
    }
}

fn render_amount_step(
    f: &mut Frame,
    area: Rect,
    d: &SwapDialog,
    s: &EngineSnapshot,
    hit: &mut Pointer,
    tick: u64,
) {
    let p = theme::palette();
    let has_presets = s.balances_known && s.neiro_raw > 0 && d.busy.is_none();
    let gasless_mode = s.balances_known && s.sol_lamports < GASLESS_HINT_SOL_LAMPORTS;
    let [bal_row, input_box, preset_row, info_area] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(3),
        Constraint::Length(if has_presets { 1 } else { 0 }),
        Constraint::Fill(1),
    ])
    .areas(area);

    // Balance + SOL status line
    let left_bal = if s.balances_known {
        Line::from(vec![
            Span::styled("Available ", theme::muted_style()),
            Span::styled(format!("{} NEIRO", units(s.neiro_raw, 6)), theme::amber_bold()),
        ])
    } else {
        Line::styled(tr("NEIRO balance unavailable"), theme::muted_style())
    };
    f.render_widget(Paragraph::new(left_bal), bal_row);
    if s.balances_known && bal_row.width >= 38 {
        let right_badge = if gasless_mode {
            Line::styled("⚡ 0-SOL rescue ready", theme::violet_bold())
        } else {
            Line::from(vec![
                Span::styled("SOL ", theme::muted_style()),
                Span::styled(units(s.sol_lamports, 9), theme::sky_bold()),
            ])
        };
        f.render_widget(Paragraph::new(right_badge).right_aligned(), bal_row);
    }

    // Bordered Amount input field
    let cursor = if d.busy.is_none() && (tick / 3).is_multiple_of(2) {
        "▏"
    } else {
        " "
    };
    let amount_line = if d.amount.is_empty() {
        Line::from(vec![
            Span::styled(cursor, theme::sky_bold()),
            Span::styled("0.00", theme::muted_style()),
            Span::styled(" NEIRO", theme::muted_style()),
        ])
    } else {
        Line::from(vec![
            Span::styled(d.amount.as_str(), theme::strong()),
            Span::styled(cursor, theme::sky_bold()),
            Span::styled("  NEIRO", theme::amber_bold()),
        ])
    };
    let input_block = Block::default()
        .title(Span::styled(" Amount ", theme::muted_style()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(p.sky))
        .padding(Padding::horizontal(1))
        .style(theme::control());
    f.render_widget(Paragraph::new(amount_line).block(input_block), input_box);

    // Clickable percentage preset chips
    if has_presets && !preset_row.is_empty() {
        let chips = Layout::horizontal([Constraint::Fill(1); 4])
            .spacing(1)
            .split(preset_row);
        for (i, (pct, label)) in [(25u8, "25%"), (50, "50%"), (75, "75%"), (100, "Max")]
            .into_iter()
            .enumerate()
        {
            ui::action(f, chips[i], hit, HitAction::SwapPreset(pct), label, false);
        }
    }

    // Validation hint or compact last swap line
    let mut notes = Vec::new();
    if s.balances_known && s.neiro_raw == 0 {
        notes.push(Line::styled(
            tr("Receive NEIRO before requesting a quote."),
            theme::muted_style(),
        ));
    } else if !s.balances_known {
        notes.push(Line::styled(
            tr("Refresh the wallet to request a quote."),
            theme::muted_style(),
        ));
    } else if parse_neiro(&d.amount).is_ok_and(|amount| amount > s.neiro_raw) {
        notes.push(Line::styled(
            tr("Amount exceeds your available NEIRO."),
            theme::amber_bold(),
        ));
    } else if gasless_mode {
        notes.push(Line::styled(
            "Low SOL detected · peer NPN operator fronts WSOL rent for ~4 NEIRO.",
            theme::violet_bold(),
        ));
    } else {
        notes.push(Line::styled(
            tr("Receive SOL in this operator wallet"),
            theme::muted_style(),
        ));
    }

    if let Some(r) = &d.receipt {
        let (icon, st_style) = match r.status {
            SwapStatus::Finalized => ("✓", theme::accent_bold()),
            SwapStatus::Pending => ("◌", theme::amber_bold()),
            SwapStatus::Failed | SwapStatus::Expired => ("✕", theme::rose_bold()),
        };
        let sol_out = if r.expected > 0 { r.expected } else { r.minimum };
        notes.push(Line::from(""));
        notes.push(Line::from(vec![
            Span::styled(format!("{icon} Last swap  "), st_style),
            Span::styled(format!("{} NEIRO → {} SOL", units(r.amount, 6), units(sol_out, 9)), theme::strong()),
            Span::styled(format!(" · {}", short_sig(&r.signature.to_string())), theme::muted_style()),
        ]));
    }
    f.render_widget(Paragraph::new(notes).wrap(Wrap { trim: false }), info_area);
}

fn render_review(f: &mut Frame, area: Rect, q: &SwapQuote, seconds: u64) -> bool {
    if area.height < 7 || area.width < 32 {
        f.render_widget(
            Paragraph::new(tr("Enlarge the terminal to review your swap."))
                .style(theme::amber_bold())
                .centered(),
            area,
        );
        return false;
    }
    let p = theme::palette();
    let [gauge_row, gap, summary] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(area);
    let _ = gap;

    let ratio = (seconds as f64 / 60.0).clamp(0.0, 1.0);
    let gauge_color = if seconds == 0 {
        p.rose
    } else if seconds <= 15 {
        p.amber
    } else {
        p.emerald
    };
    let gauge = LineGauge::default()
        .ratio(ratio)
        .label(Span::styled(
            if seconds > 0 {
                format!("Quote valid · {seconds}s ")
            } else {
                "Quote expired · press [r] ".to_string()
            },
            Style::default().fg(gauge_color),
        ))
        .filled_style(Style::default().fg(gauge_color))
        .unfilled_style(theme::border_style());
    f.render_widget(gauge, gauge_row);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("You swap         ", theme::muted_style()),
            Span::styled(format!("{} NEIRO", units(q.amount(), 6)), theme::amber_bold()),
        ]),
        Line::from(vec![
            Span::styled("Estimated        ", theme::muted_style()),
            Span::styled(format!("~{} SOL", units(q.expected(), 9)), theme::accent_bold()),
        ]),
        Line::from(vec![
            Span::styled("Minimum          ", theme::muted_style()),
            Span::styled(format!("{} SOL", units(q.minimum(), 9)), theme::strong()),
            Span::styled(" (0.5% slippage)", theme::muted_style()),
        ]),
        Line::from(""),
    ];
    if let Some(neiro_fee) = q.sponsor_fee_neiro() {
        lines.push(Line::from(vec![
            Span::styled("Route            ", theme::muted_style()),
            Span::styled("⚡ Peer NPN Gasless Rescue", theme::violet_bold()),
        ]));
        lines.push(Line::from(vec![
            Span::styled("Gasless fee      ", theme::muted_style()),
            Span::styled(format!("{} NEIRO", units(neiro_fee, 6)), theme::sky_bold()),
            Span::styled(" (0 SOL needed)", theme::muted_style()),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled("Route            ", theme::muted_style()),
            Span::styled("Raydium AMM (direct)", theme::sky_bold()),
        ]));
        lines.push(Line::from(vec![
            Span::styled("Network fee      ", theme::muted_style()),
            Span::styled(format!("{} SOL", units(q.fee(), 9)), theme::strong()),
            Span::styled(
                format!(" · rent {} SOL (refunded)", units(q.rent(), 9)),
                theme::muted_style(),
            ),
        ]));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), summary);
    true
}

fn render_pending(f: &mut Frame, area: Rect, r: &SwapReceipt, tick: u64) {
    let sol_out = if r.expected > 0 { r.expected } else { r.minimum };
    let lines = vec![
        Line::from(vec![
            Span::styled(format!("{} ", theme::spinner(tick)), theme::amber_bold()),
            Span::styled("Confirming swap on Solana mainnet…", theme::strong()),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("Signed ✓", theme::accent_bold()),
            Span::styled("  ·  ", theme::muted_style()),
            Span::styled("Broadcast ✓", theme::accent_bold()),
            Span::styled("  ·  ", theme::muted_style()),
            Span::styled(
                format!("Finalizing {}", theme::spinner(tick)),
                theme::amber_bold(),
            ),
        ]),
        Line::from(""),
        Line::from(vec![
            Span::styled("Swapping         ", theme::muted_style()),
            Span::styled(format!("{} NEIRO → ~{} SOL", units(r.amount, 6), units(sol_out, 9)), theme::strong()),
        ]),
        Line::from(vec![
            Span::styled("Transaction      ", theme::muted_style()),
            Span::styled(short_sig(&r.signature.to_string()), theme::sky_bold()),
        ]),
    ];
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn render_complete(f: &mut Frame, area: Rect, r: &SwapReceipt) {
    let sol_out = if r.expected > 0 { r.expected } else { r.minimum };
    let (headline, style) = match r.status {
        SwapStatus::Finalized => ("✓ Swap Finalized on Mainnet", theme::accent_bold()),
        SwapStatus::Failed => ("✕ Swap Failed on Chain", theme::rose_bold()),
        SwapStatus::Expired => ("! Swap Quote Expired", theme::amber_bold()),
        SwapStatus::Pending => ("◌ Awaiting Finality", theme::sky_bold()),
    };
    let mut lines = vec![
        Line::styled(headline, style),
        Line::from(""),
        Line::from(vec![
            Span::styled("Swapped          ", theme::muted_style()),
            Span::styled(format!("{} NEIRO", units(r.amount, 6)), theme::amber_bold()),
        ]),
        Line::from(vec![
            Span::styled(
                if r.expected > 0 {
                    "Received         "
                } else {
                    "Minimum          "
                },
                theme::muted_style(),
            ),
            Span::styled(
                format!(
                    "{}{} SOL",
                    if r.expected > 0 { "+" } else { "" },
                    units(sol_out, 9)
                ),
                theme::accent_bold(),
            ),
        ]),
    ];
    if let Some(fee_neiro) = r.sponsor_fee_neiro {
        lines.push(Line::from(vec![
            Span::styled("Gasless fee      ", theme::muted_style()),
            Span::styled(format!("{} NEIRO", units(fee_neiro, 6)), theme::violet_bold()),
            Span::styled(" (peer-sponsored)", theme::muted_style()),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled("Transaction      ", theme::muted_style()),
        Span::styled(short_sig(&r.signature.to_string()), theme::sky_bold()),
    ]));
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::AppState;
    use ratatui::{backend::TestBackend, Terminal};

    fn dialog(amount: &str) -> SwapDialog {
        SwapDialog {
            amount: amount.into(),
            last_requested: None,
            quote: None,
            review_visible: Default::default(),
            receipt: None,
            show_complete: false,
            busy: None,
            inbox: None,
            notice: "".into(),
            error: false,
        }
    }

    fn screen(d: &SwapDialog, s: &EngineSnapshot, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|frame| render(frame, frame.area(), d, s, &mut Pointer::default(), 0))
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

    #[test]
    fn finalized_receipt_clears_stale_amount_and_shows_clean_completion_screen() {
        let mut s = AppState::sample_snapshot();
        s.balances_known = true;
        s.neiro_raw = 40_244_884; // less than the previous 200 NEIRO swap!
        let mut d = dialog("200");
        let (tx, rx) = mpsc::unbounded_channel();
        d.inbox = Some(rx);
        d.busy = Some("Submitting…");
        let sig = solana_sdk::signature::Signature::new_unique();
        let receipt_json = serde_json::json!({
            "signature": serde_json::to_value(sig).unwrap(),
            "amount": 200_000_000u64,
            "expected": 952_354u64,
            "minimum": 947_593u64,
            "sponsor_fee_neiro": 4_210_313u64,
            "status": "Finalized",
            "expiry": 100u64,
        });
        let receipt: SwapReceipt = serde_json::from_value(receipt_json).unwrap();
        tx.send(Update::Receipt(receipt)).unwrap();
        d.tick();
        assert!(d.amount.is_empty());
        assert!(d.show_complete);
        let text = screen(&d, &s, 80, 24);
        assert!(text.contains("Swap Finalized"));
        assert!(text.contains("+0.000952354 SOL"));
        assert!(text.contains("4.210313 NEIRO"));
        assert!(!text.contains("exceeds your available NEIRO"));
    }
}
