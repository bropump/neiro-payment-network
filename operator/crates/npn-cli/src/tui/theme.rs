use ratatui::style::{Color, Modifier, Style};

// The 256-colour ramp also works in Terminal.app, where RGB can map to ANSI red.
pub const BG: Color = Color::Indexed(233);
pub const STRIPE: Color = Color::Indexed(234);
pub const PANEL: Color = Color::Indexed(235);
pub const CONTROL: Color = Color::Indexed(237);
pub const BORDER: Color = Color::Indexed(239);
pub const EMERALD: Color = Color::Indexed(85);
pub const SKY: Color = Color::Indexed(117);
pub const AMBER: Color = Color::Indexed(222);
pub const HOVER: Color = Color::Indexed(24);
pub const ROSE: Color = Color::Indexed(210);
pub const TEXT: Color = Color::Indexed(255);
pub const MUTED: Color = Color::Indexed(250);

pub fn bg_style() -> Style {
    Style::default().bg(BG).fg(TEXT)
}
pub fn panel_style() -> Style {
    bg_style().bg(PANEL)
}
pub fn control() -> Style {
    bg_style().bg(CONTROL)
}
pub fn border_style() -> Style {
    Style::default().fg(BORDER)
}
pub fn active_border_style() -> Style {
    Style::default().fg(SKY)
}
pub fn title_style() -> Style {
    strong()
}
pub fn accent_bold() -> Style {
    strong().fg(EMERALD)
}
pub fn sky_bold() -> Style {
    strong().fg(SKY)
}
pub fn amber_bold() -> Style {
    strong().fg(AMBER)
}
pub fn rose_bold() -> Style {
    strong().fg(ROSE)
}
pub fn muted_style() -> Style {
    Style::default().fg(MUTED)
}
pub fn strong() -> Style {
    Style::default().fg(TEXT).add_modifier(Modifier::BOLD)
}
pub fn nav_style() -> Style {
    sky_bold().bg(CONTROL).add_modifier(Modifier::UNDERLINED)
}
pub fn hover_style() -> Style {
    strong().bg(HOVER).add_modifier(Modifier::UNDERLINED)
}
