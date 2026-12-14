use crate::language::tr;
use super::{
    app::{format_ago, short_addr, ActivityFilter, AppState},
    pointer::HitAction,
    theme,
    ui::{action, format_units, render_onboarding_steps, rows_of},
};
use crossterm::event::KeyCode;
use npn_core::{ActivityItem, ActivityKind, EngineSnapshot};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Cell, LineGauge, Padding, Paragraph, Row, Table, Wrap},
    Frame,
};

pub(super) fn overview(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if area.is_empty() {
        return;
    }
    let setup = app.snapshot.balances_known && !app.snapshot.listed_on_chain;
    let roomy = area.width >= 76 && area.height >= 17;
    let tall = roomy && area.height >= 23;
    let show_telemetry = roomy && area.height >= 20;
    let [onboard, totals, endpoint, telemetry, latency, _gap, activity] = Layout::vertical([
        Constraint::Length(if setup { 2 + u16::from(tall) } else { 0 }),
        Constraint::Length(if tall {
            5
        } else if roomy {
            4
        } else {
            3
        }),
        Constraint::Length(if roomy { 2 } else { 1 }),
        Constraint::Length(if show_telemetry { 4 } else { 0 }),
        Constraint::Length(if roomy && app.snapshot.latency_history.len() >= 4 {
            if tall {
                4
            } else {
                3
            }
        } else if area.width < 64 && app.snapshot.latency_history.len() > 1 {
            2
        } else {
            1
        }),
        Constraint::Length(u16::from(area.height >= 15)),
        Constraint::Fill(1),
    ])
    .areas(area);
    if setup {
        render_onboarding_steps(frame, onboard, app);
    }
    metrics(frame, totals, &app.snapshot);
    public_url(frame, endpoint, app);
    if show_telemetry {
        telemetry_strip(frame, telemetry, app);
    }
    response_time(frame, latency, &app.snapshot);
    recent(frame, activity, app);
}

fn metrics(frame: &mut Frame, area: Rect, snapshot: &EngineSnapshot) {
    let balance = |raw, places| {
        if snapshot.balances_known {
            grouped(&format_units(raw, places))
        } else {
            super::app::balance_placeholder(snapshot).into()
        }
    };
    let sol = balance(snapshot.sol_lamports, 9);
    let neiro = balance(snapshot.neiro_raw, 6);
    let earned = grouped(&format_units(snapshot.neiro_earned_raw, 6));
    let paid = grouped(&snapshot.tips_served.to_string());
    if area.width < 42 {
        let [wallet, lifetime] = Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(1)
            .areas(area);
        for (rect, title, rows) in [
            (
                wallet,
                if snapshot.wallet_feed_offline {
                    tr("Wallet · offline")
                } else {
                    tr("Wallet")
                },
                [(sol.as_str(), "SOL"), (neiro.as_str(), "NEIRO")],
            ),
            (
                lifetime,
                fees_heading(snapshot.fee_history, lifetime.width),
                [
                    (earned.as_str(), tr("NEIRO earned")),
                    (paid.as_str(), tr("payments")),
                ],
            ),
        ] {
            heading(frame, rect, title);
            for (i, (value, label)) in rows.into_iter().enumerate() {
                let row =
                    Rect::new(rect.x, rect.y + i as u16 + 1, rect.width, 1).intersection(rect);
                frame.render_widget(
                    Paragraph::new(Line::from(vec![
                        Span::styled(value, theme::strong()),
                        Span::styled(format!(" {label}"), theme::muted_style()),
                    ])),
                    row,
                );
            }
        }
        return;
    }
    // Two pairs of equally weighted figures on desktop. Keep the compact
    // summary for narrow terminals where separate fee tiles would truncate.
    let gap = if area.width >= 96 { 2 } else { 1 };
    let card_width = (sol.len().max(neiro.len()) as u16 + 2).max(14);
    let preferred = (area.width - gap) / 2;
    let left = preferred.max(card_width * 2 + 1).min(area.width - gap - 20);
    let [wallet, lifetime] = Layout::horizontal([Constraint::Length(left), Constraint::Fill(1)])
        .spacing(gap)
        .areas(area);
    heading(
        frame,
        wallet,
        if snapshot.wallet_feed_offline {
            if wallet.width >= 30 {
                tr("Wallet balances · reconnecting")
            } else {
                tr("Wallet · reconnecting")
            }
        } else {
            tr("Wallet balances")
        },
    );
    heading(
        frame,
        lifetime,
        fees_heading(snapshot.fee_history, lifetime.width),
    );
    let tiles = |group: Rect| {
        let body = Rect::new(
            group.x,
            group.y + 1,
            group.width,
            if group.height >= 5 {
                4
            } else {
                group.height.saturating_sub(1).min(2)
            },
        );
        Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(1)
            .areas(body)
    };
    let [a, b] = tiles(wallet);
    metric(frame, a, "SOL", &sol, theme::SKY, snapshot.balances_known);
    metric(
        frame,
        b,
        "NEIRO",
        &neiro,
        theme::AMBER,
        snapshot.balances_known,
    );
    let payments = if snapshot.tips_served == 1 {
        tr("Payment")
    } else {
        tr("Payments")
    };
    if lifetime.width >= 32 {
        let [a, b] = tiles(lifetime);
        metric(frame, a, tr("NEIRO earned"), &earned, theme::EMERALD, true);
        metric(
            frame,
            b,
            if b.width >= 22 {
                if snapshot.tips_served == 1 {
                    tr("Confirmed payment")
                } else {
                    tr("Confirmed payments")
                }
            } else {
                payments
            },
            &paid,
            theme::TEXT,
            true,
        );
    } else {
        for (i, (value, label)) in [(earned, tr("NEIRO earned")), (paid, payments)]
            .into_iter()
            .enumerate()
        {
            let row = Rect::new(lifetime.x, lifetime.y + 1 + i as u16, lifetime.width, 1)
                .intersection(lifetime);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(value, theme::strong()),
                    Span::styled(format!(" {label}"), theme::muted_style()),
                ])),
                row,
            );
        }
    }
}

pub(super) fn metric(
    frame: &mut Frame,
    area: Rect,
    label: &str,
    value: &str,
    color: ratatui::style::Color,
    known: bool,
) {
    if area.is_empty() {
        return;
    }
    let style = if known {
        theme::strong().fg(color)
    } else {
        theme::muted_style()
    };
    if area.height >= 4 && area.width >= 14 {
        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::border_style())
            .padding(Padding::horizontal(1))
            .style(theme::panel_style());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let shown = end_ellipsis(value, inner.width.into());
        let lines = vec![
            Line::from(vec![
                Span::styled(label, theme::muted_style()),
                Span::styled(" ●", Style::default().fg(color)),
            ]),
            Line::styled(shown, style),
        ];
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }
    let pad = (area.width as usize)
        .saturating_sub(value.len().max(label.len()))
        .min(if area.width >= 22 { 2 } else { 1 }) as u16;
    let card = Block::default()
        .borders(Borders::LEFT)
        .border_style(Style::default().fg(if known { color } else { theme::palette().border }))
        .style(theme::panel_style());
    frame.render_widget(card, area);
    let body = Rect::new(
        area.x + pad.max(1),
        area.y + area.height.saturating_sub(2) / 2,
        area.width.saturating_sub(pad.max(1)),
        area.height.min(2),
    );
    let shown = end_ellipsis(value, body.width.into());
    let mut lines = vec![];
    if body.height > 1 {
        lines.push(Line::styled(label, theme::muted_style()));
    }
    lines.push(Line::styled(shown, style));
    frame.render_widget(Paragraph::new(lines), body);
}

fn telemetry_strip(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if area.height < 3 || area.width < 60 {
        return;
    }
    let p = theme::palette();
    let card_area = rows_of(area, 3);
    let [runway_box, tpu_box] = Layout::horizontal([Constraint::Fill(1), Constraint::Fill(1)])
        .spacing(2)
        .areas(card_area);

    // Left: SOL Runway Gauge + quick [w] Swap
    let runway_block = Block::default()
        .title(Span::styled(" SOL Runway ", theme::muted_style()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::border_style())
        .padding(Padding::horizontal(1))
        .style(theme::panel_style());
    let r_inner = runway_block.inner(runway_box);
    frame.render_widget(runway_block, runway_box);

    let show_swap = app.snapshot.balances_known && app.snapshot.neiro_raw > 0 && r_inner.width >= 26;
    let [gauge_area, swap_btn] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(if show_swap { 10 } else { 0 }),
    ])
    .spacing(u16::from(show_swap))
    .areas(r_inner);

    let sol = app.snapshot.sol_lamports;
    let est_txs = sol / 10_000;
    let ratio = (sol as f64 / 20_000_000.0).clamp(0.0, 1.0); // 0.02 SOL = full bar
    let (label, color) = if !app.snapshot.balances_known {
        ("Syncing…".to_string(), p.muted)
    } else if sol < 1_200_000 {
        ("0-SOL rescue ready ".to_string(), p.violet)
    } else if sol < 5_000_000 {
        (format!("~{est_txs} txs · low "), p.amber)
    } else {
        (format!("~{est_txs} txs "), p.emerald)
    };
    frame.render_widget(
        LineGauge::default()
            .ratio(ratio)
            .label(Span::styled(label, Style::default().fg(color)))
            .filled_style(Style::default().fg(color))
            .unfilled_style(theme::border_style()),
        gauge_area,
    );
    if show_swap {
        action(
            frame,
            swap_btn,
            &mut app.hit,
            KeyCode::Char('w').into(),
            "[w] Swap",
            sol < 5_000_000,
        );
    }

    // Right: Direct-to-TPU QUIC Telemetry
    let tpu_block = Block::default()
        .title(Span::styled(" ⚡ Direct-to-TPU (QUIC) ", theme::violet_bold()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::border_style())
        .padding(Padding::horizontal(1))
        .style(theme::panel_style());
    let t_inner = tpu_block.inner(tpu_box);
    frame.render_widget(tpu_block, tpu_box);

    let tpu_line = match &app.snapshot.tpu_stats {
        Some(t) if t.enabled && t.ready => {
            let mut spans = vec![Span::styled("● Ready", theme::accent_bold())];
            if t.tpu_attempts > 0 {
                let pct = (t.tpu_landed * 100) / t.tpu_attempts.max(1);
                spans.push(Span::styled(
                    format!(" · {pct}% ({}/{})", t.tpu_landed, t.tpu_attempts),
                    theme::strong(),
                ));
            } else {
                spans.push(Span::styled(" · 4-leader fanout", theme::muted_style()));
            }
            if let Some(ms) = t.last_land_ms {
                spans.push(Span::styled(" · ", theme::muted_style()));
                spans.push(Span::styled(format!("{ms}ms"), theme::latency_style(ms)));
            }
            if t.rpc_fallbacks > 0 {
                spans.push(Span::styled(
                    format!(" · {} fb", t.rpc_fallbacks),
                    theme::amber_bold(),
                ));
            }
            Line::from(spans)
        }
        Some(t) if t.enabled => Line::from(vec![
            Span::styled(
                format!("{} Warming QUIC leader sockets…", theme::spinner(app.frame_tick)),
                theme::sky_bold(),
            ),
        ]),
        _ if app.snapshot.direct_tpu => Line::styled("● Enabled · standby", theme::sky_bold()),
        _ => Line::styled("○ Off (RPC-only mode)", theme::muted_style()),
    };
    frame.render_widget(Paragraph::new(tpu_line), t_inner);
}

fn fees_heading(status: npn_core::activity::FeeHistoryStatus, width: u16) -> &'static str {
    use npn_core::activity::FeeHistoryStatus::*;
    match status {
        Checking if width >= 24 => tr("Checking older receipts"),
        Checking => tr("Checking receipts"),
        Partial if width >= 32 => tr("Confirmed fees · partial history"),
        Partial => tr("Fees · partial"),
        Ready if width >= 36 => tr("Confirmed NEIRO fees · this device"),
        Ready if width >= 20 => tr("Confirmed NEIRO fees"),
        Ready => tr("Recorded fees"),
    }
}

pub(super) fn grouped(value: &str) -> String {
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let mut out = String::new();
    for (i, digit) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(digit);
    }
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    out
}

fn end_ellipsis(value: &str, width: usize) -> String {
    if value.chars().count() <= width {
        return value.to_owned();
    }
    if width == 0 {
        return String::new();
    }
    format!("{}…", value.chars().take(width - 1).collect::<String>())
}

fn public_url(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let label = if app.snapshot.listed_on_chain {
        tr("Listed")
    } else if app.snapshot.listing_exists {
        tr("Update listing")
    } else if app.snapshot.balances_known {
        tr("Unlisted")
    } else if app.snapshot.status == npn_core::EngineStatus::Starting
        && app.snapshot.last_error.is_none()
    {
        tr("Checking listing")
    } else {
        tr("Listing unknown")
    };
    let [description, button] = Layout::horizontal([Constraint::Fill(1), Constraint::Length(12)])
        .spacing(1)
        .areas(rows_of(area, 1));
    let address = reqwest::Url::parse(&app.snapshot.relay_url)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?;
            let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
            Some(format!("{host}{port}"))
        });
    let available = (description.width as usize).saturating_sub(label.len() + 3);
    let line = Line::from(vec![
        Span::styled(
            label,
            if app.snapshot.listed_on_chain {
                theme::accent_bold()
            } else {
                theme::muted_style()
            },
        ),
        Span::raw("   "),
        Span::styled(
            end_ellipsis(address.as_deref().unwrap_or(""), available),
            theme::strong(),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), description);
    if address.is_some() {
        action(
            frame,
            button,
            &mut app.hit,
            KeyCode::Char('y').into(),
            tr("[y] Copy URL"),
            false,
        );
    }
}

fn response_time(frame: &mut Frame, area: Rect, snapshot: &EngineSnapshot) {
    if area.is_empty() {
        return;
    }
    let history = &snapshot.latency_history;
    let Some(last) = history.last() else {
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(tr("Response time"), theme::strong()),
                Span::styled(tr("   No samples yet"), theme::muted_style()),
            ])),
            area,
        );
        return;
    };
    let mut line = vec![
        Span::styled(tr("Response time"), theme::strong()),
        Span::styled(format!("   {last} ms"), theme::sky_bold()),
    ];
    if history.len() == 1 {
        line.push(Span::styled(tr(" · 1 sample"), theme::muted_style()));
        frame.render_widget(Paragraph::new(Line::from(line)), area);
        return;
    }
    line.push(Span::styled(tr(" latest"), theme::muted_style()));
    let low = *history.iter().min().unwrap();
    let high = *history.iter().max().unwrap();
    let range = if low == high {
        String::new()
    } else {
        format!("{low}–{high} ms · ")
    };
    let caption = localized!("{range}{} samples", range, history.len());
    let prefix = Line::from(line);
    if area.height >= 3 && low != high {
        let [summary, chart, stats] = Layout::horizontal([
            Constraint::Length(19),
            Constraint::Fill(1),
            Constraint::Length(20),
        ])
        .spacing(2)
        .areas(area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(tr("Response time"), theme::strong()),
                Line::from(vec![
                    Span::styled(format!("{last} ms"), theme::sky_bold()),
                    Span::styled(tr(" latest"), theme::muted_style()),
                ]),
            ]),
            summary,
        );
        let metric_line = |title: &str, value: u64| {
            Line::from(vec![
                Span::styled(format!("{title:<8}"), theme::muted_style()),
                Span::styled(format!("{value:>6} ms"), theme::strong()),
            ])
        };
        frame.render_widget(
            Paragraph::new(vec![
                metric_line(tr("Median"), snapshot.median_latency_ms),
                metric_line(tr("Peak"), high),
            ])
            .right_aligned(),
            stats,
        );
        // Group contiguous samples only when necessary. Use the actual range
        // and preserve peaks, leaving empty space for short histories.
        let n = history.len().min(chart.width as usize);
        let series = latency_peaks(history, n);
        let height = area.height - 1;
        let steps = u64::from(height) * 8;
        let stride = (chart.width as usize / n).clamp(1, 4);
        let mut scaled = Vec::with_capacity(n * stride);
        for v in series {
            let units =
                1 + (u128::from(v - low) * u128::from(steps - 1) / u128::from(high - low)) as u64;
            scaled.extend(std::iter::repeat_n(units, stride.saturating_sub(1).max(1)));
            if stride > 1 {
                scaled.push(0);
            }
        }
        let plot = Rect::new(chart.x, chart.y, scaled.len() as u16, height);
        let spark_color = theme::latency_style(*last)
            .fg
            .unwrap_or_else(|| theme::palette().sky);
        frame.render_widget(
            ratatui::widgets::Sparkline::default()
                .data(&scaled)
                .max(steps)
                .style(Style::default().fg(spark_color)),
            plot,
        );
        frame.render_widget(
            Paragraph::new(caption).style(theme::muted_style()),
            Rect::new(chart.x, chart.bottom() - 1, chart.width, 1),
        );
        return;
    }
    let budget = if area.height >= 2 {
        area.width as usize
    } else {
        (area.width as usize).saturating_sub(prefix.width() + 3)
    };
    let chart_width = budget
        .saturating_sub(caption.chars().count() + 2)
        .min(24)
        .min(history.len());
    let mut trend = Vec::new();
    if chart_width >= 4 && low != high {
        let levels = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
        let bars: String = latency_peaks(history, chart_width)
            .iter()
            .map(|&v| levels[(u128::from(v - low) * 7 / u128::from(high - low)) as usize])
            .collect();
        trend.push(Span::styled(format!("{bars}  "), theme::sky_bold()));
    }
    trend.push(Span::styled(caption, theme::muted_style()));
    if area.height >= 2 {
        frame.render_widget(Paragraph::new(vec![prefix, Line::from(trend)]), area);
    } else {
        let mut line = prefix.spans;
        line.push(Span::raw("   "));
        line.extend(trend);
        frame.render_widget(Paragraph::new(Line::from(line)), area);
    }
}

fn latency_peaks(history: &[u64], n: usize) -> Vec<u64> {
    (0..n)
        .map(|i| {
            let start = i * history.len() / n;
            let end = (i + 1) * history.len() / n;
            *history[start..end].iter().max().unwrap()
        })
        .collect()
}

fn heading(frame: &mut Frame, area: Rect, label: &str) {
    frame.render_widget(
        Block::default()
            .borders(Borders::TOP)
            .border_style(theme::border_style())
            .title(Span::styled(format!("{label} "), theme::strong())),
        rows_of(area, 1),
    );
}

fn recent(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let [title, body] = Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(area);
    let [label, button] =
        Layout::horizontal([Constraint::Fill(1), Constraint::Length(12)]).areas(title);
    heading(frame, label, tr("Recent activity"));
    action(
        frame,
        button,
        &mut app.hit,
        KeyCode::Char('2').into(),
        tr("[2] View all"),
        false,
    );
    ledger(
        frame,
        body,
        app.snapshot.recent_activity.iter().take(6),
        ActivityFilter::All,
        false,
        None,
        None,
    );
}

pub(super) fn activity(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let [controls, heading_row, body] = Layout::vertical([
        Constraint::Length(if area.height >= 12 { 2 } else { 1 }),
        Constraint::Length(1),
        Constraint::Fill(1),
    ])
    .areas(area);
    let [filters, count] =
        Layout::horizontal([Constraint::Length(34.min(area.width)), Constraint::Fill(1)])
            .areas(rows_of(controls, 1));
    let chip = Layout::horizontal([
        Constraint::Length(8),
        Constraint::Fill(1),
        Constraint::Fill(1),
    ])
    .spacing(1)
    .split(filters);
    for (i, filter) in [
        ActivityFilter::All,
        ActivityFilter::Payments,
        ActivityFilter::Quotes,
    ]
    .into_iter()
    .enumerate()
    {
        let active = filter == app.activity_filter;
        let label = if active {
            format!("• {}", filter.label())
        } else {
            filter.label().to_owned()
        };
        action(
            frame,
            chip[i],
            &mut app.hit,
            HitAction::Filter(filter),
            &label,
            active,
        );
    }
    heading(frame, heading_row, tr("Client activity"));
    let filtered: Vec<ActivityItem> = app.filtered_activity().into_iter().cloned().collect();
    let total = filtered.len();
    let selected = if total == 0 {
        0
    } else {
        app.activity_selected.min(total - 1)
    };
    app.activity_selected = selected;

    let shown = usize::from(body.height.saturating_sub(1));
    let mut offset = app
        .activity_scroll
        .min(total.saturating_sub(shown.max(1)));
    if shown > 0 {
        if selected < offset {
            offset = selected;
        } else if selected >= offset + shown {
            offset = selected + 1 - shown;
        }
    }
    if count.width >= 8 {
        let indicator = if total > shown && shown > 0 {
            localized!("{}–{} of {}",
                offset + 1,
                (offset + shown).min(total),
                total
            )
        } else {
            format!(
                "{} {}",
                total,
                if total == 1 {
                    tr("event")
                } else {
                    tr("events")
                }
            )
        };
        frame.render_widget(
            Paragraph::new(indicator)
                .right_aligned()
                .style(theme::muted_style()),
            count,
        );
    }

    let split = body.width >= 92 && total > 0 && body.height >= 7;
    if split {
        let [table_area, inspector_area] = Layout::horizontal([
            Constraint::Percentage(62),
            Constraint::Percentage(38),
        ])
        .spacing(2)
        .areas(body);
        let picked = filtered.get(selected).cloned();
        let filter_kind = app.activity_filter;
        ledger(
            frame,
            table_area,
            filtered.iter().skip(offset),
            filter_kind,
            true,
            Some((offset, selected)),
            Some(&mut app.hit),
        );
        if let Some(item) = picked {
            render_inspector(frame, inspector_area, &item, &mut app.hit);
        }
    } else {
        let filter_kind = app.activity_filter;
        ledger(
            frame,
            body,
            filtered.iter().skip(offset),
            filter_kind,
            true,
            if total > 0 { Some((offset, selected)) } else { None },
            Some(&mut app.hit),
        );
    }
    app.activity_scroll = offset;
}

fn render_inspector(
    frame: &mut Frame,
    area: Rect,
    item: &ActivityItem,
    hit: &mut super::pointer::Pointer,
) {
    let p = theme::palette();
    let (badge, accent) = match item.kind {
        ActivityKind::Payment if item.status == "Confirmed" => ("✓ Payment · Confirmed", p.emerald),
        ActivityKind::Payment => ("◌ Payment · Pending", p.amber),
        ActivityKind::Quote => ("◆ Fee Quote", p.sky),
        ActivityKind::Failed => ("✕ Failed Request", p.rose),
    };
    let block = Block::default()
        .title(Span::styled(" Inspector ", theme::strong()))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(accent))
        .padding(Padding::new(2, 2, 1, 1))
        .style(theme::panel_style());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height < 4 || inner.width < 16 {
        return;
    }

    let has_sig = item.signature.is_some();
    let [details, btns] = Layout::vertical([
        Constraint::Fill(1),
        Constraint::Length(if has_sig { 1 } else { 0 }),
    ])
    .areas(inner);

    let mut lines = vec![
        Line::styled(badge, Style::default().fg(accent).add_modifier(Modifier::BOLD)),
        Line::from(""),
        Line::from(vec![
            Span::styled("Summary  ", theme::muted_style()),
            Span::styled(request_summary(item), theme::strong()),
        ]),
        Line::from(vec![
            Span::styled("Method   ", theme::muted_style()),
            Span::styled(item.method.as_str(), theme::sky_bold()),
        ]),
        Line::from(vec![
            Span::styled("Latency  ", theme::muted_style()),
            Span::styled(format!("{} ms", item.latency_ms), theme::latency_style(item.latency_ms)),
            Span::styled(format!("  ·  {}", format_ago(item.timestamp_secs)), theme::muted_style()),
        ]),
    ];
    if let Some(raw) = item.fee_neiro_raw {
        lines.push(Line::from(vec![
            Span::styled("Fee      ", theme::muted_style()),
            Span::styled(
                format!("+{} NEIRO", grouped(&format_units(raw, 6))),
                theme::accent_bold(),
            ),
        ]));
    }
    if let Some(lamports) = item.fee_lamports {
        lines.push(Line::from(vec![
            Span::styled("Gas      ", theme::muted_style()),
            Span::styled(format!("{} SOL", format_units(lamports, 9)), theme::muted_style()),
        ]));
    }
    if let Some(sig) = &item.signature {
        lines.push(Line::from(vec![
            Span::styled("Signature ", theme::muted_style()),
            Span::styled(short_addr(sig), theme::sky_bold()),
        ]));
    }
    if let Some(err) = item.error_code {
        lines.push(Line::from(vec![
            Span::styled("Error    ", theme::muted_style()),
            Span::styled(format!("code {err}"), theme::rose_bold()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), details);

    if has_sig && !btns.is_empty() {
        let [open_btn, copy_btn] = Layout::horizontal([Constraint::Fill(1); 2])
            .spacing(1)
            .areas(btns);
        action(frame, open_btn, hit, KeyCode::Char('o').into(), "[o] Open Orb", true);
        action(frame, copy_btn, hit, KeyCode::Char('c').into(), "[c] Copy sig", false);
    }
}

fn request_summary(item: &ActivityItem) -> &str {
    if !item.purpose.is_empty() {
        return &item.purpose;
    }
    match item.method.as_str() {
        "signAndSendTransaction" => tr("Submitted transaction"),
        "signTransaction" => tr("Transaction signing"),
        "estimateTransactionFee" => tr("Transaction fee estimate"),
        _ => tr("Transaction"),
    }
}

fn ledger<'a>(
    frame: &mut Frame,
    area: Rect,
    items: impl Iterator<Item = &'a ActivityItem>,
    filter: ActivityFilter,
    detailed: bool,
    selection: Option<(usize, usize)>,
    mut hit: Option<&mut super::pointer::Pointer>,
) {
    if area.is_empty() {
        return;
    }
    let visible: Vec<_> = items
        .take(usize::from(area.height.saturating_sub(1).max(1)))
        .collect();
    if visible.is_empty() {
        let message = match filter {
            ActivityFilter::All => tr("No client payments or quotes yet."),
            ActivityFilter::Payments => tr("No client payments yet."),
            ActivityFilter::Quotes => tr("No client quotes yet."),
        };
        let empty = if area.height >= 4 {
            Rect {
                y: area.y + 1,
                height: 1,
                ..area
            }
        } else {
            rows_of(area, 1)
        };
        frame.render_widget(
            Paragraph::new(message)
                .style(theme::muted_style().bg(theme::STRIPE))
                .centered(),
            empty,
        );
        return;
    }
    let w = area.width;
    // Keep transaction purpose readable. Extra columns become available only when there is room.
    let status = w >= 64;
    let latency = w >= 85;
    let receipt = detailed && w >= 107 && visible.iter().any(|e| e.signature.is_some());
    let time = w >= 46;
    let fee_width = visible
        .iter()
        .filter_map(|row| row.fee_neiro_raw)
        .map(|raw| grouped(&format_units(raw, 6)).len() as u16)
        .max()
        .unwrap_or(0)
        .clamp(if w >= 64 { 12 } else { 7 }, (w / 4).max(12));
    let mut widths = vec![
        Constraint::Length(if w >= 45 { 9 } else { 7 }),
        Constraint::Fill(1),
        Constraint::Length(fee_width),
    ];
    let mut labels = vec![
        Cell::from(tr("Event")),
        Cell::from(tr("Transaction")),
        Cell::from(Line::raw(if w >= 64 { tr("Fee (NEIRO)") } else { "NEIRO" }).right_aligned()),
    ];
    if status {
        widths.push(Constraint::Length(10));
        labels.push(Cell::from(tr("Status")));
    }
    if latency {
        widths.push(Constraint::Length(9));
        labels.push(Cell::from(tr("Latency")));
    }
    if receipt {
        widths.push(Constraint::Length(12));
        labels.push(Cell::from(tr("Signature")));
    }
    if time {
        widths.push(Constraint::Length(if crate::language::effective() == crate::language::Language::English { 7 } else { 12 }));
        labels.push(Cell::from(tr("Time")));
    }
    let header_rows = u16::from(area.height > 1);
    let p = theme::palette();
    let rows = visible.into_iter().enumerate().map(|(i, event)| {
        let abs_idx = selection.map_or(i, |(off, _)| off + i);
        let is_selected = selection.is_some_and(|(_, sel)| sel == abs_idx);
        if let Some(pointer) = hit.as_deref_mut() {
            let row_y = area.y + header_rows + i as u16;
            if row_y < area.bottom() {
                pointer.bind(Rect::new(area.x, row_y, area.width, 1), HitAction::ActivityRow(abs_idx));
            }
        }
        let (kind, accent) = match event.kind {
            ActivityKind::Payment => (tr("Payment"), theme::accent_bold()),
            ActivityKind::Quote => (tr("Quote"), theme::sky_bold()),
            ActivityKind::Failed => (tr("Failed"), theme::rose_bold()),
        };
        let label = if !status && event.kind == ActivityKind::Payment && event.status == "Pending" {
            tr("Pending")
        } else {
            kind
        };
        let label_text = if is_selected {
            format!("▸ {label}")
        } else {
            label.to_string()
        };
        let mut cells = vec![
            Cell::from(label_text).style(accent),
            Cell::from(request_summary(event)),
            Cell::from(
                Line::raw(
                    event
                        .fee_neiro_raw
                        .map(|raw| {
                            end_ellipsis(&grouped(&format_units(raw, 6)), fee_width as usize)
                        })
                        .unwrap_or_else(|| "—".into()),
                )
                .right_aligned(),
            ),
        ];
        if status {
            cells.push(Cell::from(match event.status.as_str() {
                "Confirmed" => tr("Confirmed"), "Pending" => tr("Pending"),
                "Failed" => tr("Failed"), "Quoted" => tr("Quoted"),
                other => other,
            }));
        }
        if latency {
            cells.push(
                Cell::from(format!("{} ms", event.latency_ms))
                    .style(theme::latency_style(event.latency_ms)),
            );
        }
        if receipt {
            cells.push(
                Cell::from(
                    event
                        .signature
                        .as_deref()
                        .map(short_addr)
                        .unwrap_or_default(),
                )
                .style(theme::muted_style()),
            );
        }
        if time {
            cells.push(Cell::from(format_ago(event.timestamp_secs)).style(theme::muted_style()));
        }
        Row::new(cells).style(if is_selected {
            theme::control()
        } else if i % 2 == 0 {
            theme::bg_style()
        } else {
            theme::bg_style().bg(p.stripe)
        })
    });
    let table = Table::new(rows, widths)
        .column_spacing(if w >= 76 { 2 } else { 1 })
        .style(theme::bg_style());
    let table = if area.height > 1 {
        table.header(
            Row::new(labels).style(
                theme::muted_style()
                    .bg(theme::CONTROL)
                    .add_modifier(Modifier::BOLD),
            ),
        )
    } else {
        table
    };
    frame.render_widget(table, area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use npn_core::OperatorConfig;
    use ratatui::{backend::TestBackend, Terminal};

    fn screen(app: &mut AppState, w: u16, h: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|frame| super::super::ui::render(frame, app))
            .unwrap();
        let buffer = term.backend().buffer();
        (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn balances_and_lifetime_are_distinct_and_url_is_compact() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        for (w, h) in [(52, 20), (80, 24), (140, 38)] {
            let frame = screen(&mut app, w, h);
            for text in [
                "Wallet balances",
                "Confirmed NEIRO fees",
                "14,250.5",
                "0.482",
                "312.4",
                "128",
                "relay.neiropay.com",
                "[y] Copy URL",
            ] {
                assert!(frame.contains(text), "{text} at {w}×{h}\n{frame}");
            }
            assert!(!frame.contains(&app.snapshot.relay_url));
        }
        app.snapshot.balances_known = false;
        let frame = screen(&mut app, 80, 24);
        assert!(frame.matches("Unavailable").count() >= 2);
        assert!(!frame.contains("14,250.5"));
    }

    #[test]
    fn offline_wallet_keeps_last_read_balances_and_marks_reconnection() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.snapshot.wallet_feed_offline = true;
        for (w, h) in [(52, 20), (80, 24), (140, 38)] {
            let frame = screen(&mut app, w, h);
            assert!(
                frame.contains("reconnecting") && frame.contains("14,250.5"),
                "{frame}"
            );
            assert!(frame.contains("NEIRO earned") && frame.contains("312.4"));
        }
    }

    #[test]
    fn balances_use_two_adjacent_text_columns_at_every_dashboard_size() {
        let mut snapshot = AppState::sample_snapshot();
        snapshot.sol_lamports = 123_456;
        snapshot.neiro_raw = 1_234_567_891;
        let mut app = AppState::new(snapshot, None, OperatorConfig::default());
        for (width, height) in [(52, 20), (80, 24), (140, 38)] {
            let frame = screen(&mut app, width, height);
            let mut rows = frame
                .lines()
                .skip_while(|line| !line.contains("Wallet balances"));
            rows.next().unwrap();
            let labels = rows
                .find(|line| line.contains("SOL") && line.contains("NEIRO"))
                .expect("paired balance labels");
            let values = rows.next().unwrap();
            let column = |line: &str, text: &str| line[..line.find(text).unwrap()].chars().count();
            let sol = column(labels, "SOL");
            let neiro = column(labels, "NEIRO");
            assert!(sol <= 4);
            let separation = neiro - sol;
            if width < 80 {
                assert!((12..=16).contains(&separation));
            } else {
                assert!(separation.abs_diff(width as usize / 4) <= 2);
            }
            assert_eq!(column(values, "0.000123456"), sol);
            assert_eq!(column(values, "1,234.567891"), neiro);
            assert!(rows.take(3).any(|row| row.contains("Listed")));
            assert!(!labels.contains('▀') && !values.contains('▀'));
        }
    }

    #[test]
    fn latency_is_proportional_to_actual_observations() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        for (w, h) in [(52, 20), (80, 24), (140, 38)] {
            app.snapshot.latency_history.clear();
            let empty = screen(&mut app, w, h);
            assert!(empty.contains("No samples yet"));
            app.snapshot.latency_history = vec![166];
            let one = screen(&mut app, w, h);
            assert!(one.contains("166 ms · 1 sample"));
            assert!(!one.contains("median") && !one.contains("peak"));
            app.snapshot.latency_history = vec![100, 120, 150, 200];
            let many = screen(&mut app, w, h);
            assert!(
                many.contains("200 ms latest") && many.contains("100–200 ms · 4 samples"),
                "{many}"
            );
            app.snapshot.latency_history = vec![150; 8];
            let flat = screen(&mut app, w, h);
            assert!(flat.contains("150 ms latest") && flat.contains("8 samples"));
        }
    }

    #[test]
    fn ledger_keeps_one_line_per_event_and_uses_a_method_for_legacy_rows() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.snapshot.recent_activity[1].purpose.clear();
        let frame = screen(&mut app, 95, 24);
        let mut events = frame
            .lines()
            .skip_while(|line| !line.contains("0.5 SOL to"));
        assert!(events.next().unwrap().contains("Payment"));
        let quote = events.next().unwrap();
        assert!(
            quote.contains("Quote")
                && quote.contains("Transaction fee estimate")
                && !frame.contains("Purpose unavailable")
        );
    }

    #[test]
    fn compressed_latency_chart_preserves_spikes_and_sample_count() {
        let mut history = vec![50; 64];
        history[5] = 250;
        assert_eq!(latency_peaks(&history, 4), vec![250, 50, 50, 50]);
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.snapshot.latency_history = history;
        for (w, h) in [(52, 20), (80, 24), (128, 32)] {
            let frame = screen(&mut app, w, h);
            assert!(frame.contains("50–250 ms · 64 samples"), "{frame}");
        }
    }
}
