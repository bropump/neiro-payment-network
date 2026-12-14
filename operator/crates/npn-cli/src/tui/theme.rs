use ratatui::style::{Color, Modifier, Style};
use std::sync::OnceLock;

// The 256-colour ramp also works in Terminal.app, where RGB can map to ANSI red.
pub const BG: Color = Color::Indexed(233);
pub const STRIPE: Color = Color::Indexed(234);
pub const PANEL: Color = Color::Indexed(235);
pub const CONTROL: Color = Color::Indexed(237);
pub const BORDER: Color = Color::Indexed(239);
pub const EMERALD: Color = Color::Indexed(85);
pub const SKY: Color = Color::Indexed(117);
pub const VIOLET: Color = Color::Indexed(141);
pub const AMBER: Color = Color::Indexed(222);
pub const HOVER: Color = Color::Indexed(24);
pub const ROSE: Color = Color::Indexed(210);
pub const TEXT: Color = Color::Indexed(255);
pub const MUTED: Color = Color::Indexed(250);
pub const SHADOW: Color = Color::Indexed(232);

#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub stripe: Color,
    pub panel: Color,
    pub control: Color,
    pub border: Color,
    pub emerald: Color,
    pub sky: Color,
    pub violet: Color,
    pub amber: Color,
    pub hover: Color,
    pub rose: Color,
    pub text: Color,
    pub muted: Color,
    pub shadow: Color,
}

static PALETTE: OnceLock<Palette> = OnceLock::new();

fn supports_truecolor() -> bool {
    if cfg!(test) {
        return false;
    }
    if let Ok(ct) = std::env::var("COLORTERM") {
        let ct = ct.to_ascii_lowercase();
        if ct.contains("truecolor") || ct.contains("24bit") {
            return true;
        }
    }
    if let Ok(tp) = std::env::var("TERM_PROGRAM") {
        let tp = tp.to_ascii_lowercase();
        if matches!(
            tp.as_str(),
            "iterm.app" | "wezterm" | "ghostty" | "warpterminal" | "vscode" | "hyper"
        ) {
            return true;
        }
    }
    std::env::var("TERM")
        .map(|t| t.contains("kitty") || t.contains("alacritty") || t.contains("direct"))
        .unwrap_or(false)
}

pub fn palette() -> Palette {
    *PALETTE.get_or_init(|| {
        if supports_truecolor() {
            Palette {
                bg: Color::Rgb(11, 15, 23),
                stripe: Color::Rgb(16, 22, 34),
                panel: Color::Rgb(20, 27, 41),
                control: Color::Rgb(30, 41, 59),
                border: Color::Rgb(45, 59, 80),
                emerald: Color::Rgb(52, 211, 153),
                sky: Color::Rgb(56, 189, 248),
                violet: Color::Rgb(167, 139, 250),
                amber: Color::Rgb(251, 191, 36),
                hover: Color::Rgb(29, 78, 216),
                rose: Color::Rgb(251, 113, 133),
                text: Color::Rgb(241, 245, 249),
                muted: Color::Rgb(148, 163, 184),
                shadow: Color::Rgb(5, 8, 13),
            }
        } else {
            Palette {
                bg: BG,
                stripe: STRIPE,
                panel: PANEL,
                control: CONTROL,
                border: BORDER,
                emerald: EMERALD,
                sky: SKY,
                violet: VIOLET,
                amber: AMBER,
                hover: HOVER,
                rose: ROSE,
                text: TEXT,
                muted: MUTED,
                shadow: SHADOW,
            }
        }
    })
}

pub fn bg_style() -> Style {
    let p = palette();
    Style::default().bg(p.bg).fg(p.text)
}
pub fn panel_style() -> Style {
    let p = palette();
    Style::default().bg(p.panel).fg(p.text)
}
pub fn control() -> Style {
    let p = palette();
    Style::default().bg(p.control).fg(p.text)
}
pub fn border_style() -> Style {
    Style::default().fg(palette().border)
}
pub fn active_border_style() -> Style {
    Style::default().fg(palette().sky)
}
pub fn title_style() -> Style {
    strong()
}
pub fn accent_bold() -> Style {
    strong().fg(palette().emerald)
}
pub fn sky_bold() -> Style {
    strong().fg(palette().sky)
}
pub fn violet_bold() -> Style {
    strong().fg(palette().violet)
}
pub fn amber_bold() -> Style {
    strong().fg(palette().amber)
}
pub fn rose_bold() -> Style {
    strong().fg(palette().rose)
}
pub fn muted_style() -> Style {
    Style::default().fg(palette().muted)
}
pub fn strong() -> Style {
    Style::default()
        .fg(palette().text)
        .add_modifier(Modifier::BOLD)
}
pub fn nav_style() -> Style {
    sky_bold().bg(palette().control).add_modifier(Modifier::UNDERLINED)
}
pub fn hover_style() -> Style {
    strong().bg(palette().hover).add_modifier(Modifier::UNDERLINED)
}
pub fn shadow_style() -> Style {
    Style::default().bg(palette().shadow).fg(palette().shadow)
}
pub fn latency_style(ms: u64) -> Style {
    if ms < 400 {
        accent_bold()
    } else if ms < 800 {
        sky_bold()
    } else if ms < 1_500 {
        amber_bold()
    } else {
        rose_bold()
    }
}
pub fn spinner(tick: u64) -> &'static str {
    const FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[(tick as usize) % FRAMES.len()]
}
pub fn pulse(tick: u64) -> &'static str {
    if (tick / 5).is_multiple_of(2) {
        "●"
    } else {
        "◉"
    }
}
