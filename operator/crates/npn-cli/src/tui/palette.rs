use super::{pointer::{HitAction, Pointer}, theme, ui};
use crossterm::event::KeyCode;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Padding, Paragraph},
    Frame,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    Swap,
    Withdraw,
    Receive,
    Refresh,
    CopyUrl,
    CopyAddress,
    Wallets,
    TabOverview,
    TabActivity,
    TabWallet,
    TabSettings,
    Language,
    Help,
}

#[derive(Clone, Copy)]
struct Entry {
    cmd: PaletteCommand,
    title: &'static str,
    subtitle: &'static str,
    shortcut: &'static str,
    keywords: &'static str,
}

const ENTRIES: &[Entry] = &[
    Entry {
        cmd: PaletteCommand::Swap,
        title: "Swap NEIRO → SOL",
        subtitle: "Raydium AMM · auto 0-SOL gasless rescue",
        shortcut: "w",
        keywords: "swap neiro sol raydium gasless rescue topup top up",
    },
    Entry {
        cmd: PaletteCommand::Withdraw,
        title: "Withdraw SOL or NEIRO",
        subtitle: "Transfer funds out of operator wallet",
        shortcut: "x",
        keywords: "withdraw send transfer sol neiro out",
    },
    Entry {
        cmd: PaletteCommand::Receive,
        title: "Fund / Receive (QR code)",
        subtitle: "Show wallet address and scannable QR",
        shortcut: "d",
        keywords: "fund receive deposit qr address",
    },
    Entry {
        cmd: PaletteCommand::Refresh,
        title: "Refresh wallet & listing",
        subtitle: "Sync SOL, NEIRO, and on-chain status",
        shortcut: "r",
        keywords: "refresh reload sync balance",
    },
    Entry {
        cmd: PaletteCommand::CopyUrl,
        title: "Copy operator listing URL",
        subtitle: "Copy your relay or public HTTPS URL",
        shortcut: "y",
        keywords: "copy url relay listing endpoint",
    },
    Entry {
        cmd: PaletteCommand::CopyAddress,
        title: "Copy wallet address",
        subtitle: "Copy operator Solana public key",
        shortcut: "c",
        keywords: "copy address pubkey wallet",
    },
    Entry {
        cmd: PaletteCommand::Wallets,
        title: "Manage / switch wallets",
        subtitle: "Local, Privy, or Google Cloud KMS",
        shortcut: "m",
        keywords: "wallets switch privy gcp kms keychain local",
    },
    Entry {
        cmd: PaletteCommand::TabOverview,
        title: "Go to Overview",
        subtitle: "Balances, SOL runway, Direct-to-TPU, latency",
        shortcut: "1",
        keywords: "overview dashboard home tpu latency",
    },
    Entry {
        cmd: PaletteCommand::TabActivity,
        title: "Go to Activity Inspector",
        subtitle: "Live payments, quotes, Orb links",
        shortcut: "2",
        keywords: "activity payments quotes log inspector",
    },
    Entry {
        cmd: PaletteCommand::TabWallet,
        title: "Go to Wallet",
        subtitle: "Balances, swap, withdraw, backups",
        shortcut: "3",
        keywords: "wallet funds backup recovery",
    },
    Entry {
        cmd: PaletteCommand::TabSettings,
        title: "Go to Settings",
        subtitle: "RPC, fees, relay hosting, price feed",
        shortcut: "4",
        keywords: "settings rpc fees policy relay prices",
    },
    Entry {
        cmd: PaletteCommand::Language,
        title: "Change language",
        subtitle: "Switch terminal interface language",
        shortcut: "",
        keywords: "language locale translate",
    },
    Entry {
        cmd: PaletteCommand::Help,
        title: "Keyboard shortcuts & Help",
        subtitle: "View all terminal keybindings",
        shortcut: "?",
        keywords: "help shortcuts keys",
    },
];

#[derive(Default)]
pub struct Palette {
    query: String,
    selected: usize,
}

impl Palette {
    pub fn open() -> Self {
        Self::default()
    }

    fn matches(&self) -> Vec<&'static Entry> {
        let q = self.query.trim().to_ascii_lowercase();
        if q.is_empty() {
            return ENTRIES.iter().collect();
        }
        let terms: Vec<&str> = q.split_whitespace().collect();
        ENTRIES
            .iter()
            .filter(|e| {
                let hay = format!(
                    "{} {} {}",
                    e.title.to_ascii_lowercase(),
                    e.subtitle.to_ascii_lowercase(),
                    e.keywords
                );
                terms.iter().all(|t| hay.contains(t))
            })
            .collect()
    }

    pub fn select_index(&mut self, index: usize) -> Option<PaletteCommand> {
        let list = self.matches();
        list.get(index).map(|e| e.cmd)
    }

    pub fn key(&mut self, key: KeyCode) -> Option<PaletteCommand> {
        let list = self.matches();
        match key {
            KeyCode::Down => {
                if !list.is_empty() {
                    self.selected = (self.selected + 1) % list.len();
                }
            }
            KeyCode::Up => {
                if !list.is_empty() {
                    self.selected = (self.selected + list.len() - 1) % list.len();
                }
            }
            KeyCode::Enter => {
                return list.get(self.selected).map(|e| e.cmd);
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
            }
            KeyCode::Char(c) if !c.is_control() && self.query.len() < 40 => {
                self.query.push(c);
                self.selected = 0;
            }
            _ => {}
        }
        None
    }

    pub fn render(&self, f: &mut Frame, area: Rect, hit: &mut Pointer, tick: u64) {
        let width = area.width.min(64).max(32).min(area.width);
        let list = self.matches();
        let visible_rows = list.len().clamp(1, 9) as u16;
        let height = (visible_rows + 7).min(area.height);
        let rect = Rect::new(
            area.x + area.width.saturating_sub(width) / 2,
            area.y + area.height.saturating_sub(height) / 3,
            width,
            height,
        );
        let inner = ui::dialog_padded(f, rect, "⚡ Command Palette", theme::palette().violet);
        if inner.height < 4 || inner.width < 16 {
            return;
        }
        let [search_box, gap, list_area, footer] = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(0),
            Constraint::Fill(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        let _ = gap;

        let cursor = if (tick / 3).is_multiple_of(2) { "▏" } else { " " };
        let search_line = if self.query.is_empty() {
            Line::from(vec![
                Span::styled("❯ ", theme::violet_bold()),
                Span::styled(cursor, theme::sky_bold()),
                Span::styled("Type a command (swap, wallet, copy, tpu…)", theme::muted_style()),
            ])
        } else {
            Line::from(vec![
                Span::styled("❯ ", theme::violet_bold()),
                Span::styled(self.query.as_str(), theme::strong()),
                Span::styled(cursor, theme::sky_bold()),
            ])
        };
        let input_block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(theme::violet_bold())
            .padding(Padding::horizontal(1))
            .style(theme::control());
        f.render_widget(Paragraph::new(search_line).block(input_block), search_box);

        if list.is_empty() {
            f.render_widget(
                Paragraph::new("No matching commands")
                    .style(theme::muted_style())
                    .centered(),
                list_area,
            );
        } else {
            let max_show = usize::from(list_area.height);
            let start = self.selected.saturating_sub(max_show.saturating_sub(1));
            for (row_idx, (idx, entry)) in list.iter().enumerate().skip(start).take(max_show).enumerate() {
                let row = Rect::new(list_area.x, list_area.y + row_idx as u16, list_area.width, 1);
                hit.bind(row, HitAction::PaletteRow(idx));
                let hovered = hit.hovered(row);
                let active = idx == self.selected;
                let bg_style = if hovered {
                    theme::hover_style()
                } else if active {
                    theme::control()
                } else {
                    theme::panel_style()
                };
                let prefix = if active { "▸ " } else { "  " };
                let shortcut_len = if entry.shortcut.is_empty() {
                    0
                } else {
                    entry.shortcut.len() + 3
                };
                let left_w = (row.width as usize).saturating_sub(shortcut_len);
                let title_style = if active { theme::sky_bold() } else { theme::strong() };
                let mut spans = vec![
                    Span::styled(prefix, if active { theme::violet_bold() } else { theme::muted_style() }),
                    Span::styled(entry.title, title_style),
                ];
                let used = 2 + entry.title.chars().count();
                if left_w > used + 4 {
                    let avail = left_w - used - 3;
                    let sub: String = if entry.subtitle.chars().count() > avail {
                        format!("{}…", entry.subtitle.chars().take(avail.saturating_sub(1)).collect::<String>())
                    } else {
                        entry.subtitle.to_string()
                    };
                    spans.push(Span::styled(format!(" · {sub}"), theme::muted_style()));
                }
                f.render_widget(Block::default().style(bg_style), row);
                f.render_widget(Paragraph::new(Line::from(spans)).style(bg_style), row);
                if !entry.shortcut.is_empty() {
                    let badge = format!("[{}]", entry.shortcut);
                    f.render_widget(
                        Paragraph::new(badge)
                            .right_aligned()
                            .style(if active { theme::violet_bold() } else { theme::muted_style() }),
                        row,
                    );
                }
            }
        }

        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("↑↓", theme::sky_bold()),
                Span::styled(" navigate  ·  ", theme::muted_style()),
                Span::styled("↵", theme::sky_bold()),
                Span::styled(" run  ·  ", theme::muted_style()),
                Span::styled("Esc", theme::sky_bold()),
                Span::styled(" close", theme::muted_style()),
            ]))
            .centered(),
            footer,
        );
    }
}
