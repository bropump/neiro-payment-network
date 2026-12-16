use crate::language::tr;
use super::pointer::{HitAction, Pointer};
use crate::{
    tui::{
        app::{format_uptime, AppState, ImportMode, Modal, Tab},
        theme,
    },
    update::CURRENT_VERSION,
};
use crossterm::event::KeyCode;
use npn_core::EngineStatus;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap},
    Frame,
};

pub fn render(frame: &mut Frame, app: &mut AppState) {
    let area = frame.area();
    app.hit.begin_frame(app.modal.is_some());
    frame.render_widget(Block::default().style(theme::bg_style()), area);

    let margin = ratatui::layout::Margin {
        horizontal: if area.width >= 70 { 2 } else { 1 },
        vertical: 0,
    };
    let canvas = area.inner(margin);
    let [header, nav, body, footer] = Layout::vertical([
        Constraint::Length(if area.height < 27 { 1 } else { 2 }),
        Constraint::Length(if area.height < 17 { 1 } else { 2 }),
        Constraint::Fill(1),
        Constraint::Length(if area.height >= 27 { 3 } else { 2 }),
    ])
    .areas(canvas);
    render_header(frame, header, app);
    render_tabs(frame, nav, app);
    match app.tab {
        Tab::Overview => super::dashboard::overview(frame, body, app),
        Tab::Activity => super::dashboard::activity(frame, body, app),
        Tab::Wallet => super::wallet_screen::render(frame, body, app),
        Tab::Settings => render_settings(frame, body, app),
    }

    render_footer(frame, footer, app);

    if let Some(modal) = &app.modal {
        app.hit.clear_targets();
        for cell in &mut frame.buffer_mut().content {
            cell.fg = theme::MUTED;
            cell.bg = theme::BG;
            cell.modifier = Modifier::DIM;
        }
        render_modal(
            frame,
            area,
            modal,
            &app.snapshot,
            &app.qr_lines,
            &mut app.hit,
            app.relay_applying,
            app.frame_tick,
        );
    }
    if std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty()) {
        for cell in &mut frame.buffer_mut().content {
            // Preserve the QR code's luminance on both light and dark terminals.
            if cell.fg == ratatui::style::Color::White && cell.bg == ratatui::style::Color::Black {
                continue;
            }
            cell.fg = ratatui::style::Color::Reset;
            cell.bg = ratatui::style::Color::Reset;
        }
    }
}

fn status_badge(status: EngineStatus) -> (&'static str, Style) {
    match status {
        EngineStatus::Running => (tr("Running"), theme::accent_bold()),
        EngineStatus::NeedsSol => (tr("Add SOL"), theme::amber_bold()),
        EngineStatus::ReadyToList => (tr("Ready to List"), theme::sky_bold()),
        EngineStatus::Connecting => (tr("Connecting"), theme::sky_bold()),
        EngineStatus::Reconnecting => (tr("Reconnecting"), theme::amber_bold()),
        EngineStatus::Starting => (tr("Starting"), theme::sky_bold()),
        EngineStatus::Stopped => (tr("Stopped"), theme::muted_style()),
        EngineStatus::Error => (tr("Error"), theme::rose_bold()),
    }
}

fn rounded_block(title: impl Into<String>) -> Block<'static> {
    Block::default()
        .title(Span::styled(
            format!(" {} ", title.into()),
            theme::title_style(),
        ))
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(theme::border_style())
        .style(theme::panel_style())
}

fn render_header(frame: &mut Frame, area: Rect, app: &AppState) {
    let p = theme::palette();
    let (label, style) = if app.snapshot.status == EngineStatus::ReadyToList && app.snapshot.listing_exists {
        (tr("Update listing"), theme::amber_bold())
    } else {
        status_badge(app.snapshot.status)
    };
    let header = rows_of(area, 1);
    let dot = if app.snapshot.status == EngineStatus::Running {
        theme::pulse(app.frame_tick)
    } else {
        "●"
    };
    let mut right_spans = Vec::new();
    if area.width >= 76 && app.snapshot.direct_tpu {
        let ready = app
            .snapshot
            .tpu_stats
            .as_ref()
            .is_some_and(|t| t.ready);
        if ready {
            right_spans.push(Span::styled(" ⚡ TPU ", theme::violet_bold().bg(p.panel)));
            right_spans.push(Span::raw(" "));
        } else {
            right_spans.push(Span::styled(
                format!(" {} TPU ", theme::spinner(app.frame_tick)),
                theme::muted_style().bg(p.panel),
            ));
            right_spans.push(Span::raw(" "));
        }
    }
    if area.width >= 64 {
        right_spans.push(Span::styled(tr("Solana mainnet  "), theme::muted_style()));
    }
    right_spans.push(Span::styled(format!(" {dot} {label} "), style.bg(p.panel)));
    let status = Line::from(right_spans);
    let [brand, badge] = Layout::horizontal([
        Constraint::Fill(1), Constraint::Length(status.width() as u16)
    ]).areas(header);
    let mut identity = vec![
        Span::styled("◆ ", theme::sky_bold()),
        Span::styled("NPN Kora", theme::strong()),
    ];
    if brand.width >= 21 {
        identity.push(Span::styled(format!("  v{CURRENT_VERSION}"), theme::muted_style()));
    }
    if brand.width >= 66 && !app.snapshot.node_id.is_empty() {
        identity.push(Span::styled(tr("   Installation "), theme::muted_style()));
        identity.push(Span::raw(super::app::short_addr(&app.snapshot.node_id)));
    }
    if brand.width >= 37 {
        identity.push(Span::styled(localized!("   Up {}", format_uptime(app.snapshot.uptime_secs)), theme::muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(identity)), brand);
    frame.render_widget(Paragraph::new(status).right_aligned(), badge);
}

pub(crate) fn action(
    frame: &mut Frame,
    rect: Rect,
    hit: &mut Pointer,
    target: HitAction,
    label: &str,
    primary: bool,
) {
    if rect.is_empty() {
        return;
    }
    hit.bind(rect, target);
    let hover = hit.hovered(rect);
    let style = if hover {
        theme::hover_style()
    } else if primary {
        let p = theme::palette();
        theme::strong().bg(p.sky).fg(p.bg)
    } else {
        theme::control()
    };
    let line = match label.split_once("] ") {
        Some((key, caption)) if !primary && !hover && key.starts_with('[') => Line::from(vec![
            Span::styled(format!("{key}] "), theme::sky_bold()), Span::raw(caption),
        ]),
        _ => Line::raw(label),
    };
    frame.render_widget(Block::default().style(style), rect);
    let centered = Rect::new(rect.x, rect.y + (rect.height - 1) / 2, rect.width, 1);
    frame.render_widget(Paragraph::new(line).centered().style(style), centered);
}

fn render_tabs(frame: &mut Frame, area: Rect, app: &mut AppState) {
    app.tab_rects.clear();
    let targets = Layout::horizontal([Constraint::Fill(1); 4]).spacing(u16::from(area.width >= 48)).split(rows_of(area, 1));
    for (i, tab) in Tab::ALL.into_iter().enumerate() {
        let rect = targets[i];
        if rect.is_empty() {
            continue;
        }
        app.tab_rects.push((tab, rect));
        app.hit.bind(rect, KeyCode::Char((b'1' + i as u8) as char));
        let active = app.tab == tab;
        let style = if active {
            // Keep selection visible with NO_COLOR and when the pointer leaves.
            let selected = theme::strong().fg(theme::SKY).bg(theme::BG)
                .add_modifier(Modifier::REVERSED);
            if app.hit.hovered(rect) { selected.add_modifier(Modifier::UNDERLINED) } else { selected }
        } else if app.hit.hovered(rect) {
            theme::hover_style()
        } else {
            theme::muted_style().bg(theme::PANEL)
        };
        let medium = [tr("Overview"), tr("Activity"), tr("Wallet"), tr("Settings")][i];
        let label = if tab.title().chars().count() <= rect.width as usize {
            tab.title()
        } else if medium.chars().count() <= rect.width as usize {
            medium
        } else if rect.width >= 5 {
            [tr("Node"), tr("Log"), tr("Funds"), tr("Setup")][i]
        } else {
            ["1", "2", "3", "4"][i]
        };
        frame.render_widget(Paragraph::new(label).centered().style(style), rect);
    }
}

pub(super) fn section(frame: &mut Frame, rect: Rect, title: &str) -> Rect {
    let block = Block::default()
        .title(Span::styled(format!("{title} "), theme::title_style()))
        .borders(Borders::TOP)
        .border_style(theme::border_style())
        .style(theme::bg_style());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

pub(super) fn rows_of(rect: Rect, n: u16) -> Rect {
    Rect::new(rect.x, rect.y, rect.width, rect.height.min(n))
}

fn format_sol(raw: u64) -> String {
    format_units(raw, 9)
}
pub(super) fn format_units(raw: u64, places: u32) -> String {
    let scale = 10u64.pow(places);
    let fraction = format!("{:0width$}", raw % scale, width = places as usize);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        (raw / scale).to_string()
    } else {
        format!("{}.{fraction}", raw / scale)
    }
}

pub(super) fn render_onboarding_steps(frame: &mut Frame, area: Rect, app: &mut AppState) {
    if area.is_empty() {
        return;
    }
    let card = rows_of(area, 2);
    let border = Block::default()
        .borders(Borders::LEFT)
        .border_style(theme::sky_bold())
        .style(theme::panel_style());
    let inner = border.inner(card);
    frame.render_widget(border, card);
    let quote = app.snapshot.listing_quote;
    let missing = quote.map(|q| q.shortfall(app.snapshot.sol_lamports));
    let has_neiro = app.snapshot.balances_known && app.snapshot.neiro_raw > 0;
    let show_swap = missing.is_some_and(|raw| raw > 0) && has_neiro && inner.width >= 76;
    let title = match missing {
        Some(0) if app.snapshot.listing_exists => tr("Mainnet listing update"),
        Some(0) => tr("Ready to join"),
        Some(_) if inner.width >= 76 => "Publish relay listing (refundable SOL deposit)",
        Some(_) => tr("Fund your operator"),
        None => tr("Check listing cost"),
    };
    let detail = match missing {
        Some(0) if app.snapshot.listing_exists => tr("Review your URL and fees before publishing.").to_owned(),
        Some(0) => tr("Your wallet covers the setup cost.").to_owned(),
        Some(raw) if show_swap => format!(
            "{} · swap NEIRO via NPN or deposit SOL",
            localized!("{} SOL needed to list", format_sol(raw))
        ),
        Some(raw) => localized!("{} SOL needed to list", format_sol(raw)),
        None => tr("Refresh to get the current cost.").to_owned(),
    };
    let controls_width = if show_swap {
        50
    } else if missing.is_some_and(|raw| raw > 0) {
        34
    } else {
        22
    };
    let controls = if inner.width >= 64 {
        let [summary, controls] =
            Layout::horizontal([Constraint::Fill(1), Constraint::Length(controls_width)])
                .spacing(1)
                .areas(inner);
        frame.render_widget(
            Paragraph::new(vec![
                Line::styled(format!(" {title}"), theme::strong()),
                Line::styled(format!(" {detail}"), theme::muted_style()),
            ]),
            summary,
        );
        rows_of(controls, 1)
    } else {
        let [summary, controls] =
            Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(inner);
        let text = if missing.is_some_and(|raw| raw > 0) {
            detail.as_str()
        } else {
            title
        };
        frame.render_widget(
            Paragraph::new(format!(" {text}")).style(theme::strong()),
            summary,
        );
        rows_of(controls, 1)
    };
    match missing {
        None => action(
            frame,
            controls,
            &mut app.hit,
            KeyCode::Char('r').into(),
            tr("[r] Refresh cost"),
            true,
        ),
        Some(0) => action(
            frame,
            controls,
            &mut app.hit,
            KeyCode::Char('j').into(),
            if app.snapshot.listing_exists {
                tr("[j] Update listing")
            } else {
                tr("[j] Join network")
            },
            true,
        ),
        Some(_) if show_swap => {
            let [swap_btn, fund, review] = Layout::horizontal([Constraint::Fill(1); 3])
                .spacing(1)
                .areas(controls);
            action(
                frame,
                swap_btn,
                &mut app.hit,
                KeyCode::Char('w').into(),
                "[w] Swap NEIRO",
                true,
            );
            action(
                frame,
                fund,
                &mut app.hit,
                KeyCode::Char('d').into(),
                tr("[d] Fund wallet"),
                false,
            );
            action(
                frame,
                review,
                &mut app.hit,
                KeyCode::Char('j').into(),
                tr("[j] Review costs"),
                false,
            );
        }
        Some(_) => {
            let [fund, review] = Layout::horizontal([Constraint::Fill(1); 2])
                .spacing(1)
                .areas(controls);
            action(
                frame,
                fund,
                &mut app.hit,
                KeyCode::Char('d').into(),
                tr("[d] Fund wallet"),
                true,
            );
            action(
                frame,
                review,
                &mut app.hit,
                KeyCode::Char('j').into(),
                tr("[j] Review costs"),
                false,
            );
        }
    }
}

pub(super) fn render_qr(frame: &mut Frame, area: Rect, lines: &[String]) {
    let width = lines.first().map_or(0, |line| line.chars().count() as u16);
    if width > area.width || lines.len() > area.height as usize {
        return;
    }
    let rect = Rect::new(
        area.x + (area.width - width) / 2,
        area.y,
        width,
        lines.len() as u16,
    );
    frame.render_widget(
        Paragraph::new(
            lines
                .iter()
                .map(|s| Line::from(s.as_str()))
                .collect::<Vec<_>>(),
        )
        .style(
            Style::default()
                .fg(ratatui::style::Color::White)
                .bg(ratatui::style::Color::Black),
        ),
        rect,
    );
}

fn render_settings(frame: &mut Frame, area: Rect, app: &mut AppState) {
    super::settings::render(frame, area, app);
}

fn render_footer(frame: &mut Frame, area: Rect, app: &mut AppState) {
    let [notice, keys] = Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(area);
    let toast = app.active_toast().map(|t| (t.message.as_str(), t.is_error));
    if let Some((message, error)) =
        toast.or_else(|| app.snapshot.last_error.as_deref().map(|e| (e, true)))
             .or_else(|| app.local_update.as_deref().or(app.kora_update.as_deref()).map(|m| (m,false)))
    {
        let label = if error { "! " } else { "› " };
        let prefix = if error {
            theme::rose_bold()
        } else {
            theme::accent_bold()
        };
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(label, prefix),
                Span::raw(message),
            ]))
            .wrap(Wrap { trim: false }),
            notice,
        );
    } else if notice.height > 0 {
        frame.render_widget(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(theme::border_style()),
            notice,
        );
    }
    let [hint, palette_btn, refresh, help, quit] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length(if keys.width >= 62 { 13 } else { 0 }),
        Constraint::Length(12),
        Constraint::Length(9),
        Constraint::Length(9),
    ])
    .spacing(1)
    .areas(keys);
    let hint_text = match app.tab {
        Tab::Activity if hint.width >= 44 => "↑↓ Select · [o] Orb · [f] Filter · [/] Palette",
        Tab::Activity if hint.width >= 32 => tr("↑ ↓ Scroll   ·   [f] Change filter"),
        Tab::Activity => tr("↑ ↓ Scroll"),
        Tab::Settings => tr("↑ ↓ Select   ·   Enter open"),
        Tab::Overview if hint.width >= 36 => "Tab Switch · [w] Swap · [/] Palette",
        _ => tr("Tab / ← →  Switch view"),
    };
    if hint.width >= 10 {
        frame.render_widget(Paragraph::new(hint_text).style(theme::muted_style()), hint);
    }
    if !palette_btn.is_empty() {
        action(
            frame,
            palette_btn,
            &mut app.hit,
            KeyCode::Char('/').into(),
            "[/] Palette",
            false,
        );
    }
    for (rect, key, label) in [
        (refresh, 'r', tr("[r] Refresh")),
        (help, '?', tr("[?] Help")),
        (quit, 'q', tr("[q] Quit")),
    ] {
        action(
            frame,
            rect,
            &mut app.hit,
            KeyCode::Char(key).into(),
            label,
            false,
        );
    }
}

fn modal_buttons(
    frame: &mut Frame,
    rect: Rect,
    hit: &mut Pointer,
    primary: Option<&str>,
    secondary: &str,
) {
    let inner = rect.inner(ratatui::layout::Margin {
        horizontal: 1,
        vertical: 1,
    });
    if inner.is_empty() {
        return;
    }
    let row = Rect::new(inner.x, inner.bottom() - 1, inner.width, 1);
    let cancel = format!("[Esc] {secondary}");
    let confirm = primary.map(|label| format!("[Enter] {label}"));
    let cancel_width = (cancel.chars().count() as u16 + 2).min(row.width);
    let cancel_rect = Rect::new(row.x, row.y, cancel_width, 1);
    action(frame, cancel_rect, hit, KeyCode::Esc.into(), &cancel, false);
    if let Some(label) = confirm {
        let width = (label.chars().count() as u16 + 2).min(row.width.saturating_sub(cancel_width + 1));
        action(frame, Rect::new(row.right()-width, row.y, width, 1), hit, KeyCode::Enter.into(), &label, true);
    }
}

fn render_shadow(frame: &mut Frame, rect: Rect) {
    let bounds = frame.area();
    if rect.right() < bounds.right() && rect.height > 1 {
        let right = Rect::new(rect.right(), rect.y + 1, 1, rect.height.min(bounds.bottom() - rect.y - 1));
        frame.render_widget(Block::default().style(theme::shadow_style()), right);
    }
    if rect.bottom() < bounds.bottom() && rect.width > 1 {
        let bottom = Rect::new(
            rect.x + 1,
            rect.bottom(),
            rect.width.min(bounds.right() - rect.x - 1),
            1,
        );
        frame.render_widget(Block::default().style(theme::shadow_style()), bottom);
    }
}

pub(super) fn dialog(frame: &mut Frame, rect: Rect, title: &str) -> Rect {
    render_shadow(frame, rect);
    frame.render_widget(Clear, rect);
    let block = rounded_block(title).border_style(theme::active_border_style());
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

pub(super) fn dialog_padded(
    frame: &mut Frame,
    rect: Rect,
    title: &str,
    accent: ratatui::style::Color,
) -> Rect {
    render_shadow(frame, rect);
    frame.render_widget(Clear, rect);
    let h_pad = if rect.width >= 58 { 2 } else { 1 };
    let block = rounded_block(title)
        .border_style(Style::default().fg(accent))
        .padding(ratatui::widgets::Padding::new(h_pad, h_pad, 1, 1));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    inner
}

pub(super) fn wrap_lines(text: &str, width: u16) -> Vec<String> {
    let mut rows = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty()
            && Line::raw(line.as_str()).width() + 1 + Line::raw(word).width() > usize::from(width)
        {
            rows.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        rows.push(line);
    }
    rows
}

pub(super) fn input_field(
    frame: &mut Frame,
    row: Rect,
    hit: &mut Pointer,
    index: usize,
    active: usize,
    label: &str,
    value: &str,
) {
    hit.bind(row, HitAction::FormField(index));
    let style = if hit.hovered(row) {
        Style::default()
            .bg(theme::HOVER)
            .fg(theme::TEXT)
            .add_modifier(Modifier::UNDERLINED)
    } else if active == index {
        theme::sky_bold().bg(theme::CONTROL)
    } else {
        theme::panel_style()
    };
    let marker = if active == index { "›" } else { " " };
    let label_width = label.chars().count().max(if row.width >= 52 { 15 } else { 0 });
    let available = usize::from(row.width).saturating_sub(label_width + 3);
    let shown = if value.is_empty() {
        if label == tr("File path") { tr("Enter path").into() } else { tr("Enter here").into() }
    } else if value.chars().count() > available {
        format!("…{}", value.chars().skip(value.chars().count().saturating_sub(available.saturating_sub(1))).collect::<String>())
    } else { value.to_owned() };
    frame.render_widget(Paragraph::new(format!("{marker} {label:<label_width$} {shown}")).style(style),row);
}

fn form_bounds(area: Rect, max_width: u16, height: u16) -> Rect {
    let width = area.width.saturating_sub(2).min(max_width);
    let height = area.height.min(height);
    Rect::new(area.x+(area.width-width)/2, area.y+(area.height-height)/2, width, height)
}

fn render_modal(
    frame: &mut Frame,
    area: Rect,
    modal: &Modal,
    snapshot: &npn_core::EngineSnapshot,
    qr: &[String],
    hit: &mut Pointer,
    relay_applying: bool,
    frame_tick: u64,
) {
    match modal {
        Modal::Language(picker) => picker.render(frame, area, hit),
        Modal::Palette(palette) => palette.render(frame, area, hit, frame_tick),
        Modal::Swap(dialog) => super::swap::render(frame, area, dialog, snapshot, hit, frame_tick),
        Modal::Withdraw(dialog) => super::withdrawal::render(frame, area, dialog, snapshot, hit),
        Modal::Recovery{has_words,backed_up,address} => super::wallet_screen::recovery(frame,area,*has_words,*backed_up,address,hit),
        Modal::Receive => super::wallet_screen::receive(frame,area,&snapshot.pubkey,qr,hit),
        Modal::Leave { quote, review_visible } => {
            let mut panel = super::settings::SettingsDialog::new(area);
            panel.text(tr("Return this listing’s rent to your wallet. Its NEIRO account stays open."), theme::muted_style());
            panel.value(tr("Installation"), &super::app::short_addr(&snapshot.node_id));
            panel.value(tr("Wallet"), &super::app::short_addr(&snapshot.pubkey));
            panel.gap();
            panel.value(tr("Listing rent"), &format!("{} SOL", format_sol(quote.record_lamports)));
            panel.value(tr("Maximum network fee"), &format!("{} SOL", format_sol(npn_core::register::LeaveQuote::MAX_FEE)));
            let visible = panel.finish(frame, hit, tr("Leave the network?"), &[(KeyCode::Esc, tr("[Esc] Cancel"), false),
                (KeyCode::Enter, tr("[Enter] Leave network"), true)]);
            review_visible.set(visible);
        }
        Modal::Join { quote, phase } => {
            use super::app::JoinPhase;
            let mut panel = super::settings::SettingsDialog::new(area);
            let title = if snapshot.listing_exists { tr("Update mainnet listing") } else { tr("Join mainnet") };
            match phase {
                JoinPhase::Review => {
                    panel.text(&snapshot.relay_url, theme::strong());
                    panel.gap();
                    panel.value(tr("Network fee"), &format!("{} SOL", format_sol(quote.fee)));
                    let listing_rent = quote.rent.saturating_sub(quote.fee_account_rent);
                    panel.value(tr("Listing rent"), &format!("{} SOL", format_sol(listing_rent)));
                    if quote.fee_account_rent > 0 {
                        panel.value(tr("NEIRO account rent"), &format!("{} SOL", format_sol(quote.fee_account_rent)));
                    }
                    panel.value(tr("Kept in your wallet"), &format!("{} SOL", format_sol(quote.wallet_reserve)));
                    let missing = quote.shortfall(snapshot.sol_lamports);
                    let mut footer = vec![(KeyCode::Esc, tr("[Esc] Cancel"), false)];
                    if missing > 0 {
                        if snapshot.balances_known && snapshot.neiro_raw > 0 {
                            panel.text(
                                &format!(
                                    "Add {} SOL (refundable deposit) — swap NEIRO via NPN or deposit SOL.",
                                    format_sol(missing)
                                ),
                                theme::amber_bold(),
                            );
                            footer.push((KeyCode::Char('w'), "[w] Swap NEIRO", true));
                        } else {
                            panel.text(
                                &localized!("Add {} SOL to continue.", format_sol(missing)),
                                theme::amber_bold(),
                            );
                        }
                    } else {
                        footer.push((KeyCode::Enter, tr("[Enter] Publish listing"), true));
                    }
                    panel.finish(frame, hit, title, &footer);
                }
                JoinPhase::Submitting => {
                    panel.text(&snapshot.relay_url, theme::strong());
                    panel.gap();
                    panel.text(
                        &format!("{} Publishing listing to Solana mainnet…", theme::spinner(frame_tick)),
                        theme::sky_bold(),
                    );
                    panel.text(
                        "Verifying relay, signing, and waiting for on-chain confirmation.",
                        theme::muted_style(),
                    );
                    panel.finish(frame, hit, title, &[]);
                }
                JoinPhase::Confirmed(signature) => {
                    panel.text("✓ Listed on Solana mainnet", theme::accent_bold());
                    panel.gap();
                    panel.text(&snapshot.relay_url, theme::strong());
                    panel.value("Signature", signature);
                    panel.finish(
                        frame,
                        hit,
                        title,
                        &[
                            (KeyCode::Char('o'), "[o] Orb link", false),
                            (KeyCode::Char('c'), "[c] Copy sig", false),
                            (KeyCode::Enter, "[Enter] Done", true),
                        ],
                    );
                }
                JoinPhase::Failed(error) => {
                    panel.text("Listing did not publish", theme::rose_bold());
                    panel.gap();
                    panel.text(error, theme::rose_bold());
                    panel.gap();
                    panel.text(&snapshot.relay_url, theme::muted_style());
                    panel.finish(
                        frame,
                        hit,
                        title,
                        &[
                            (KeyCode::Esc, tr("[Esc] Cancel"), false),
                            (KeyCode::Enter, "[Enter] Retry", true),
                        ],
                    );
                }
            }
        }
        Modal::Help => {
            let width = area.width.min(66);
            let height = area.height.min(16);
            let rect = Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                width,
                height,
            );
            let inner = dialog(frame, rect, tr("Keyboard & Mouse Shortcuts"));
            let lines = vec![
                Line::styled(tr("Navigation"), theme::sky_bold()),
                Line::from(tr("1–4 / Tab / ← →   Switch view")),
                Line::from(tr("Click             Use a visible control")),
                Line::from(tr("Esc               Close a dialog")),
                Line::from(""),
                Line::styled(tr("Activity and settings"), theme::sky_bold()),
                Line::from(tr("↑ ↓               Scroll or select a setting")),
                Line::from(tr("f                 Change the activity filter")),
                Line::from(tr("Enter             Open the selected setting")),
                Line::from(""),
                Line::styled(tr("Operator"), theme::sky_bold()),
                Line::from(tr("r  Refresh balances     y  Copy listing URL")),
                Line::from(tr("u  Check NPN and Kora versions    q  Quit")),
            ];
            let text_area = rows_of(inner, inner.height.saturating_sub(1));
            frame.render_widget(Paragraph::new(lines).style(theme::panel_style()), text_area);
            modal_buttons(frame, rect, hit, None, tr("Close"));
        }
        Modal::Backup {
            passphrase,
            confirm,
            path,
            active_field,
            error,
        } => {
            let rect = form_bounds(area, 64, if error.is_some() { 13 } else { 10 });
            let inner = dialog(frame, rect, tr("Export Encrypted .npn-wallet Backup"));
            let [hint, fields, message, _controls] = Layout::vertical([
                Constraint::Length(2),
                Constraint::Length(3),
                Constraint::Fill(1),
                Constraint::Length(1),
            ])
            .areas(inner);
            frame.render_widget(
                Paragraph::new(tr("Choose a passphrase of at least 12 characters."))
                    .style(theme::muted_style())
                    .wrap(Wrap { trim: false }),
                hint,
            );
            let pass = "•".repeat(passphrase.chars().count().min(64));
            let confirmation = "•".repeat(confirm.chars().count().min(64));
            let values = [
                (tr("Passphrase"), pass.as_str()),
                (tr("Confirm"), confirmation.as_str()),
                (tr("File path"), path.as_str()),
            ];
            for (i, (label, value)) in values.into_iter().take(fields.height as usize).enumerate() {
                let row = Rect::new(fields.x, fields.y + i as u16, fields.width, 1);
                input_field(frame, row, hit, i, *active_field, label, value);
            }
            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(err.as_str())
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: false }),
                    message,
                );
            }
            modal_buttons(frame, rect, hit, Some(tr("Save backup")), tr("Cancel"));
        }
        Modal::Wallets(d) => d.draw(frame,area,hit),
        Modal::PrivateKey(key) => {
            let rect = form_bounds(area, 68, 11);
            let inner = dialog(frame,rect,tr("Local private key"));
            let [hint, value, _] = Layout::vertical([Constraint::Length(2), Constraint::Fill(1), Constraint::Length(1)]).areas(inner);
            frame.render_widget(Paragraph::new(tr("Anyone with this key can spend the wallet. Closes in 60 seconds.")).wrap(Wrap{trim:true}).style(theme::amber_bold()),hint);
            frame.render_widget(Paragraph::new(key.as_str()).wrap(Wrap{trim:false}).style(theme::strong()),value);
            modal_buttons(frame,rect,hit,None,tr("Close"));
        }
        Modal::RevealMnemonic(phrase) => {
            let words: Vec<_> = phrase.split_whitespace().collect();
            let columns = ((area.width.saturating_sub(6) / 13).clamp(1, 4)) as usize;
            let required = words.len().div_ceil(columns) as u16 + 6;
            let rect = form_bounds(area, 62, required);
            let inner = dialog(frame, rect, tr("Recovery phrase"));
            if rect.height < required || inner.width < 14 {
                frame.render_widget(Paragraph::new(tr("Enlarge this window to see every recovery word.")).wrap(Wrap { trim: true }), rows_of(inner, inner.height.saturating_sub(1)));
            } else {
                frame.render_widget(Paragraph::new(tr("Write these words down offline.")).style(theme::amber_bold()), rows_of(inner,1));
                let cell_width = inner.width / columns as u16;
                for (i,word) in words.iter().enumerate() {
                    let slot = Rect::new(inner.x + (i % columns) as u16*cell_width, inner.y+2+(i/columns) as u16, cell_width, 1);
                    frame.render_widget(Paragraph::new(Line::from(vec![
                        Span::styled(format!("{:>2}. ",i+1),theme::muted_style()), Span::styled(*word,theme::strong())])),slot);
                }
                frame.render_widget(Paragraph::new(tr("Closes after 1 minute.")).style(theme::muted_style()),
                    Rect::new(inner.x,inner.bottom()-2,inner.width,1));
            }
            modal_buttons(frame, rect, hit, None, tr("Close"));
        }
        Modal::ImportWallet {
            adding,
            mode,
            input,
            passphrase,
            active_field,
            error,
        } => {
            let rect = form_bounds(area, 64, if error.is_some() { 13 } else { 11 });
            let inner = dialog(frame, rect, if *adding { tr("Import local wallet") } else { tr("Verify wallet recovery") });
            let [method, _gap, fields, message, _controls] = Layout::vertical([
                Constraint::Length(2), Constraint::Length(1), Constraint::Length(2),
                Constraint::Fill(1), Constraint::Length(1),
            ]).areas(inner);
            for (i, &(choice, label)) in ImportMode::METHODS.iter().enumerate() {
                let label = tr(label);
                let col = i as u16 % 2;
                let half = method.width / 2;
                let cell = Rect::new(method.x+col*half,method.y+i as u16/2,half,1);
                hit.bind(cell,KeyCode::F(i as u8+1));
                let style = if hit.hovered(cell) { theme::hover_style() } else if choice == *mode { theme::nav_style() } else { theme::muted_style() };
                let marker = if choice == *mode { "›" } else { " " };
                frame.render_widget(Paragraph::new(format!("{marker} [F{}] {label}",i+1)).style(style),cell);
            }
            if *mode == ImportMode::MacKeychain {
                frame.render_widget(
                    Paragraph::new(tr("Verify the operator wallet stored in macOS Keychain."))
                        .wrap(Wrap { trim: false }),
                    fields,
                );
            } else if *mode == ImportMode::BackupFile {
                let [path, password, _] = Layout::vertical([
                    Constraint::Length(1),
                    Constraint::Length(1),
                    Constraint::Fill(1),
                ])
                .areas(fields);
                input_field(
                    frame,
                    path,
                    hit,
                    0,
                    *active_field,
                    tr("File path"),
                    input.as_str(),
                );
                input_field(
                    frame,
                    password,
                    hit,
                    1,
                    *active_field,
                    tr("Passphrase"),
                    &"•".repeat(passphrase.chars().count().min(64)),
                );
            } else {
                let label = if *mode == ImportMode::Mnemonic {
                    tr("Recovery phrase")
                } else {
                    tr("Private key")
                };
                // Imported recovery secrets never need to be echoed to the terminal.
                input_field(
                    frame,
                    rows_of(fields, 1),
                    hit,
                    0,
                    0,
                    label,
                    &"•".repeat(input.chars().count().min(64)),
                );
            }
            if let Some(err) = error {
                frame.render_widget(
                    Paragraph::new(err.as_str())
                        .style(theme::rose_bold())
                        .wrap(Wrap { trim: false }),
                    message,
                );
            }
            modal_buttons(frame, rect, hit, Some(if *adding {tr("Save wallet")} else {tr("Verify recovery")}), tr("Cancel"));
        }
        Modal::Relay(editor) => editor.render(frame,area,hit,relay_applying),
        Modal::Prices(panel)=>panel.render(frame,area,hit),
        Modal::Cloud(panel)=>panel.render(frame,area,hit),
        Modal::Privy(panel)=>panel.render(frame,area,hit),
        Modal::PolicyList(editor) => editor.render(frame, area, hit),
        Modal::Setting(editor) => super::settings::render_editor(frame, area, editor, hit),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use npn_core::OperatorConfig;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn header_fits_the_full_listing_status() {
        let mut snapshot=AppState::sample_snapshot();
        snapshot.status=EngineStatus::ReadyToList;
        snapshot.listing_exists=true;
        let mut app=AppState::new(snapshot,None,OperatorConfig::default());
        for width in [46,80,125] {
            let frame=render_to_string(&mut app,width,24);
            assert!(frame.lines().next().unwrap().contains("● Update listing"));
        }
    }

    #[test]
    fn compact_recovery_shows_all_twenty_four_words_and_a_complete_backup_action() {
        let mut app=AppState::new(AppState::sample_snapshot(),None,OperatorConfig::default());
        let words=(1..=24).map(|i|format!("example{i}")).collect::<Vec<_>>().join(" ");
        app.modal=Some(Modal::RevealMnemonic(words.clone().into()));
        let view=render_to_string(&mut app,46,16);
        for word in words.split_whitespace() { assert!(view.contains(word)); }
        let tiny=render_to_string(&mut app,34,10);
        assert!(tiny.contains("Enlarge") && !tiny.contains("example1"));
        app.modal=Some(Modal::Backup{passphrase:"".to_string().into(),confirm:"".to_string().into(),
            path:"/example/nested/private/operator.npn-wallet".into(),active_field:2,error:None});
        let view=render_to_string(&mut app,46,16);
        assert!(view.contains("[Enter] Save backup") && view.contains("operator.npn-wallet"));
    }

    fn render_to_string(app: &mut AppState, width: u16, height: u16) -> String {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(f, app)).unwrap();
        let buf = terminal.backend().buffer();
        let mut out = String::new();
        for y in 0..height {
            for x in 0..width {
                out.push_str(buf[(x, y)].symbol());
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn wallet_and_funding_show_the_complete_current_qr_including_quiet_zone() {
        use ratatui::style::Color;
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.tab = Tab::Wallet;
        for address in [app.snapshot.pubkey.clone(), solana_sdk::pubkey::Pubkey::new_unique().to_string()] {
            let mut snapshot = app.snapshot.clone();
            snapshot.pubkey = address.clone();
            app.update_snapshot(snapshot);
            let expected = super::super::qr::render_half_block_qr(&address);
            assert!(!expected.is_empty());
            for (w, h) in [(80, 24), (96, 27), (118, 32), (144, 40)] {
                let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
                for funding in [false, true] {
                    app.modal = funding.then_some(Modal::Receive);
                    terminal.draw(|frame| render(frame, &mut app)).unwrap();
                    let buf = terminal.backend().buffer();
                    let pos = buf.content.iter().position(|c| c.symbol() == "█")
                        .expect("QR must be visible without another action");
                    let (x, y) = buf.pos_of(pos);
                    for (dy, line) in expected.iter().enumerate() {
                        for (dx, glyph) in line.chars().enumerate() {
                            let cell = &buf[(x + dx as u16, y + dy as u16)];
                            assert_eq!(cell.symbol(), glyph.to_string(), "QR at {w}×{h}");
                            assert_eq!((cell.fg, cell.bg), (Color::White, Color::Black));
                            assert!(!cell.modifier.intersects(Modifier::REVERSED | Modifier::DIM));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn wallet_actions_and_withdrawal_form_at_mobile_and_desktop_widths() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.tab=Tab::Wallet;
        for (width, height) in [(52,20),(80,24),(120,36)] {
            app.modal=None;
            let screen=render_to_string(&mut app,width,height);
            assert!(!screen.contains("[j] Join") && !screen.contains("Export encrypted backup"));
            assert_eq!(screen.contains("████████"), width >= 80, "Unexpected inline QR at {width}x{height}");
            for label in ["[d] Fund","[x] Withdraw","[c] Copy","[w] Swap","Operator address","[v] Recovery"] {
                assert!(screen.contains(label),"{label} missing at {width}x{height}");
            }
            app.modal=Some(Modal::Withdraw(super::super::withdrawal::WithdrawalDialog::from_receipt(None)));
            let screen=render_to_string(&mut app,width,height);
            for label in ["[F2] SOL","[F3] NEIRO","Receiving wallet","[F4] Max","[Enter] Review","[Esc] Close"] {
                assert!(screen.contains(label),"{label} missing at {width}x{height}");
            }
            app.modal=Some(Modal::Receive);
            let screen=render_to_string(&mut app,width,height);
            assert!(screen.contains("[c] Copy") && screen.contains("[esc] Close"));
        }
    }

    #[test]
    fn renders_all_four_tabs_and_modals_at_120x36_and_80x24() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());

        for (w, h) in [(120u16, 36u16), (80u16, 24u16)] {
            app.modal = None;

            app.tab = Tab::Overview;
            let s = render_to_string(&mut app, w, h);
            assert!(s.contains("NPN Kora"), "header missing at {w}x{h}");
            assert!(s.to_lowercase().contains("payments"), "Payment count missing at {w}x{h}");
            assert!(s.contains("NEIRO earned"), "NEIRO KPI missing at {w}x{h}");
            assert!(s.contains("Response time"), "sparkline missing at {w}x{h}");

            app.tab = Tab::Activity;
            let s = render_to_string(&mut app, w, h);
            assert!(
                s.contains("Activity"),
                "activity heading missing at {w}x{h}"
            );
            assert!(s.contains("Payment"), "payment row missing at {w}x{h}");

            app.tab = Tab::Wallet;
            let s = render_to_string(&mut app, w, h);
            assert!(
                s.contains("Operator Wallet"),
                "wallet pane missing at {w}x{h}"
            );
            assert!(s.contains("[d] Fund"), "fund action missing at {w}x{h}");
            app.modal = Some(Modal::Receive);
            let funding = render_to_string(&mut app, w, h);
            assert!(funding.contains("Fund SOL") && funding.contains(&app.snapshot.pubkey));
            assert!(
                funding.contains('▀') || funding.contains('▄'),
                "Funding QR missing at {w}x{h}"
            );
            app.modal = None;

            app.tab = Tab::Settings;
            let s = render_to_string(&mut app, w, h);
            assert!(
                s.contains("Mainnet RPC"),
                "settings RPC missing at {w}x{h}"
            );
            assert!(s.contains("NPN relay"));
            assert!(s.contains("Direct hosting"));
            assert!(s.contains("Sponsor limit"));
            assert!(s.contains("Custom relay") && !s.contains("Cloudflare relay"));
            assert_eq!(s.matches("Verify relay").count(),2,"both relay choices should expose verification");

            for (mode,origin,title) in [
                (npn_core::HostingMode::Npn,Some(npn_core::DEFAULT_RELAY_URL),"NPN relay"),
                (npn_core::HostingMode::CustomRelay,None,"Custom relay"),
            ] {
                app.modal=Some(Modal::Relay(crate::tui::relay_picker::RelayPicker::new(mode,origin)));
                let review=render_to_string(&mut app,w,h);
                assert_eq!(review.contains("[F2] Verify relay"), origin.is_some());
                for label in [title,"[Esc] Cancel"] {
                    assert!(review.contains(label),"missing {label} at {w}x{h}");
                }
            }
            assert!(s.find("Mainnet listing").unwrap() < s.find("Mainnet RPC").unwrap(), "listing must be first at {w}x{h}");

            app.modal = Some(Modal::Help);
            let s = render_to_string(&mut app, w, h);
            assert!(
                s.contains("Keyboard & Mouse Shortcuts"),
                "help modal missing at {w}x{h}"
            );

            app.modal = Some(Modal::Backup {
                passphrase: zeroize::Zeroizing::new("secret123".into()),
                confirm: zeroize::Zeroizing::new("secret123".into()),
                path: "operator.npn-wallet".into(),
                active_field: 0,
                error: None,
            });
            let s = render_to_string(&mut app, w, h);
            assert!(
                s.contains("Export Encrypted .npn-wallet Backup"),
                "backup modal missing at {w}x{h}"
            );
            assert!(
                !s.contains("secret123"),
                "passphrase must be masked at {w}x{h}"
            );
        }
    }

    #[test]
    fn visible_controls_receive_hover_and_click_without_clicking_through_dialogs() {
        use crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let event = |kind, (column, row)| MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };
        fn position(screen: &str, label: &str) -> (u16, u16) {
            screen
                .lines()
                .enumerate()
                .find_map(|(y, line)| {
                    line.find(label)
                        .map(|i| (line[..i].chars().count() as u16, y as u16))
                })
                .unwrap_or_else(|| panic!("Missing control {label}"))
        }
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        for (width, height) in [(52, 20), (80, 24), (120, 36)] {
            app.tab = Tab::Overview;
            let screen = render_to_string(&mut app, width, height);
            let nav = position(&screen, "3 Wallet");
            app.hit.track(event(MouseEventKind::Moved, nav));
            assert_eq!(app.hit.focus(), Some(KeyCode::Char('3').into()));
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            terminal.draw(|f| render(f, &mut app)).unwrap();
            assert!(terminal.backend().buffer()[nav]
                .modifier
                .contains(Modifier::UNDERLINED));
            app.hit
                .track(event(MouseEventKind::Down(MouseButton::Left), nav));
            assert_eq!(
                app.hit
                    .track(event(MouseEventKind::Up(MouseButton::Left), nav)),
                Some(KeyCode::Char('3').into())
            );
            app.tab = Tab::Wallet;
            let screen = render_to_string(&mut app, width, height);
            let swap = position(&screen, "[w] Swap");
            app.hit.track(event(MouseEventKind::Moved, swap));
            assert_eq!(app.hit.focus(), Some(KeyCode::Char('w').into()));
            app.modal = Some(Modal::Receive);
            let screen = render_to_string(&mut app, width, height);
            app.hit.track(event(MouseEventKind::Moved, nav));
            assert!(app.hit.focus().is_none(), "Modal must intercept navigation");
            let close = position(&screen, "[esc] Close");
            app.hit.track(event(MouseEventKind::Moved, close));
            assert_eq!(app.hit.focus(), Some(KeyCode::Esc.into()));
            app.modal = None;
            app.tab = Tab::Activity;
            let screen = render_to_string(&mut app, width, height);
            app.hit
                .track(event(MouseEventKind::Moved, position(&screen, "Quotes")));
            assert_eq!(
                app.hit.focus(),
                Some(HitAction::Filter(super::super::app::ActivityFilter::Quotes))
            );
        }
    }

    #[test]
    fn relay_reviews_center_on_the_terminal_and_keep_their_full_actions_clickable() {
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        use npn_core::HostingMode;
        let mut app=AppState::new(AppState::sample_snapshot(),None,OperatorConfig::default());
        app.tab=Tab::Settings;
        for (w,h) in [(46,16),(80,24),(125,34)] {
            for (mode,origin) in [
                (HostingMode::Npn,Some(npn_core::DEFAULT_RELAY_URL)),
                (HostingMode::CustomRelay,None),
                (HostingMode::CustomRelay,Some("https://operator.example.org")),
            ] {
                let mut picker=crate::tui::relay_picker::RelayPicker::new(mode,origin);
                if origin.is_none() {
                    // The landing-page shortcut opens the incomplete form without making an empty request.
                    picker.verify("", "");
                }
                app.modal=Some(Modal::Relay(picker));
                let screen=render_to_string(&mut app,w,h);
                let mut controls=vec![("[Esc] Cancel",KeyCode::Esc)];
                assert_eq!(app.hit.has_action(KeyCode::F(2)), origin.is_some());
                if origin.is_some() { controls.push(("[F2] Verify relay",KeyCode::F(2))); }
                match (mode,origin) {
                    (HostingMode::Npn,_)=>controls.push(("[Enter] Use relay",KeyCode::Enter)),
                    (HostingMode::CustomRelay,None)=>assert!(screen.contains("Enter URL")),
                    _=>{}
                }
                for (label,key) in controls {
                    let (column,row)=screen.lines().enumerate().find_map(|(y,line)|line.find(label)
                        .map(|x|(line[..x].chars().count() as u16,y as u16))).unwrap_or_else(||panic!("{label} at {w}x{h}\n{screen}"));
                    app.hit.track(MouseEvent {kind:MouseEventKind::Moved,column,row,modifiers:KeyModifiers::NONE});
                    assert_eq!(app.hit.focus(),Some(key.into()));
                }
                let top = screen.lines().position(|row| row.contains('╭')).unwrap() as i32;
                let bottom = screen.lines().position(|row| row.contains('╰')).unwrap() as i32;
                assert!((top - (i32::from(h) - 1 - bottom)).abs() <= 1, "off-center relay at {w}×{h}");

            }
        }
    }

    #[test]
    fn onboarding_uses_the_quoted_shortfall_and_only_prompts_to_join_once_funded() {
        let mut snapshot = AppState::sample_snapshot();
        snapshot.listed_on_chain = false;
        snapshot.listing_exists = false;
        snapshot.sol_lamports = 1_000_000;
        snapshot.listing_quote = Some(serde_json::from_value(serde_json::json!({
            "rent": 3_000_000, "fee": 5_000, "wallet_reserve": 1_000_000
        })).unwrap());
        let mut app = AppState::new(snapshot, None, OperatorConfig::default());
        for (w, h) in [(46, 16), (80, 24), (125, 34)] {
            let frame = render_to_string(&mut app, w, h);
            assert!(frame.contains("0.003005 SOL needed to list"));
            assert!(frame.contains("[d] Fund wallet") && frame.contains("[j] Review costs"));
            assert!(!frame.contains("[j] Join network"));
        }
        app.snapshot.sol_lamports = app.snapshot.listing_quote.unwrap().required();
        let frame = render_to_string(&mut app, 80, 24);
        assert!(frame.contains("Ready to join") && frame.contains("[j] Join network"));
        assert!(!frame.contains("[d] Fund wallet"));
    }

    #[test]
    fn dashboard_reflows_and_keeps_navigation_available_during_errors() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.show_toast("The configured provider timed out", true);
        let compact = render_to_string(&mut app, 52, 20);
        for label in [
            "1 Overview",
            "4 Settings",
            "NEIRO earned",
            "Wallet balances",
            "Recent activity",
            "[?] Help",
            "[r] Refresh",
        ] {
            assert!(
                compact.contains(label),
                "{label} missing on compact layout\n{compact}"
            );
        }
        for (w, h) in [
            (32, 15),
            (46, 16),
            (80, 24),
            (118, 27),
            (140, 38),
            (190, 52),
        ] {
            let frame = render_to_string(&mut app, w, h);
            assert_eq!(app.tab_rects.len(), 4);
            let nav = &app.tab_rects;
            assert!(nav
                .windows(2)
                .all(|pair| pair[0].1.y == pair[1].1.y && pair[0].1.right() <= pair[1].1.x));
            if w >= 46 {
                assert!(frame
                    .lines()
                    .nth(nav[0].1.y as usize)
                    .unwrap()
                    .contains("3 Wallet"));
            }
        }
        let expanded = render_to_string(&mut app, 140, 38);
        assert!(
            expanded.lines().next().unwrap().contains("Installation")
                && expanded.lines().next().unwrap().contains("Up ")
        );
        assert!(
            expanded.contains("The configured provider timed out")
                && expanded.contains("[2] View all")
        );
        assert!(
            expanded
                .lines()
                .position(|row| row.contains("Response time"))
                .unwrap()
                < expanded
                    .lines()
                    .position(|row| row.contains("Recent activity"))
                    .unwrap()
        );
        for selected in Tab::ALL {
            app.tab = selected;
            let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
            terminal.draw(|frame| render(frame, &mut app)).unwrap();
            for (tab, rect) in &app.tab_rects {
                assert_eq!(
                    terminal.backend().buffer()[(rect.x, rect.y)]
                        .modifier
                        .contains(Modifier::REVERSED),
                    *tab == selected
                );
            }
        }
    }

    #[test]
    fn modal_quiets_only_the_underlying_screen() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        let mut terminal = Terminal::new(TestBackend::new(100, 30)).unwrap();
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let active = app.tab_rects[0].1;
        let active_cell = (active.x, active.y);
        assert!(terminal.backend().buffer()[active_cell]
            .modifier
            .contains(Modifier::REVERSED));

        app.modal = Some(Modal::Help);
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        let buf = terminal.backend().buffer();
        let backdrop = &buf[active_cell];
        assert_eq!(backdrop.modifier, Modifier::DIM);
        let monochrome = std::env::var_os("NO_COLOR").is_some_and(|value| !value.is_empty());
        assert_eq!(
            backdrop.bg,
            if monochrome {
                ratatui::style::Color::Reset
            } else {
                theme::BG
            }
        );

        let dialog_top = (30 - 16) / 2;
        let title_cell = (0..100)
            .find_map(|x| {
                let cell = &buf[(x, dialog_top)];
                (cell.symbol() == "K").then_some(cell)
            })
            .expect("Help dialog title is visible");
        assert!(title_cell.modifier.contains(Modifier::BOLD));
        assert!(!title_cell.modifier.contains(Modifier::DIM));

        app.modal = None;
        terminal.draw(|frame| render(frame, &mut app)).unwrap();
        assert!(terminal.backend().buffer()[active_cell]
            .modifier
            .contains(Modifier::REVERSED));
        assert!(!terminal.backend().buffer()[active_cell]
            .modifier
            .contains(Modifier::DIM));
    }

    #[test]
    fn activity_reveals_request_methods_and_an_honest_filtered_empty_state() {
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.tab = Tab::Activity;
        let wide = render_to_string(&mut app, 140, 38);
        assert!(
            wide.contains("Transaction")
                && wide.contains("Fee (NEIRO)")
                && wide.contains("Signature")
        );
        assert!(wide.contains("0.5 SOL to 4KmH…aPu7") && wide.contains("0.75 NEIRO to AbFg…q38P"));
        app.tab=Tab::Overview;
        assert!(render_to_string(&mut app,80,24).contains("0.5 SOL to 4KmH…aPu7"));
        app.tab=Tab::Activity;
        app.snapshot
            .recent_activity
            .retain(|i| i.kind == npn_core::ActivityKind::Payment);
        app.activity_filter = super::super::app::ActivityFilter::Quotes;
        let small = render_to_string(&mut app, 44, 16);
        assert!(small.contains("No client quotes yet.") && small.contains("0 events"));
        assert!(!small.contains("No client payments"));
    }

    #[test]
    fn empty_activity_and_unavailable_balances_do_not_display_fixture_values() {
        let mut snapshot = AppState::sample_snapshot();
        snapshot.recent_activity.clear();
        snapshot.latency_history.clear();
        snapshot.balances_known = false;
        let mut app = AppState::new(snapshot, None, OperatorConfig::default());
        let screen = render_to_string(&mut app, 80, 24);
        assert!(screen.contains("No samples yet"));
        assert!(screen.contains("No client payments or quotes yet"));
        app.tab = Tab::Wallet;
        assert!(render_to_string(&mut app, 80, 24).contains("Unavailable"));
        assert_eq!(format_sol(1), "0.000000001");
        assert_eq!(format_units(1,6), "0.000001");
    }

    struct MockAuth(Result<(), npn_core::OwnerAuthError>);
    impl npn_core::OwnerAuthorizer for MockAuth {
        fn authorize(&self, _reason: &str) -> Result<(), npn_core::OwnerAuthError> {
            self.0.clone()
        }
    }

    #[test]
    fn wallet_tab_backup_hierarchy_and_gated_reveal_for_mnemonic_and_raw_wallets() {
        let mnemonic_wallet = npn_core::OperatorWallet::from_mnemonic(
            "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about",
        )
        .unwrap();
        let raw_wallet =
            npn_core::OperatorWallet::from_base58_secret(&mnemonic_wallet.secret_key_b58())
                .unwrap();

        // 1. 12-word wallet: [s] Show recovery phrase appears BEFORE [b] Export encrypted backup
        let mut app_mnemonic = AppState::new(
            AppState::sample_snapshot(),
            Some(crate::tui::app::RecoveryWallet::fixture(mnemonic_wallet)),
            OperatorConfig::default(),
        );
        app_mnemonic.tab = Tab::Wallet;
        let wallet = render_to_string(&mut app_mnemonic, 120, 36);
        assert!(wallet.contains("[v] Recovery") && !wallet.contains("Export encrypted backup"));
        app_mnemonic.modal=Some(Modal::Recovery{has_words:app_mnemonic.has_mnemonic(),backed_up:false,address:app_mnemonic.snapshot.pubkey.clone()});
        let rendered = render_to_string(&mut app_mnemonic, 120, 36);
        app_mnemonic.modal=None;
        let pos_s = rendered
            .find("[s] Show recovery phrase")
            .expect("mnemonic wallet must show [s] primary");
        let pos_b = rendered
            .find("[b] Export encrypted backup")
            .expect("mnemonic wallet must show [b] secondary");
        assert!(
            pos_s < pos_b,
            "[s] must appear before [b] for 12-word wallet"
        );
        assert!(
            !rendered.contains("abandon"),
            "mnemonic words must NEVER leak when modal closed"
        );

        // Cancelled & unavailable auth keep modal closed and words hidden
        crate::tui::trigger_reveal_mnemonic(
            &mut app_mnemonic,
            &MockAuth(Err(npn_core::OwnerAuthError::Cancelled)),
        );
        assert!(app_mnemonic.modal.is_none());
        let after_cancel = render_to_string(&mut app_mnemonic, 120, 36);
        assert!(!after_cancel.contains("abandon"));

        crate::tui::trigger_reveal_mnemonic(
            &mut app_mnemonic,
            &MockAuth(Err(npn_core::OwnerAuthError::Unavailable(
                "No Touch ID".into(),
            ))),
        );
        assert!(app_mnemonic.modal.is_none());

        // Approved auth opens RevealMnemonic modal with numbered words; closing clears them
        crate::tui::trigger_reveal_mnemonic(&mut app_mnemonic, &MockAuth(Ok(())));
        assert!(matches!(app_mnemonic.modal, Some(Modal::RevealMnemonic(_))));
        let revealed = render_to_string(&mut app_mnemonic, 120, 36);
        assert!(revealed.contains("1. abandon"));
        assert!(revealed.contains("12. about"));
        app_mnemonic.modal = None;
        let closed = render_to_string(&mut app_mnemonic, 120, 36);
        assert!(
            !closed.contains("abandon"),
            "closing modal must clear words from screen"
        );

        // Backup auth gating: cancel & unavailable refuse to open Modal::Backup; approved opens it
        crate::tui::trigger_backup_export(
            &mut app_mnemonic,
            &MockAuth(Err(npn_core::OwnerAuthError::Cancelled)),
        );
        assert!(app_mnemonic.modal.is_none());
        crate::tui::trigger_backup_export(
            &mut app_mnemonic,
            &MockAuth(Err(npn_core::OwnerAuthError::Unavailable("Locked".into()))),
        );
        assert!(app_mnemonic.modal.is_none());
        crate::tui::trigger_backup_export(&mut app_mnemonic, &MockAuth(Ok(())));
        assert!(matches!(app_mnemonic.modal, Some(Modal::Backup { .. })));

        // 2. Raw-key wallet: [b] Export encrypted backup is primary, [s] disabled
        let mut app_raw = AppState::new(
            AppState::sample_snapshot(),
            Some(crate::tui::app::RecoveryWallet::fixture(raw_wallet)),
            OperatorConfig::default(),
        );
        app_raw.tab = Tab::Wallet;
        app_raw.modal=Some(Modal::Recovery{has_words:app_raw.has_mnemonic(),backed_up:false,address:app_raw.snapshot.pubkey.clone()});
        let rendered_raw = render_to_string(&mut app_raw, 120, 36);
        app_raw.modal=None;
        assert!(rendered_raw.contains("[b] Export encrypted backup"));
        assert!(rendered_raw.contains("Raw-key wallet"));
        assert!(!rendered_raw.contains("[s] Show recovery phrase"));

        // Pressing [s] on raw-key wallet does NOT open modal even with approved auth
        crate::tui::trigger_reveal_mnemonic(&mut app_raw, &MockAuth(Ok(())));
        assert!(app_raw.modal.is_none());
    }
}
