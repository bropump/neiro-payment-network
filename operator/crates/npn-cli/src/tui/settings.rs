use crate::language::tr;
use zeroize::Zeroize;
use super::{
    app::{AppState, Modal},
    pointer::{HitAction, Pointer},
    theme, ui,
};
use anyhow::{anyhow, bail, ensure, Result};
use crossterm::event::KeyCode;
use npn_core::{EngineCommand, HostingMode, OperatorConfig, PricingConfig, DEFAULT_RELAY_URL};
use ratatui::{
    layout::Rect,
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
    Frame,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsField {
    Language,
    Pricing,
    Cap,
    Rate,
    PolicyFile,
    Programs,
    Mints,
    Signatures,
    Rpc,
    PriceFeed,
    Npn,
    CustomRelay,
    Server,
    Listing,
    Leave,
}

const FIELDS: [SettingsField; 15] = [
    SettingsField::Listing, SettingsField::Leave, SettingsField::Language,
    SettingsField::Programs, SettingsField::Mints, SettingsField::Signatures,
    SettingsField::Pricing, SettingsField::Cap, SettingsField::Rate, SettingsField::PolicyFile,
    SettingsField::Rpc, SettingsField::PriceFeed,
    SettingsField::Npn, SettingsField::CustomRelay, SettingsField::Server,
];

impl SettingsField {
    fn title(self) -> &'static str {
        match self {
            Self::Language => tr("Language"),
            Self::Programs => tr("Programs"),
            Self::Mints => tr("Mints"),
            Self::Signatures => tr("Max signatures"),
            Self::PolicyFile => tr("Edit kora.toml"),
            Self::Pricing => tr("Fee policy"),
            Self::Cap => tr("Sponsor limit"),
            Self::Rate => tr("Request limit"),
            Self::PriceFeed => tr("Price feed"),
            Self::Rpc => tr("Mainnet RPC"),
            Self::Npn => tr("NPN relay"),
            Self::CustomRelay => tr("Custom relay"),
            Self::Server => tr("Direct hosting"),
            Self::Listing => tr("Mainnet listing"),
            Self::Leave => tr("Leave network"),
        }
    }
}

pub fn step(app: &mut AppState, down: bool) {
    let fields = visible_fields(app);
    let i = fields.iter().position(|f| *f == app.settings_field).unwrap_or(0);
    app.settings_field = fields[(i + if down { 1 } else { fields.len() - 1 }) % fields.len()];
}

pub fn verify_relay(app:&mut AppState, field:SettingsField) {
    if !matches!(field,SettingsField::Npn|SettingsField::CustomRelay){return;}
    app.settings_field=field;
    open(app);
    if let Some(Modal::Relay(picker))=&mut app.modal {picker.verify(&app.snapshot.node_id, &app.snapshot.pubkey);}
}

pub fn open(app: &mut AppState) {
    let field = app.settings_field;
    match field {
        SettingsField::Language => app.modal = Some(Modal::Language(super::language_picker::Picker::open())),
        SettingsField::Programs => app.modal = Some(Modal::PolicyList(super::policy_lists::Dialog::programs(&app.config.sponsorship))),
        SettingsField::Mints => app.modal = Some(Modal::PolicyList(super::policy_lists::Dialog::mints(&app.config.sponsorship))),
        SettingsField::Npn => {
            let origin=app.config.last_relay_origin(HostingMode::Npn).unwrap_or(DEFAULT_RELAY_URL);
            app.modal=Some(Modal::Relay(super::relay_picker::RelayPicker::new(HostingMode::Npn,Some(origin))));
        }
        SettingsField::CustomRelay => {
            app.modal=Some(Modal::Relay(super::relay_picker::RelayPicker::new(HostingMode::CustomRelay,app.config.last_relay_origin(HostingMode::CustomRelay))));
        }
        SettingsField::PriceFeed => app.modal = Some(Modal::Prices(super::prices::PriceDialog::new(&app.config))),
        SettingsField::Leave => {
            if !app.snapshot.balances_known {
                app.show_toast(tr("Refresh balances before leaving."), false);
            } else if let Some(quote) = app.snapshot.leave_quote {
                app.modal = Some(Modal::Leave { quote, review_visible: false.into() });
            } else {
                app.show_toast(tr("No verified listing to remove. Refresh and try again."), false);
            }
        }
        SettingsField::Listing => {
            if let Some(quote) = app.snapshot.listing_quote {
                app.modal = Some(Modal::Join { quote, phase: super::app::JoinPhase::Review });
            } else if let Some(error) = app.snapshot.last_error.clone().filter(|_| !app.snapshot.listed_on_chain) {
                app.show_toast(error, true);
            } else {
                let message = if app.snapshot.listed_on_chain {
                    tr("Your published listing is up to date.")
                } else {
                    tr("Refresh the mainnet account to review the listing cost.")
                };
                app.show_toast(message, false);
            }
        }
        _ => app.modal = Some(Modal::Setting(Editor::new(field, &app.config))),
    }
}

fn describe_fee(policy: &PricingConfig) -> String {
    match policy {
        PricingConfig::Margin { markup_bps } => {
            localized!("Cost + {}%", ui::format_units(*markup_bps, 2))
        }
        PricingConfig::Fixed { amount_raw, strict } => localized!("{} NEIRO fixed{}",
            ui::format_units(*amount_raw, 6),
            if *strict { tr(" · cover cost") } else { "" }
        ),
        PricingConfig::Free => tr("Free · you cover the cost").into(),
    }
}

fn visible_fields(app: &AppState) -> Vec<SettingsField> {
    FIELDS.into_iter().filter(|f| *f != SettingsField::Leave || app.snapshot.listing_exists).collect()
}

fn group(field: SettingsField) -> &'static str {
    use SettingsField::*;
    match field {
        Language => tr("Display"),
        Listing | Leave => tr("Your listing"),
        Rpc | PriceFeed => tr("Connections"),
        Npn | CustomRelay | Server => tr("Public hosting"),
        Programs | Mints | Signatures | PolicyFile | Pricing | Cap | Rate => tr("Kora policy"),
    }
}

fn setting_value(app: &AppState, field: SettingsField) -> String {
    use SettingsField::*;
    let hosting = |mode: HostingMode| if app.config.hosting_mode() == mode { tr("Selected") } else { "" }.to_owned();
    match field {
        Language => crate::language::preference().label().into(),
        Listing => if !app.snapshot.balances_known { tr("Refresh to check") } else if app.snapshot.listed_on_chain {
            tr("Published")
        } else if app.snapshot.listing_exists { tr("Changes to review") } else { tr("Not listed") }.into(),
        Leave => tr("Reclaim listing rent").into(),
        Rpc if app.config.effective_rpc_url().is_err() => tr("Add endpoint").into(),
        Rpc => app.config.rpc_display_url(),
        PriceFeed => tr(app.config.price_feed.label()).to_owned(),
        Npn => hosting(HostingMode::Npn),
        CustomRelay => hosting(HostingMode::CustomRelay),
        Server => hosting(HostingMode::PublicServer),
        Programs if app.config.sponsorship.programs.is_all() => tr("All").into(),
        Programs => localized!("{} selected", app.config.sponsorship.programs.as_slice().len()),
        Mints => {
            let count = app.config.sponsorship.mints.iter().filter(|s| s.as_str() != npn_core::NEIRO_MINT).count();
            if count == 0 { "NEIRO".into() } else { format!("NEIRO + {count}") }
        }
        Signatures => app.config.sponsorship.max_signatures.to_string(),
        Pricing => describe_fee(&app.config.pricing),
        Cap => format!("{} SOL", ui::format_units(app.config.max_allowed_lamports, 9)),
        Rate => localized!("{} per second", app.config.rate_limit),
        PolicyFile => tr("Open editor").into(),
    }
}

fn field_help(app: &AppState, field: SettingsField) -> String {
    use SettingsField::*;
    match field {
        Language => tr("Choose a language or follow the system.").into(),
        Listing if app.snapshot.listed_on_chain => localized!("[y] Copy listing URL   {}", app.snapshot.relay_url),
        Listing if app.snapshot.listing_exists => tr("Review your changes before updating the mainnet listing.").into(),
        Listing => tr("Review the network fee and rent. Leaving refunds the listing rent.").into(),
        Leave => tr("Remove this installation’s listing and reclaim its rent. Other installations can keep using this wallet.").into(),
        Rpc => app.rpc_probe.as_ref().map(|p| format!("{} · {} ms", p.detail, p.latency_ms))
            .unwrap_or_else(|| tr("Your Solana mainnet endpoint. [t] tests the saved connection.").into()),
        PriceFeed => tr("Choose NPN or Jupiter, check the price, or manage your Jupiter API key.").into(),
        Npn => tr("NPN provides a public URL for this installation.").into(),
        CustomRelay => tr("Connect this operator to an existing HTTPS relay.").into(),
        Server => tr("Use the HTTPS address supplied by your VPS or hosting platform.").into(),
        Programs => tr("Allow all programs or select specific program IDs.").into(),
        Mints => tr("Manage supported mints. Fees are paid in NEIRO.").into(),
        Signatures => tr("Maximum signatures per transaction, including the operator.").into(),
        Pricing => tr("Charge a margin or a fixed NEIRO amount, or sponsor the full fee.").into(),
        Cap => tr("Maximum SOL your operator will cover for one transaction.").into(),
        Rate => tr("Maximum incoming requests your operator accepts each second.").into(),
        PolicyFile => npn_core::policy::path().map(|p| p.display().to_string()).unwrap_or_else(|_| tr("Run npn kora path to find your policy file.").into()),
    }
}

pub fn render(frame: &mut Frame, area: Rect, app: &mut AppState) {
    use ratatui::layout::Margin;
    let fields = visible_fields(app);
    if !fields.contains(&app.settings_field) {
        app.settings_field = SettingsField::Listing;
    }
    let body = area.inner(Margin { horizontal: if area.width >= 70 { 2 } else { 1 }, vertical: 0 });
    if body.is_empty() { return; }
    let selected = fields.iter().position(|f| *f == app.settings_field).unwrap_or_default();
    // Wide windows have room between groups. Smaller windows dedicate those rows to controls.
    let grouped_height = fields.len() as u16 + 5;
    let detail_rows = if body.height > grouped_height {
        (body.height - grouped_height).min(3)
    } else if body.height >= 8 { 2 } else { 1 };
    let list_height = body.height.saturating_sub(detail_rows).max(1);
    let grouping = usize::from(list_height) >= fields.len() + 5;
    let spaced = usize::from(list_height) >= fields.len() + 9;
    let first = selected.saturating_sub(usize::from(list_height - 1));
    let mut previous = "";
    let mut y = body.y;
    for (i,field) in fields.iter().copied().enumerate().skip(first) {
        let group = group(field);
        if grouping && group != previous {
            if spaced && !previous.is_empty() { y += 1; }
            ui::section(frame, Rect::new(body.x, y, body.width, 1), group);
            y += 1;
        }
        previous = group;
        if y >= body.y + list_height { break; }
        let row = Rect::new(body.x, y, body.width, 1);
        y += 1;
        let active = field == app.settings_field;
        app.hit.bind(row, HitAction::Settings(field));
        let style = if active { theme::control() }
            else if !grouping && i % 2 == 1 {
                theme::bg_style().bg(theme::STRIPE)
            } else { theme::bg_style() };
        let label_style = if app.hit.hovered(row) { theme::hover_style() }
            else if active { style.patch(theme::sky_bold()) } else { style };
        let value = setting_value(app, field);
        let value_style = style.patch(if value == tr("Selected") || value == tr("Published") {
            theme::accent_bold()
        } else if active { theme::strong() } else { theme::muted_style() });
        frame.render_widget(Block::default().style(style), row);
        let marker = if active { "▸ " } else { "  " };
        let label_width = if body.width >= 72 { 26 } else { 20.min(body.width / 2) };
        let verify = matches!(field, SettingsField::Npn | SettingsField::CustomRelay);
        let has_shortcut = body.width >= 70 && active;
        let action_width = if verify {
            (if has_shortcut { 18 } else { 13 }).min(body.width.saturating_sub(label_width))
        } else { 0 };
        let available = body.width.saturating_sub(label_width + action_width);
        let value_width = available;
        frame.render_widget(Paragraph::new(format!("{marker}{}", field.title())).style(label_style),
            Rect::new(body.x, row.y, label_width, 1));
        frame.render_widget(Paragraph::new(value).style(value_style),
            Rect::new(body.x + label_width, row.y, value_width, 1));
        if verify {
            let rect = Rect::new(body.x + label_width + value_width, row.y, action_width, 1);
            app.hit.bind(rect, HitAction::VerifyRelay(field));
            let style = if app.hit.hovered(rect) { theme::hover_style() } else { theme::panel_style().patch(theme::sky_bold()) };
            let label = if has_shortcut { tr("[F2] Verify relay") } else { tr("Verify relay") };
            frame.render_widget(Paragraph::new(label).centered().style(style), rect);
        }
    }

    if list_height >= body.height { return; }
    let detail_y = body.y + list_height;
    let scroll = fields.len() > usize::from(list_height);
    if scroll {
        let w = body.width.min(7);
        let next = Rect::new(body.right() - w, detail_y, w, 1);
        let prev = Rect::new(next.x.saturating_sub(w).max(body.x), detail_y, w, 1);
        ui::action(frame, prev, &mut app.hit, KeyCode::Up.into(), tr("↑ Prev"), false);
        ui::action(frame, next, &mut app.hit, KeyCode::Down.into(), tr("↓ Next"), false);
    }
    if app.settings_field == SettingsField::Listing && app.snapshot.listed_on_chain
        && body.width >= 32 && detail_rows >= 2 && !scroll {
        let y = detail_y + detail_rows - 2;
        ui::action(frame, Rect::new(body.x, y, 22, 1), &mut app.hit,
            KeyCode::Char('y').into(), tr("[y] Copy listing URL"), false);
        let url = app.snapshot.relay_url.as_str();
        let shown = if url.len() > body.width as usize {
            format!("{}…", url.chars().take(body.width as usize - 1).collect::<String>())
        } else { url.to_owned() };
        frame.render_widget(Paragraph::new(shown).style(theme::muted_style()),
            Rect::new(body.x, y+1, body.width, 1));
    } else if detail_rows > 1 {
        let inset = u16::from(scroll || detail_rows == 3);
        let bounds = Rect::new(body.x, detail_y + inset, body.width, detail_rows - inset);
        frame.render_widget(Paragraph::new(field_help(app, app.settings_field))
            .style(theme::muted_style()).wrap(Wrap { trim: true }), bounds);
    } else {
        let width = body.width.saturating_sub(if scroll { 15 } else { 0 });
        frame.render_widget(Paragraph::new(field_help(app, app.settings_field)).style(theme::muted_style()),
            Rect::new(body.x, detail_y, width, 1));
    }
}

pub struct Editor {
    field: SettingsField,
    value: String,
    replace: bool,
    choice: usize,
    strict: bool,
    error: Option<String>,
}

impl Drop for Editor { fn drop(&mut self) {self.value.zeroize();} }

impl Editor {
    fn new(field: SettingsField, cfg: &OperatorConfig) -> Self {
        let (choice, value) = match field {
            SettingsField::Pricing => match &cfg.pricing {
                PricingConfig::Margin { markup_bps } => (0, ui::format_units(*markup_bps, 2)),
                PricingConfig::Fixed { amount_raw, .. } => (1, ui::format_units(*amount_raw, 6)),
                PricingConfig::Free => (2, String::new()),
            },
            SettingsField::Rpc => (0, String::new()),
            SettingsField::Signatures => (0, cfg.sponsorship.max_signatures.to_string()),
            SettingsField::Cap => (0, ui::format_units(cfg.max_allowed_lamports, 9)),
            SettingsField::Rate => (0, cfg.rate_limit.to_string()),
            SettingsField::Server if cfg.hosting_mode() == HostingMode::PublicServer => {
                (0, cfg.relay_url.clone())
            }
            _ => (0, String::new()),
        };
        let strict = !matches!(cfg.pricing, PricingConfig::Fixed { strict: false, .. });
        Self {
            field,
            value,
            replace: true,
            choice,
            strict,
            error: None,
        }
    }

    fn choices(&self) -> &'static [&'static str] {
        match self.field {
            SettingsField::Pricing => &["Margin", "Fixed NEIRO", "Free"],
            _ => &[],
        }
    }

    fn amount_label(&self) -> Option<&'static str> {
        match (self.field, self.choice) {
            (SettingsField::Pricing, 0) => Some(tr("Markup (%)")),
            (SettingsField::Pricing, 1) => Some(tr("Fee (NEIRO)")),
            (SettingsField::Signatures, _) => Some(tr("Signatures per transaction")),
            (SettingsField::Cap, _) => Some(tr("Sponsor limit (SOL)")),
            (SettingsField::Rate, _) => Some(tr("Requests per second")),
            (SettingsField::Rpc, _) => Some(tr("Private HTTPS URL")),
            (SettingsField::Server, _) => Some(tr("Public HTTPS URL")),
            _ => None,
        }
    }

    fn hint(&self) -> &'static str {
        match (self.field,self.choice) {
            (SettingsField::Pricing,0) => tr("Charge the SOL cost you sponsor plus a percentage, paid in NEIRO."),
            (SettingsField::Pricing,1) => tr("Charge the same NEIRO amount for each sponsored transaction."),
            (SettingsField::Pricing,_) => tr("You pay the network fee. Clients pay you zero NEIRO."),
            (SettingsField::Signatures,_) => tr("Includes the operator signature."),
            (SettingsField::Rate,_) => tr("Limit how many requests Kora accepts each second."),
            (SettingsField::Cap,_) => tr("The most SOL your operator can spend sponsoring one transaction."),
            (SettingsField::Rpc,_) => tr("Paste your provider’s HTTPS endpoint. Kora verifies it against Solana mainnet."),
            (SettingsField::Npn,_) => tr("NPN automatically supplies your public URL after you list. No Cloudflare account is required. Your operator opens an outbound tunnel to relay.neiropay.com."),
            (SettingsField::Server,_) => tr("Use your host’s public HTTPS URL. Railway sets PORT. On a VPS, proxy to 127.0.0.1:8080."),
            _ => "",
        }
    }

    pub(super) fn key(
        &mut self,
        k: KeyCode,
        cfg: &OperatorConfig,
    ) -> Result<Option<EngineCommand>> {
        let choices = self.choices().len();
        let selection = match k {
            KeyCode::Right | KeyCode::Tab if choices > 0 => Some((self.choice + 1) % choices),
            KeyCode::Left | KeyCode::BackTab if choices > 0 => {
                Some((self.choice + choices - 1) % choices)
            }
            KeyCode::F(n @ 1..=3) if n as usize <= choices => Some(n as usize - 1),
            _ => None,
        };
        self.error = None;
        if let Some(next) = selection {
            if next != self.choice {
                self.choice = next;
                self.value.zeroize();
                self.value = match (&cfg.pricing, self.field, next) {
                    (PricingConfig::Margin { markup_bps }, SettingsField::Pricing, 0) => {
                        ui::format_units(*markup_bps, 2)
                    }
                    (PricingConfig::Fixed { amount_raw, .. }, SettingsField::Pricing, 1) => {
                        ui::format_units(*amount_raw, 6)
                    }
                    _ => String::new(),
                };
                self.replace = true;
            }
        } else if k == KeyCode::F(4) && self.field == SettingsField::Pricing && self.choice == 1 {
            self.strict = !self.strict;
        } else if k == KeyCode::Enter {
            return match self.command(cfg) {
                Ok(command) => Ok(Some(command)),
                Err(error) => {
                    self.error = Some(error.to_string());
                    Ok(None)
                }
            };
        } else if self.amount_label().is_some()
            && (matches!(k, KeyCode::Backspace) || matches!(k,KeyCode::Char(c) if !c.is_control()))
        {
            if self.replace {
                self.value.clear();
                self.replace = false;
            }
            super::edit(&mut self.value, k);
        }
        Ok(None)
    }

    fn command(&self, cfg: &OperatorConfig) -> Result<EngineCommand> {
        let mut next = cfg.clone();
        let value = self.value.trim();
        match self.field {
            SettingsField::Pricing => {
                next.pricing = match self.choice {
                    0 => PricingConfig::Margin {
                        markup_bps: units(value, 2)?,
                    },
                    1 => PricingConfig::Fixed {
                        amount_raw: units(value, 6)?,
                        strict: self.strict,
                    },
                    _ => PricingConfig::Free,
                }
            }
            SettingsField::Signatures => {
                let max = units(value, 0)?;
                ensure!(max > 0, tr("Enter at least one signature"));
                next.sponsorship.max_signatures = max;
                return Ok(EngineCommand::UpdateSponsorship(next.sponsorship));
            }
            SettingsField::Cap => next.max_allowed_lamports = units(value, 9)?,
            SettingsField::Rate => next.rate_limit = units(value, 0)?,
            SettingsField::Rpc => {
                ensure!(!next.rpc_is_mounted(), tr("Change the mounted RPC file and restart the operator"));
                npn_core::validate_rpc_url(value)?;
                return Ok(EngineCommand::UpdateRpc(value.to_owned()));
            }
            SettingsField::Npn => {
                return Ok(EngineCommand::UpdateHosting(
                    HostingMode::Npn,
                    DEFAULT_RELAY_URL.to_owned(),
                ))
            }
            SettingsField::Server => {
                ensure!(!value.is_empty(), tr("Enter your server's public HTTPS origin"));
                next.relay_url = value.to_owned();
                let origin = next.normalized_relay_origin()?;
                ensure!(
                    origin.starts_with("https://"),
                    tr("The public origin must use HTTPS")
                );
                return Ok(EngineCommand::UpdateHosting(
                    HostingMode::PublicServer,
                    origin,
                ));
            }
            _ => bail!(tr("Choose a setting")),
        }
        next.validate()?;
        Ok(EngineCommand::UpdatePolicy {
            pricing: next.pricing,
            cap: next.max_allowed_lamports,
            rate: next.rate_limit,
        })
    }
}

fn units(input: &str, places: u32) -> Result<u64> {
    let (whole, fraction) = input.split_once('.').unwrap_or((input, ""));
    ensure!(
        !whole.is_empty()
            && whole.bytes().all(|c| c.is_ascii_digit())
            && fraction.bytes().all(|c| c.is_ascii_digit()),
        tr("Enter a nonnegative number")
    );
    ensure!(
        fraction.len() <= places as usize,
        localized!("Use at most {places} decimal places", places)
    );
    let integer = whole
        .parse::<u64>()
        .map_err(|_| anyhow!(tr("Amount is too large")))?;
    let fraction_units = if fraction.is_empty() {
        0
    } else {
        fraction.parse::<u64>()? * 10u64.pow(places - fraction.len() as u32)
    };
    integer
        .checked_mul(10u64.pow(places))
        .and_then(|v| v.checked_add(fraction_units))
        .ok_or_else(|| anyhow!(tr("Amount is too large")))
}

/// Content-sized panel shared by terminal settings and their confirmation screens.
pub(super) struct SettingsDialog {
    area: Rect,
    width: u16,
    rows: Vec<FormRow>,
}

enum FormRow {
    Text(Line<'static>),
    Actions(Vec<(KeyCode, String, bool)>),
}

impl SettingsDialog {
    pub fn new(area: Rect) -> Self {
        Self {
            area,
            width: area.width.saturating_sub(2).min(66).saturating_sub(4),
            rows: Vec::new(),
        }
    }

    pub fn gap(&mut self) {
        self.rows.push(FormRow::Text(Line::default()));
    }

    pub fn text(&mut self, text: &str, style: ratatui::style::Style) {
        let width = usize::from(self.width.max(1));
        for paragraph in text.lines() {
            let mut line = String::new();
            for word in paragraph.split_whitespace() {
                if !line.is_empty()
                    && Line::raw(line.as_str()).width() + 1 + Line::raw(word).width() > width
                {
                    self.rows.push(FormRow::Text(Line::styled(
                        std::mem::take(&mut line),
                        style,
                    )));
                }
                if !line.is_empty() {
                    line.push(' ');
                }
                for ch in word.chars() {
                    if Line::raw(line.as_str()).width() + Line::raw(ch.to_string()).width() > width
                    {
                        self.rows.push(FormRow::Text(Line::styled(
                            std::mem::take(&mut line),
                            style,
                        )));
                    }
                    line.push(ch);
                }
            }
            self.rows.push(FormRow::Text(Line::styled(line, style)));
        }
    }

    pub fn input(&mut self, label: &str, value: &str) {
        self.rows.push(FormRow::Text(Line::styled(label.to_owned(), theme::muted_style())));
        let available = usize::from(self.width.saturating_sub(3));
        let tail = if Line::raw(value).width() <= available {
            value.to_owned()
        } else {
            let suffix: String = value.chars().rev().take(available.saturating_sub(1)).collect();
            format!("…{}", suffix.chars().rev().collect::<String>())
        };
        let row = Line::from(vec![
            Span::styled(" › ", theme::sky_bold()), Span::styled(tail, theme::strong()),
        ]).style(theme::bg_style());
        self.rows.push(FormRow::Text(row));
    }

    pub fn value(&mut self, label: &str, value: &str) {
        if label.len() + 2 + value.len() > self.width as usize {
            self.text(label, theme::muted_style());
            self.text(value, theme::sky_bold());
        } else {
            let pad = (self.width as usize)
                .saturating_sub(label.len() + value.len())
                .min(23usize.saturating_sub(label.len()))
                .max(2);
            self.rows.push(FormRow::Text(Line::from(vec![
                Span::styled(format!("{label}{}", " ".repeat(pad)), theme::muted_style()),
                Span::styled(value.to_string(), theme::strong()),
            ])));
        }
    }

    pub fn actions(&mut self, items: &[(KeyCode, &str, bool)]) {
        let mut row = Vec::new();
        let mut width = 0;
        for &(key, label, primary) in items {
            let button = Line::raw(label).width() + 2;
            if !row.is_empty() && width + button > self.width as usize {
                self.rows.push(FormRow::Actions(std::mem::take(&mut row)));
                width = 0;
            }
            row.push((key, label.to_owned(), primary));
            width += button + 1;
        }
        if !row.is_empty() {
            self.rows.push(FormRow::Actions(row));
        }
    }

    pub fn finish(
        mut self,
        frame: &mut Frame,
        hit: &mut Pointer,
        title: &str,
        footer: &[(KeyCode, &str, bool)],
    ) -> bool {
        let content = self.rows.len();
        if !footer.is_empty() {
            self.gap();
            self.actions(footer);
        }
        let width = self.width + 4;
        let height = (self.rows.len() as u16 + 2).min(self.area.height.saturating_sub(2));
        let rect = Rect::new(
            self.area.x + self.area.width.saturating_sub(width) / 2,
            self.area.y + self.area.height.saturating_sub(height) / 2,
            width.min(self.area.width),
            height,
        );
        let bounds = ui::dialog(frame, rect, title).inner(ratatui::layout::Margin {
            horizontal: 1,
            vertical: 0,
        });
        if self.rows.len() > bounds.height as usize || bounds.width < 18 {
            frame.render_widget(
                Paragraph::new(tr("Enlarge the terminal to see all details."))
                    .wrap(Wrap { trim: true }),
                bounds,
            );
            if bounds.height >= 2 {
                ui::action(
                    frame,
                    Rect::new(bounds.x, bounds.bottom() - 1, bounds.width, 1),
                    hit,
                    KeyCode::Esc.into(),
                    tr("[Esc] Cancel"),
                    false,
                );
            }
            return false;
        }
        for (i, row) in self.rows.into_iter().enumerate() {
            let y = bounds.y + i as u16;
            match row {
                FormRow::Text(line) => frame.render_widget(
                    Paragraph::new(line),
                    Rect::new(bounds.x, y, bounds.width, 1),
                ),
                FormRow::Actions(items) => {
                    let total = items
                        .iter()
                        .map(|(_, label, _)| Line::raw(label.as_str()).width() as u16 + 2)
                        .sum::<u16>()
                        + (items.len() as u16).saturating_sub(1);
                    let mut x = if i > content {
                        bounds.right().saturating_sub(total).max(bounds.x)
                    } else {
                        bounds.x
                    };
                    for (key, label, primary) in items {
                        let width = (Line::raw(label.as_str()).width() as u16 + 2)
                            .min(bounds.right().saturating_sub(x));
                        ui::action(
                            frame,
                            Rect::new(x, y, width, 1),
                            hit,
                            key.into(),
                            &label,
                            primary,
                        );
                        x += width + 1;
                    }
                }
            }
        }
        true
    }
}

pub fn render_editor(frame: &mut Frame, area: Rect, editor: &Editor, hit: &mut Pointer) {
    use KeyCode::*;
    let mut panel = SettingsDialog::new(area);
    if editor.field == SettingsField::Pricing {
        let choices = [
            (F(1), tr("[F1] Margin"), editor.choice == 0),
            (F(2), tr("[F2] Fixed"), editor.choice == 1),
            (F(3), tr("[F3] Free"), editor.choice == 2),
        ];
        panel.actions(&choices);
        panel.gap();
    }
    panel.text(editor.hint(), theme::muted_style());
    if let Some(label) = editor.amount_label() {
        let value = if editor.field == SettingsField::Rpc {
            if editor.value.is_empty() {
                tr("Enter endpoint").into()
            } else {
                "•".repeat(editor.value.chars().count().min(12))
            }
        } else if editor.value.is_empty() {
            if editor.field == SettingsField::Server {
                "https://".into()
            } else {
                tr("Enter amount").into()
            }
        } else {
            editor.value.clone()
        };
        panel.gap();
        panel.input(label, &value);
    }
    if editor.field == SettingsField::Pricing && editor.choice == 1 {
        panel.actions(&[(
            F(4),
            if editor.strict {
                tr("[F4] Cover network cost   On")
            } else {
                tr("[F4] Cover network cost   Off")
            },
            false,
        )]);
    }
    if let Some(error) = &editor.error {
        panel.text(error, theme::rose_bold());
    }
    let apply = match editor.field {
        SettingsField::Rpc => tr("[Enter] Verify & save"),
        SettingsField::Server => tr("[Enter] Use address"),
        _ => tr("[Enter] Apply & restart"),
    };
    panel.finish(
        frame,
        hit,
        editor.field.title(),
        &[(Esc, tr("[Esc] Cancel"), false), (Enter, apply, true)],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_editors_and_listing_reviews_show_complete_actions_and_costs() {
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        let mut term = Terminal::new(TestBackend::new(46, 16)).unwrap();
        let mut screen = |state: &mut AppState| {
            term.draw(|frame| ui::render(frame, state)).unwrap();
            let b = term.backend().buffer();
            (0..16)
                .map(|y| (0..46).map(|x| b[(x, y)].symbol()).collect::<String>())
                .collect::<Vec<_>>()
                .join("\n")
        };
        for field in [
            SettingsField::Rpc,
            SettingsField::Server,
            SettingsField::Pricing,
            SettingsField::Cap,
            SettingsField::Rate,
        ] {
            let mut editor = Editor::new(field, &app.config);
            if field == SettingsField::Pricing {
                editor.key(KeyCode::F(2), &app.config).unwrap();
                editor.key(KeyCode::Enter, &app.config).unwrap();
            }
            app.modal = Some(Modal::Setting(editor));
            let out = screen(&mut app);
            for label in [
                "[Esc] Cancel",
                match field {
                    SettingsField::Rpc => "[Enter] Verify & save",
                    SettingsField::Server => "[Enter] Use address",
                    _ => "[Enter] Apply & restart",
                },
            ] {
                assert!(out.contains(label), "{field:?}: {out}");
            }
            assert!(app.hit.has_action(KeyCode::Enter));
            if field == SettingsField::Pricing {
                assert!(
                    out.contains("[F4] Cover network cost")
                        && out.contains("Enter a nonnegative number")
                );
            }
        }
        let mut q = npn_core::register::ListingQuote::default();
        q.fee = 5000;
        q.rent = 7000000;
        q.fee_account_rent = 2_000_000;
        q.wallet_reserve = 890880;
        app.snapshot.sol_lamports = q.required();
        app.snapshot.relay_url = format!("https://example.workers.dev/n/{}", app.snapshot.node_id);
        app.modal = Some(Modal::Join { quote: q, phase: super::super::app::JoinPhase::Review });
        let out = screen(&mut app);
        for amount in [
            "0.000005 SOL",
            "0.005 SOL",
            "0.002 SOL",
            "0.00089088 SOL",
            "[Enter] Publish listing",
        ] {
            assert!(out.contains(amount));
        }
        assert!(app.hit.has_action(KeyCode::Enter));
        app.modal = Some(Modal::Join { quote: q, phase: super::super::app::JoinPhase::Submitting });
        assert!(screen(&mut app).contains("Publishing listing to Solana mainnet"));
        app.modal = Some(Modal::Join { quote: q, phase: super::super::app::JoinPhase::Confirmed("5TestSig123".into()) });
        let conf = screen(&mut app);
        assert!(conf.contains("Listed on Solana mainnet") && conf.contains("5TestSig123") && conf.contains("[o] Orb link"));
        app.modal = Some(Modal::Join { quote: q, phase: super::super::app::JoinPhase::Failed("Timed out reaching relay".into()) });
        let fail = screen(&mut app);
        assert!(fail.contains("Listing did not publish") && fail.contains("Timed out reaching relay") && fail.contains("[Enter] Retry"));
        app.modal = Some(Modal::Join { quote: q, phase: super::super::app::JoinPhase::Review });
        app.snapshot.sol_lamports = 0;
        assert!(screen(&mut app).contains("Add 0.00789588 SOL"));
        assert!(!app.hit.has_action(KeyCode::Enter));
        app.snapshot.sol_lamports = q.required();
        app.snapshot.relay_url = format!("https://example.org/{}", "a".repeat(900));
        assert!(screen(&mut app).contains("Enlarge the terminal"));
        assert!(!app.hit.has_action(KeyCode::Enter));
    }

    #[test]
    fn settings_rows_and_verify_actions_remain_clickable_at_all_terminal_sizes() {
        use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        use ratatui::{backend::TestBackend, Terminal};
        let mut app = AppState::new(AppState::sample_snapshot(), None, OperatorConfig::default());
        app.tab = super::super::app::Tab::Settings;
        for (width, height) in [(46, 16), (80, 24), (125, 34)] {
            let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
            for field in FIELDS {
                app.settings_field = field;
                terminal.draw(|f| ui::render(f, &mut app)).unwrap();
                let buffer = terminal.backend().buffer();
                let rows: Vec<String> = (0..height)
                    .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect())
                    .collect();
                let y = rows.iter().position(|row| row.contains(field.title())).unwrap_or_else(|| panic!("{field:?} at {width}×{height}\n{}", rows.join("\n")));
                let aim = |label: &str| MouseEvent {
                    kind: MouseEventKind::Moved,
                    column: rows[y][..rows[y].find(label).unwrap()].chars().count() as u16,
                    row: y as u16,
                    modifiers: KeyModifiers::NONE,
                };
                app.hit.track(aim(field.title()));
                assert_eq!(app.hit.focus(), Some(HitAction::Settings(field)));
                if matches!(field, SettingsField::Npn | SettingsField::CustomRelay) {
                    app.hit.track(aim("Verify relay"));
                    assert_eq!(app.hit.focus(), Some(HitAction::VerifyRelay(field)));
                }
                assert!(rows.iter().all(|row| !row.contains("Selected setting")));
                if height >= 34 {
                    assert!(rows.iter().any(|row| row.contains("Kora policy")));
                }
            }
        }
    }

    #[test]
    fn amount_editing_uses_exact_asset_precision() {
        assert_eq!(units("0.000000001", 9).unwrap(), 1);
        assert_eq!(units("0.000001", 6).unwrap(), 1);
        assert_eq!(units("12.34", 2).unwrap(), 1234);
        for value in [
            "-1",
            "1.0000001",
            "2e4",
            "NaN",
            "18446744073709551616",
            "1 2",
        ] {
            assert!(units(value, 6).is_err());
        }
    }

    #[test]
    fn fee_policy_changes_include_strictness_and_validate_before_dispatch() {
        let cfg = OperatorConfig::default();
        let mut editor = Editor::new(SettingsField::Pricing, &cfg);
        editor.key(KeyCode::F(2), &cfg).unwrap();
        assert!(editor.command(&cfg).is_err());
        for c in "1.25".chars() {
            editor.key(KeyCode::Char(c), &cfg).unwrap();
        }
        assert!(matches!(
            editor.command(&cfg),
            Ok(EngineCommand::UpdatePolicy {
                pricing: PricingConfig::Fixed {
                    amount_raw: 1_250_000,
                    strict: true
                },
                ..
            })
        ));
        editor.key(KeyCode::F(4), &cfg).unwrap();
        assert!(matches!(
            editor.command(&cfg),
            Ok(EngineCommand::UpdatePolicy {
                pricing: PricingConfig::Fixed { strict: false, .. },
                ..
            })
        ));
        editor.key(KeyCode::F(3), &cfg).unwrap();
        assert!(matches!(
            editor.command(&cfg),
            Ok(EngineCommand::UpdatePolicy {
                pricing: PricingConfig::Free,
                ..
            })
        ));
    }

    #[test]
    fn public_host_and_managed_relay_issue_distinct_commands() {
        let cfg = OperatorConfig::default();
        let mut direct = Editor::new(SettingsField::Server, &cfg);
        assert!(direct.command(&cfg).is_err());
        direct.value = "https://example.up.railway.app/".into();
        assert!(
            matches!(direct.command(&cfg), Ok(EngineCommand::UpdateHosting(HostingMode::PublicServer, ref url)) if url == "https://example.up.railway.app")
        );
        assert!(
            matches!(Editor::new(SettingsField::Npn,&cfg).command(&cfg), Ok(EngineCommand::UpdateHosting(HostingMode::Npn, ref url)) if url == DEFAULT_RELAY_URL)
        );
    }
}
