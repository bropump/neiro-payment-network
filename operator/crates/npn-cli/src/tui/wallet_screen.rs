use crate::language::tr;
use super::{
    app::AppState,
    pointer::Pointer,
    theme,
    ui::{action, dialog, section},
};
use crossterm::event::KeyCode;
use npn_core::{
    swap::{units, SwapReceipt, SwapStatus},
    withdrawal::WithdrawalReceipt,
    EngineHandle,
};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    text::Line,
    widgets::{Block, Paragraph, Wrap},
    Frame,
};

#[derive(Default)]
pub struct WalletReceipts {
    swap: Option<SwapReceipt>,
    withdrawal: Option<WithdrawalReceipt>,
    unreadable: bool,
}
impl WalletReceipts {
    pub fn read(engine: &EngineHandle) -> Self {
        let swap = engine.swap.last_receipt();
        let withdrawal = engine.withdrawal.last_receipt();
        Self {
            unreadable: swap.is_err() || withdrawal.is_err(),
            swap: swap.ok().flatten(),
            withdrawal: withdrawal.ok().flatten(),
        }
    }
    pub fn orb_link(&self, shortcut: u8) -> Option<String> {
        match shortcut {
            6 => self.swap.as_ref().map(|r| r.signature.to_string()),
            7 => self.withdrawal.as_ref().map(|r| r.signature.to_string()),
            _ => None,
        }
        .map(|sig| format!("https://orbmarkets.io/tx/{sig}"))
    }
}
pub(super) fn status_name(status: SwapStatus) -> &'static str {
    match status {
        SwapStatus::Pending => tr("Pending"),
        SwapStatus::Finalized => tr("Finalized"),
        SwapStatus::Failed => tr("Failed"),
        SwapStatus::Expired => tr("Expired"),
    }
}
pub fn render(f: &mut Frame, area: Rect, app: &mut AppState) {
    let qr_width = app
        .qr_lines
        .first()
        .map_or(0, |row| row.chars().count() as u16);
    let qr_height = app.qr_lines.len() as u16;
    let (main, scan) = if qr_width > 0 && area.width >= qr_width + 35 && area.height >= qr_height {
        let [main, scan] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(qr_width)])
            .spacing(2)
            .areas(area);
        (main, Some(scan))
    } else if qr_width > 0 && area.width >= qr_width && area.height >= qr_height + 15 {
        let [main, scan] = Layout::vertical([Constraint::Length(14), Constraint::Fill(1)])
            .spacing(1)
            .areas(area);
        (main, Some(scan))
    } else {
        (area, None)
    };
    if let Some(scan) = scan.filter(|_| app.modal.is_none()) {
        let buffer = if scan.height >= qr_height + 2 {
            section(f, scan, tr("Scan to fund"))
        } else {
            scan
        };
        super::ui::render_qr(f, buffer, &app.qr_lines);
    }
    let area = section(f, main, tr("Operator Wallet"));
    let compact = area.width < 48;
    let roomy = area.height >= 21;
    let amount = |raw, decimals, ticker: &str| {
        if app.snapshot.balances_known {
            format!(
                "{} {ticker}",
                super::dashboard::grouped(&units(raw, decimals))
            )
        } else {
            super::app::balance_placeholder(&app.snapshot).to_owned()
        }
    };
    let sol = amount(app.snapshot.sol_lamports, 9, "SOL");
    let neiro = amount(app.snapshot.neiro_raw, 6, "NEIRO");
    let stacked_balances = area.width < 37
        || sol.len().max(neiro.len()) > usize::from(area.width.saturating_sub(1) / 2);
    let remote = app.snapshot.privy_wallet || app.snapshot.gcp_wallet;
    let link_rows = if area.width < (if remote { 35 } else { 49 }) {
        2
    } else {
        1
    };
    let address_height = (app.snapshot.pubkey.len() as u16)
        .div_ceil(area.width.max(1))
        .max(1);
    let [balances, actions, identity, latest] = Layout::vertical([
        Constraint::Length(if stacked_balances || roomy { 4 } else { 2 }),
        Constraint::Length(if compact { 2 } else { 1 }),
        Constraint::Length(address_height + 1 + link_rows + u16::from(roomy)),
        Constraint::Fill(1),
    ])
    .spacing(if roomy {
        2
    } else {
        u16::from(area.height >= 14)
    })
    .areas(area);
    let cards = if stacked_balances {
        Layout::vertical([Constraint::Fill(1); 2]).split(balances)
    } else {
        Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(1)
            .split(balances)
    };
    for (rect, label, value, color) in [
        (cards[0], tr("SOL balance"), sol, theme::SKY),
        (cards[1], tr("NEIRO balance"), neiro, theme::AMBER),
    ] {
        super::dashboard::metric(f, rect, label, &value, color, app.snapshot.balances_known);
    }
    let (fund, withdraw, swap) = if compact {
        let [top, swap] = Layout::vertical([Constraint::Length(1); 2]).areas(actions);
        let [fund, withdraw] = Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(1)
            .areas(top);
        (fund, withdraw, swap)
    } else {
        let [fund, withdraw, swap] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Fill(1),
            Constraint::Fill(2),
        ])
        .spacing(1)
        .areas(actions);
        (fund, withdraw, swap)
    };
    for (rect, key, label) in [
        (
            fund,
            'd',
            if usize::from(fund.width) >= tr("[d] Fund/QR").chars().count() {
                tr("[d] Fund/QR")
            } else {
                tr("[d] Fund")
            },
        ),
        (withdraw, 'x', tr("[x] Withdraw")),
        (
            swap,
            'w',
            if usize::from(swap.width) >= tr("[w] Swap NEIRO → SOL").chars().count() {
                tr("[w] Swap NEIRO → SOL")
            } else {
                tr("[w] Swap")
            },
        ),
    ] {
        action(
            f,
            rect,
            &mut app.hit,
            KeyCode::Char(key).into(),
            label,
            key == 'd',
        );
    }
    let [label, address, _, links] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(address_height),
        Constraint::Fill(1),
        Constraint::Length(link_rows),
    ])
    .areas(identity);
    f.render_widget(
        Paragraph::new(if app.snapshot.gcp_wallet {
            tr("Google Cloud KMS address")
        } else if app.snapshot.privy_wallet {
            tr("Privy operator address")
        } else {
            tr("Operator address")
        })
        .style(theme::muted_style()),
        label,
    );
    // Keep every character visible and avoid orphaning the last few digits.
    let key = app.snapshot.pubkey.as_str();
    let shown = if address_height == 2 && key.is_ascii() {
        let (first, last) = key.split_at(key.len().div_ceil(2));
        vec![Line::raw(first), Line::raw(last)]
    } else {
        vec![Line::raw(key)]
    };
    f.render_widget(
        Paragraph::new(shown)
            .wrap(Wrap { trim: false })
            .style(theme::strong()),
        address,
    );
    let [top, bottom] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(links);
    let mut parts = vec![Constraint::Length(16)];
    if !remote {
        parts.push(Constraint::Length(13));
    }
    if link_rows == 1 {
        parts.push(Constraint::Length(18));
    }
    parts.push(Constraint::Fill(1));
    let buttons = Layout::horizontal(parts).spacing(1).split(top);
    let copy = buttons[0];
    let manage = if link_rows == 1 {
        buttons[if remote { 1 } else { 2 }]
    } else {
        Rect {
            width: bottom.width.min(18),
            ..bottom
        }
    };
    action(
        f,
        manage,
        &mut app.hit,
        KeyCode::Char('m').into(),
        tr("[m] Manage wallets"),
        false,
    );
    action(
        f,
        copy,
        &mut app.hit,
        KeyCode::Char('c').into(),
        tr("[c] Copy address"),
        false,
    );
    if !remote {
        action(
            f,
            buttons[1],
            &mut app.hit,
            KeyCode::Char('v').into(),
            tr("[v] Recovery"),
            false,
        );
    }
    if latest.height < 2 {
        return;
    }
    let rows = section(f, latest, tr("Latest wallet receipts"));
    let mut y = rows.y;
    let entries = [
        app.receipts
            .swap
            .as_ref()
            .map(|r| (6, localized!("Swap · {} NEIRO", units(r.amount, 6)), r.status)),
        app.receipts.withdrawal.as_ref().map(|r| {
            (
                7,
                localized!("Withdrawal · {}", r.asset.format(r.amount)),
                r.status,
            )
        }),
    ];
    for (key, description, status) in entries.into_iter().flatten() {
        if y >= rows.bottom() {
            break;
        }
        let line = Rect::new(rows.x, y, rows.width, 1);
        let [detail, button] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(19)])
            .spacing(1)
            .areas(line);
        f.render_widget(
            Paragraph::new(format!("{description} · {}", status_name(status)))
                .style(theme::strong()),
            detail,
        );
        action(
            f,
            button,
            &mut app.hit,
            KeyCode::F(key).into(),
            if key == 6 {
                tr("[F6] Copy Orb link")
            } else {
                tr("[F7] Copy Orb link")
            },
            false,
        );
        y += 1;
    }
    let notice = if app.receipts.unreadable {
        tr("Could not read a saved receipt.")
    } else if y == rows.y {
        tr("No swaps or withdrawals yet.")
    } else {
        ""
    };
    if !notice.is_empty() && y < rows.bottom() {
        f.render_widget(
            Paragraph::new(notice).style(theme::muted_style()),
            Rect::new(rows.x, y, rows.width, 1),
        );
    }
}

pub fn receive(f: &mut Frame, area: Rect, address: &str, qr: &[String], hit: &mut Pointer) {
    use ratatui::widgets::Clear;
    let qw = qr.first().map_or(0, |r| r.chars().count() as u16);
    let qh = qr.len() as u16;
    let wide = area.width >= qw + 46;
    let width = area.width.min(if wide { qw + 53 } else { 82 });
    let height = area.height.min(if wide { qh + 3 } else { qh + 5 });
    let panel = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let inner =
        if panel.height >= qh + 2 && panel.width >= qw + 2 || qh > panel.height || qw > panel.width
        {
            dialog(f, panel, tr("Fund SOL / receive NEIRO"))
        } else {
            f.render_widget(Clear, panel);
            f.render_widget(Block::default().style(theme::panel_style()), panel);
            panel
        };
    let address_rows = (address.len() as u16).div_ceil(inner.width.max(1));
    let side_details = inner.width >= qw + 13;
    let stacked_details = inner.height >= qh + address_rows + 1;
    let can_scan =
        qw > 0 && inner.width >= qw && inner.height >= qh && (side_details || stacked_details);
    let (code, details) = if can_scan
        && inner.width >= qw + 13
        && (inner.width >= qw + address.len() as u16 + 1 || inner.height < qh + 3)
    {
        let [code, details] = Layout::horizontal([Constraint::Length(qw), Constraint::Fill(1)])
            .spacing(1)
            .areas(inner);
        (Some(code), details)
    } else if can_scan {
        let [code, details] =
            Layout::vertical([Constraint::Length(qh), Constraint::Fill(1)]).areas(inner);
        (Some(code), details)
    } else {
        (None, inner)
    };
    if let Some(code) = code {
        super::ui::render_qr(f, code, qr);
    }
    if details.is_empty() {
        return;
    }
    let controls_height = if details.width >= 24 { 1 } else { 2 };
    let details = if details.width >= 48 && details.height > 10 {
        details.inner(ratatui::layout::Margin {
            horizontal: 1,
            vertical: (details.height - 10) / 2,
        })
    } else {
        details
    };
    let [body, controls] =
        Layout::vertical([Constraint::Fill(1), Constraint::Length(controls_height)]).areas(details);
    let mut lines = vec![];
    if body.height >= 8 {
        lines.extend([
            Line::styled(
                if details.width < 23 {
                    tr("Fund SOL")
                } else {
                    tr("Receive SOL or NEIRO")
                },
                theme::strong(),
            ),
            Line::styled(tr("Solana mainnet"), theme::sky_bold()),
            Line::from(""),
        ]);
    }
    if body.height > (address.len() as u16).div_ceil(body.width.max(1)) {
        lines.push(Line::styled(
            if details.width < 18 {
                tr("Address")
            } else {
                tr("Operator address")
            },
            theme::muted_style(),
        ));
    }
    lines.push(Line::styled(address, theme::strong()));
    if !can_scan {
        lines.push(Line::from(""));
        lines.push(Line::from(if qw == 0 {
            tr("QR unavailable. Copy the address.").into()
        } else {
            localized!("QR needs {qw} columns × {qh} rows. Copy the address or enlarge the terminal.", qw, qh)
        }));
    }
    let info = Paragraph::new(lines).wrap(Wrap { trim: false });
    f.render_widget(
        if body.width >= address.len() as u16 && body.height < 8 {
            info.centered()
        } else {
            info
        },
        body,
    );
    let [copy, close] = if controls_height == 1 {
        Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(1)
            .areas(controls)
    } else {
        Layout::vertical([Constraint::Length(1); 2]).areas(controls)
    };
    action(f, copy, hit, KeyCode::Char('c').into(), tr("[c] Copy"), true);
    action(f, close, hit, KeyCode::Esc.into(), tr("[esc] Close"), false);
}

pub fn recovery(
    f: &mut Frame,
    area: Rect,
    has_words: bool,
    backed_up: bool,
    address: &str,
    hit: &mut Pointer,
) {
    let width = area.width.min(51);
    let height = area.height.min(if has_words { 12 } else { 11 });
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + (area.height - height) / 2,
        width,
        height,
    );
    let inner = dialog(f, rect, tr("Wallet recovery"));
    let [status, operations, back] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(inner);
    let status_text = if backed_up {
        tr("Encrypted backup saved")
    } else if has_words {
        tr("No recorded backup")
    } else {
        tr("Raw-key wallet")
    };
    f.render_widget(
        Paragraph::new(format!("{address}\n{status_text}")).style(theme::muted_style()),
        status,
    );
    let mut y = operations.y;
    for (key, label) in [
        ('s', tr("[s] Show recovery phrase")),
        ('b', tr("[b] Export encrypted backup")),
        ('k', tr("[k] Show private key")),
        ('i', tr("[i] Verify recovery")),
    ] {
        if (key == 's' && !has_words) || y >= operations.bottom() {
            continue;
        }
        action(
            f,
            Rect::new(operations.x, y, operations.width, 1),
            hit,
            KeyCode::Char(key).into(),
            label,
            false,
        );
        y += 1;
    }
    action(f, back, hit, KeyCode::Esc.into(), tr("[esc] Close"), false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use npn_core::OperatorConfig;
    use ratatui::{backend::TestBackend, Terminal};
    use serde_json::json;

    #[test]
    fn both_local_receipts_show_copy_actions_and_full_orb_links_after_dialogs_close() {
        let swap_sig = "1".repeat(64);
        // Both valid 64-byte base58 signatures are synthetic.
        let withdraw_sig = format!("{}2", "1".repeat(63));
        let mut withdrawal_bytes = vec![0u8; 64];
        withdrawal_bytes[63] = 1;
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        let swap:SwapReceipt = serde_json::from_value(json!({"amount":1234567,"minimum":123,"signature":vec![0u8;64],"status":"Pending","expiry":99})).unwrap();
        let withdrawal: WithdrawalReceipt = serde_json::from_value(
            json!({"amount":7654321,"asset":"Neiro","recipient":vec![1u8;32],
            "signature":withdrawal_bytes,"status":"Finalized","expiry":99}),
        )
        .unwrap();
        app.receipts = WalletReceipts {
            swap: Some(swap),
            withdrawal: Some(withdrawal),
            unreadable: false,
        };
        assert_eq!(
            app.receipts.orb_link(6).unwrap(),
            format!("https://orbmarkets.io/tx/{swap_sig}")
        );
        assert_eq!(
            app.receipts.orb_link(7).unwrap(),
            format!("https://orbmarkets.io/tx/{withdraw_sig}")
        );
        for (width, height) in [(52, 14), (80, 18), (95, 31)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| render(f, f.area(), &mut app)).unwrap();
            let text = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            for label in [
                "1.234567 NEIRO",
                "7.654321 NEIRO",
                "[F6] Copy Orb link",
                "[F7] Copy Orb link",
            ] {
                assert!(text.contains(label), "{label} missing at {width}x{height}");
            }
        }
    }
}
