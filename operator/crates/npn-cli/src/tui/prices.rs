use crate::language::tr;
use super::ui::wrap_lines;
use super::{pointer::Pointer, theme, ui};
use crossterm::event::KeyCode;
use npn_core::{prices::PriceRequest, OperatorConfig, PriceFeed};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Paragraph},
    Frame,
};
use std::sync::atomic::{AtomicU64, Ordering};
use zeroize::{Zeroize, Zeroizing};

static SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Feeds,
    Key,
    Edit { select: bool },
    Delete,
}

pub enum Action {
    Close,
    Request(u64, PriceRequest),
}

pub struct PriceDialog {
    active: PriceFeed,
    selected: PriceFeed,
    has_key: bool,
    page: Page,
    input: Zeroizing<String>,
    pending: Option<(u64, Page, bool)>,
    message: Option<(bool, String)>,
}

impl PriceDialog {
    pub fn new(cfg: &OperatorConfig) -> Self {
        Self {
            active: cfg.price_feed,
            selected: cfg.price_feed,
            has_key: cfg.has_jupiter_key(),
            page: Page::Feeds,
            input: Zeroizing::new(String::new()),
            pending: None,
            message: None,
        }
    }

    fn go(&mut self, page: Page) {
        self.input.zeroize();
        self.message = None;
        self.page = page;
    }

    fn request(&mut self, action: PriceRequest, done: Page, progress: &str) -> Option<Action> {
        let id = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        self.pending = Some((id, done, matches!(action, PriceRequest::Delete)));
        self.message = Some((false, progress.to_owned()));
        Some(Action::Request(id, action))
    }

    pub fn complete(
        &mut self,
        id: u64,
        result: &Result<String, String>,
        cfg: &OperatorConfig,
    ) -> bool {
        let Some((request, done, reset_selection)) = self.pending else {
            return false;
        };
        if request != id {
            return false;
        }
        self.pending = None;
        self.active = cfg.price_feed;
        self.has_key = cfg.has_jupiter_key();
        match result {
            Ok(msg) => {
                if self.page != done {
                    self.go(done);
                }
                if reset_selection {
                    self.selected = self.active;
                }
                self.message = Some((false, msg.clone()));
            }
            Err(err) => self.message = Some((true, err.clone())),
        }
        true
    }

    pub fn editing_key(&self) -> bool {
        matches!(self.page, Page::Edit { .. })
    }

    pub fn paste(&mut self, value: &str) {
        if self.pending.is_some() || !self.editing_key() {
            return;
        }
        let value = value.trim();
        if value.is_empty()
            || self.input.len() + value.len() > 1024
            || !value.bytes().all(|b| b.is_ascii_graphic())
        {
            self.message = Some((true, tr("Paste one Jupiter API key.").into()));
            return;
        }
        self.input.push_str(value);
        self.message = None;
    }

    pub fn key(&mut self, key: KeyCode) -> Option<Action> {
        use KeyCode::*;
        if self.pending.is_some() {
            return None;
        }
        if key == Esc {
            let next = match self.page {
                Page::Feeds => return Some(Action::Close),
                Page::Key | Page::Edit { select: true } => Page::Feeds,
                Page::Edit { select: false } if !self.has_key => Page::Feeds,
                Page::Edit { .. } | Page::Delete => Page::Key,
            };
            self.go(next);
            return None;
        }
        match (self.page, key) {
            (Page::Feeds, F(1) | Char('n')) => {
                self.selected = PriceFeed::Npn;
                self.message = None;
            }
            (Page::Feeds, F(2) | Char('j')) => {
                self.selected = PriceFeed::Jupiter;
                self.message = None;
            }
            (Page::Feeds, Left | Right | Tab | BackTab) => {
                self.selected = if self.selected == PriceFeed::Npn {
                    PriceFeed::Jupiter
                } else {
                    PriceFeed::Npn
                };
                self.message = None;
            }
            (Page::Feeds, F(3) | Char('k')) => self.go(if self.has_key {
                Page::Key
            } else {
                Page::Edit { select: false }
            }),
            (Page::Feeds, Enter) if self.active != self.selected => {
                if self.selected == PriceFeed::Jupiter && !self.has_key {
                    self.go(Page::Edit { select: true });
                } else {
                    return self.request(
                        PriceRequest::Select(self.selected),
                        Page::Feeds,
                        tr("Applying price feed…"),
                    );
                }
            }
            (Page::Feeds, F(5) | Char('c') | Enter) => {
                if self.selected == PriceFeed::Jupiter && !self.has_key {
                    self.message = Some((true, tr("Add a Jupiter key to check its price.").into()));
                } else {
                    return self.request(
                        PriceRequest::Check(self.selected),
                        Page::Feeds,
                        tr("Checking NEIRO and SOL prices…"),
                    );
                }
            }
            (Page::Key, F(5) | Char('v') | Enter) => {
                return self.request(
                    PriceRequest::Verify(None),
                    Page::Key,
                    tr("Verifying saved key with Jupiter…"),
                )
            }
            (Page::Key, F(3) | Char('r')) => self.go(Page::Edit { select: false }),
            (Page::Key, F(4) | Char('d')) => self.go(Page::Delete),
            (Page::Delete, Enter) => {
                return self.request(PriceRequest::Delete, Page::Feeds, tr("Deleting key…"))
            }
            (Page::Edit { .. }, Char(c)) if !c.is_control() && self.input.len() < 2048 => {
                self.input.push(c);
                self.message = None;
            }
            (Page::Edit { .. }, Backspace) => {
                self.input.pop();
                self.message = None;
            }
            (Page::Edit { select }, Enter | F(5) | F(3)) => {
                if self.input.is_empty() {
                    self.message = Some((true, tr("Enter your Jupiter API key.").into()));
                    return None;
                }
                if key == F(5) {
                    return self.request(
                        PriceRequest::Verify(Some(self.input.clone())),
                        self.page,
                        tr("Verifying entered key with Jupiter…"),
                    );
                }
                let select = select && key != F(3);
                let done = if select { Page::Feeds } else { Page::Key };
                return self.request(
                    PriceRequest::Save {
                        key: self.input.clone(),
                        select,
                    },
                    done,
                    tr("Saving key…"),
                );
            }
            _ => (),
        }
        None
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, hit: &mut Pointer) {
        use KeyCode::*;
        let title = match self.page {
            Page::Feeds => tr("Price feed"),
            Page::Key => tr("Jupiter API key"),
            Page::Delete => tr("Delete Jupiter key?"),
            Page::Edit { .. } if self.has_key => tr("Replace Jupiter key"),
            Page::Edit { .. } => tr("Add Jupiter key"),
        };
        let width = area.width.saturating_sub(2).min(60);
        let padding = if width >= 38 { 2 } else { 1 };
        let content_width = width.saturating_sub(2 + 2 * padding);
        if content_width == 0 || area.height < 6 {
            return;
        }

        let description = match self.page {
            Page::Feeds => "",
            Page::Key => tr("Your key is encrypted on this installation."),
            Page::Edit { select: true } => tr("Jupiter will verify the price before switching feeds."),
            Page::Edit { select: false } if self.active == PriceFeed::Jupiter => {
                tr("Kora verifies the replacement before switching keys.")
            }
            Page::Edit { .. } => tr("Save a key for Jupiter. You can switch feeds later."),
            Page::Delete if self.active == PriceFeed::Jupiter => {
                tr("Deleting this key switches pricing to NPN and restarts Kora.")
            }
            Page::Delete => tr("Remove the saved Jupiter key from this installation?"),
        };

        // Keep inspection and key management in the body. The footer has one
        // primary action, determined by the selected provider and saved key.
        let mut tools = Vec::new();
        let primary = match self.page {
            Page::Feeds => {
                let needs_key = self.selected == PriceFeed::Jupiter && !self.has_key;
                if self.has_key {
                    tools.push((Char('k'), tr("[k] Manage Jupiter key")));
                }
                if self.active == self.selected {
                    tr("[Enter] Check price")
                } else if needs_key {
                    tr("[Enter] Add key")
                } else {
                    tools.push((Char('c'), tr("[c] Check price")));
                    if self.selected == PriceFeed::Npn {
                        tr("[Enter] Use NPN")
                    } else {
                        tr("[Enter] Use Jupiter")
                    }
                }
            }
            Page::Key => {
                tools.extend([
                    (Char('r'), tr("[r] Replace key")),
                    (Char('d'), tr("[d] Delete key")),
                ]);
                tr("[Enter] Verify saved key")
            }
            Page::Edit { select } => {
                if !self.input.is_empty() {
                    tools.push((F(5), tr("[F5] Verify key")));
                    if select {
                        tools.push((F(3), tr("[F3] Save key only")));
                    }
                }
                if select {
                    tr("[Enter] Save & use Jupiter")
                } else {
                    tr("[Enter] Save key")
                }
            }
            Page::Delete => tr("[Enter] Delete key"),
        };
        let back = match self.page {
            Page::Feeds => tr("[Esc] Close"),
            Page::Delete => tr("[Esc] Cancel"),
            _ => tr("[Esc] Back"),
        };
        let busy = self.pending.is_some();
        let toolbar = if busy {
            vec![]
        } else {
            button_positions(&tools, content_width, false)
        };
        let footer = if busy {
            vec![]
        } else {
            button_positions(&[(Esc, back), (Enter, primary)], content_width, true)
        };
        let text = wrap_lines(description, content_width);
        let message = self
            .message
            .as_ref()
            .map(|(_, msg)| wrap_lines(msg, content_width))
            .unwrap_or_default();
        let selector_height = if self.page == Page::Feeds { 3 } else { 0 };
        let field_height = u16::from(self.editing_key());
        let toolbar_height = toolbar.last().map_or(0, |(_, _, rect)| rect.y + 1);
        let footer_height = footer.last().map_or(0, |(_, _, rect)| rect.y + 1);
        let content_height = selector_height
            + text.len() as u16
            + field_height
            + u16::from(toolbar_height > 0)
            + toolbar_height
            + u16::from(!message.is_empty())
            + message.len() as u16;
        // Top/bottom borders and padding, plus the rule above the footer.
        let height = (content_height + 4 + u16::from(!busy) + footer_height).min(area.height);
        let rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        frame.render_widget(Clear, rect);
        let panel = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title(Line::styled(format!(" {title} "), theme::strong()))
            .border_style(theme::border_style())
            .style(theme::panel_style());
        let panel = if self.page == Page::Feeds && width >= 38 {
            panel.title_top(Line::styled(tr(" ← → choose "), theme::muted_style()).right_aligned())
        } else {
            panel
        };
        frame.render_widget(panel, rect);
        let x = rect.x + padding + 1;
        let mut y = rect.y + 2;
        let footer_start = rect.bottom().saturating_sub(2 + footer_height);
        let body_end = if busy {
            rect.bottom() - 1
        } else {
            footer_start.saturating_sub(1)
        };
        let row = |y| Rect::new(x, y, content_width, 1);

        if self.page == Page::Feeds {
            let options = Layout::horizontal([Constraint::Fill(1); 2])
                .spacing(1)
                .areas::<2>(Rect::new(x, y, content_width, 3));
            for (provider, key, label, endpoint, option) in [
                (
                    PriceFeed::Npn,
                    F(1),
                    tr("NPN (free)"),
                    "price.neiropay.app",
                    options[0],
                ),
                (
                    PriceFeed::Jupiter,
                    F(2),
                    "Jupiter",
                    "api.jup.ag",
                    options[1],
                ),
            ] {
                let chosen = self.selected == provider;
                let active = self.active == provider;
                let needs_key = provider == PriceFeed::Jupiter && !self.has_key;
                let (state, state_style) = if active {
                    (tr("In use"), theme::accent_bold())
                } else if needs_key {
                    (tr("Needs API key"), theme::amber_bold())
                } else if provider == PriceFeed::Jupiter {
                    (tr("Key saved"), theme::muted_style())
                } else {
                    (tr("Ready"), theme::muted_style())
                };
                if !busy {
                    hit.bind(option, key);
                }
                let over = !busy && hit.hovered(option);
                let heading = if over {
                    theme::hover_style()
                } else if chosen {
                    theme::nav_style()
                } else {
                    theme::strong()
                };
                let sidebar = if chosen {
                    ratatui::style::Style::default().fg(theme::SKY)
                } else {
                    theme::border_style()
                };
                let block = Block::default()
                    .borders(Borders::LEFT)
                    .border_style(sidebar);
                let inside = block.inner(option);
                frame.render_widget(block, option);
                let inset = u16::from(inside.width >= 18);
                let slot = |n| Rect::new(inside.x + inset, inside.y + n, inside.width - inset, 1);
                frame.render_widget(
                    Paragraph::new(format!("{}{label}", if chosen { "› " } else { "  " }))
                        .style(heading),
                    slot(0),
                );
                frame.render_widget(Paragraph::new(state).style(state_style), slot(1));
                if Line::raw(endpoint).width() <= usize::from(slot(2).width) {
                    frame.render_widget(
                        Paragraph::new(endpoint).style(theme::muted_style()),
                        slot(2),
                    );
                }
            }
            y += 3;
        }
        for line in text {
            if y < body_end {
                frame.render_widget(Paragraph::new(line).style(theme::muted_style()), row(y));
            }
            y += 1;
        }
        if self.editing_key() && y < body_end {
            let mask = if self.input.is_empty() {
                tr("Paste or type key").to_owned()
            } else {
                "•".repeat(self.input.len().min(20))
            };
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(tr("API key  "), theme::strong()),
                    Span::styled(mask, theme::sky_bold()),
                ])),
                row(y),
            );
            y += 1;
        }
        if toolbar_height > 0 {
            y += 1;
            for (key, label, cell) in toolbar {
                if y + cell.y < body_end {
                    ui::action(
                        frame,
                        Rect::new(x + cell.x, y + cell.y, cell.width, 1),
                        hit,
                        key.into(),
                        label,
                        false,
                    );
                }
            }
            y += toolbar_height;
        }
        if let Some((error, _)) = &self.message {
            y += 1;
            for line in message {
                if y >= body_end {
                    break;
                }
                let style = if *error {
                    theme::rose_bold()
                } else {
                    theme::sky_bold()
                };
                frame.render_widget(Paragraph::new(line).style(style), row(y));
                y += 1;
            }
        }
        if !busy {
            frame.render_widget(
                Block::default()
                    .borders(Borders::TOP)
                    .border_style(theme::border_style()),
                row(footer_start - 1),
            );
            for (key, label, cell) in footer {
                let rect = Rect::new(x + cell.x, footer_start + cell.y, cell.width, 1);
                if key == Enter && self.editing_key() && self.input.is_empty() {
                    frame.render_widget(
                        Paragraph::new(label).centered().style(theme::muted_style()),
                        rect,
                    );
                } else {
                    ui::action(frame, rect, hit, key.into(), label, key == Enter);
                }
            }
        }
    }
}

// Button targets follow their visible labels. On small terminals a button
// moves to the next line as a unit, including its shortcut.
fn button_positions<'a>(
    buttons: &[(KeyCode, &'a str)],
    width: u16,
    footer: bool,
) -> Vec<(KeyCode, &'a str, Rect)> {
    let (mut x, mut y) = (0, 0);
    let mut positions = Vec::with_capacity(buttons.len());
    for (i, &(key, label)) in buttons.iter().enumerate() {
        let w = (label.len() as u16 + 2).min(width);
        if x > 0 && x + w > width {
            x = 0;
            y += 1;
        }
        if footer && i == buttons.len() - 1 {
            x = width - w;
        }
        positions.push((key, label, Rect::new(x, y, w, 1)));
        x += w + 1;
    }
    positions
}


#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};
    fn screen(d: &PriceDialog) -> String {
        let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
        term.draw(|f| d.render(f, f.area(), &mut Pointer::default()))
            .unwrap();
        let b = term.backend().buffer();
        (0..24)
            .map(|y| (0..80).map(|x| b[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn jupiter_without_a_key_has_one_next_step_in_a_bounded_horizontal_dialog() {
        for (width, height) in [(46, 16), (80, 24), (160, 45)] {
            let mut dialog = PriceDialog::new(&OperatorConfig::default());
            dialog.key(KeyCode::Right);
            let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
            term.draw(|f| dialog.render(f, f.area(), &mut Pointer::default()))
                .unwrap();
            let b = term.backend().buffer();
            let rows: Vec<_> = (0..height)
                .map(|y| (0..width).map(|x| b[(x, y)].symbol()).collect::<String>())
                .collect();
            let top = rows.iter().position(|line| line.contains("╭")).unwrap();
            let bottom = rows.iter().position(|line| line.contains("╰")).unwrap();
            assert!(bottom - top < 10);
            assert!(rows[top].chars().filter(|c| *c != ' ').count() <= 60);
            assert!(rows
                .iter()
                .any(|r| r.contains("NPN (free)") && r.contains("› Jupiter")));
            assert!(rows
                .iter()
                .any(|r| r.contains("[Esc] Close") && r.contains("[Enter] Add key")));
            assert!(!rows
                .iter()
                .any(|r| r.contains("Check price") || r.contains("Use Jupiter")));
            dialog.key(KeyCode::Enter);
            assert!(dialog.editing_key());
            assert!(matches!(
                PriceDialog::new(&OperatorConfig::default()).key(KeyCode::Enter),
                Some(Action::Request(_, PriceRequest::Check(PriceFeed::Npn)))
            ));
        }
    }

    #[test]
    fn manage_and_select_paths_are_separate_and_failed_verification_preserves_private_draft() {
        let cfg = OperatorConfig::default();
        let mut ui = PriceDialog::new(&cfg);
        ui.key(KeyCode::F(3));
        assert!(screen(&ui).contains("Add Jupiter key"));
        let private = "fake-secret-price-key";
        ui.paste("multiple\nlines");
        assert!(screen(&ui).contains("Paste one Jupiter API key"));
        ui.paste(&format!("{private}\n"));
        assert_eq!(ui.input.as_str(), private);
        assert!(screen(&ui).contains("••••") && !screen(&ui).contains(private));
        let Some(Action::Request(id, PriceRequest::Verify(Some(_)))) = ui.key(KeyCode::F(5)) else {
            panic!("expected typed key check")
        };
        assert!(ui.key(KeyCode::Enter).is_none());
        assert!(!ui.complete(id + 1, &Ok("stale".into()), &cfg));
        assert!(ui.complete(id, &Err("Jupiter rejected this API key".into()), &cfg));
        assert!(screen(&ui).contains("rejected") && !screen(&ui).contains(private));
        assert!(matches!(
            ui.key(KeyCode::Enter),
            Some(Action::Request(_, PriceRequest::Save { select: false, .. }))
        ));
        let mut ui = PriceDialog::new(&cfg);
        ui.key(KeyCode::F(2));
        ui.key(KeyCode::Enter);
        assert!(screen(&ui).contains("Save & use Jupiter"));
        assert!(ui.key(KeyCode::Enter).is_none());
        assert!(screen(&ui).contains("Enter your Jupiter API key"));
    }

    #[test]
    fn jupiter_setup_can_save_only_while_npn_remains_active() {
        let cfg = OperatorConfig::default();
        let mut d = PriceDialog::new(&cfg);
        let npn = screen(&d);
        assert!(
            npn.contains("In use")
                && npn.contains("Needs API key")
                && !npn.contains("Add Jupiter key")
        );
        d.key(KeyCode::Right);
        d.key(KeyCode::Enter);
        d.paste("disposable-price-test");
        assert!(screen(&d).contains("Save key only"));
        assert!(matches!(
            d.key(KeyCode::F(3)),
            Some(Action::Request(_, PriceRequest::Save { select: false, .. }))
        ));
    }

    #[test]
    fn saved_key_is_never_revealed_and_deletion_requires_confirmation() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config.toml");
        std::fs::write(
            &path,
            "price_feed='jupiter'\njupiter_credential='bogus-test-ciphertext'",
        )
        .unwrap();
        let cfg = OperatorConfig::load_from(&path).unwrap();
        let mut ui = PriceDialog::new(&cfg);
        ui.key(KeyCode::F(3));
        assert!(screen(&ui).contains("Verify saved key") && !screen(&ui).contains("bogus-test"));
        ui.key(KeyCode::F(4));
        assert!(screen(&ui).contains("switches pricing to NPN"));
        ui.key(KeyCode::Esc);
        assert!(screen(&ui).contains("Replace key"));
        ui.key(KeyCode::F(4));
        let Some(Action::Request(id, PriceRequest::Delete)) = ui.key(KeyCode::Enter) else {
            panic!("missing delete")
        };
        ui.complete(id, &Ok("Deleted".into()), &OperatorConfig::default());
        assert!(screen(&ui).contains("Needs API key") && screen(&ui).contains("NPN (free)"));
    }
}
