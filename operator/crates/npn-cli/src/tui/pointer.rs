use super::app::{ActivityFilter, SettingsField};
use crossterm::event::{KeyCode, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use std::io::{self, Write};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitAction {
    Key(KeyCode),
    Filter(ActivityFilter),
    Settings(SettingsField),
    VerifyRelay(SettingsField),
    FormField(usize),
    WalletRow(usize),
    ActivityRow(usize),
    SwapPreset(u8),
    PaletteRow(usize),
}

impl From<KeyCode> for HitAction {
    fn from(key: KeyCode) -> Self {
        Self::Key(key)
    }
}

#[derive(Default)]
pub struct Pointer {
    position: Option<Position>,
    targets: Vec<(Rect, HitAction)>,
    pressed: Option<HitAction>,
    modal: bool,
}

impl Pointer {
    pub fn begin_frame(&mut self, modal: bool) {
        self.targets.clear();
        if self.modal != modal {
            self.pressed = None;
            self.modal = modal;
        }
    }

    pub fn has_action(&self, action: impl Into<HitAction>) -> bool {
        let action = action.into();
        self.targets.iter().any(|(_, target)| *target == action)
    }

    pub fn clear_targets(&mut self) {
        self.targets.clear();
    }

    pub fn bind(&mut self, rect: Rect, action: impl Into<HitAction>) {
        if !rect.is_empty() {
            self.targets.push((rect, action.into()));
        }
    }

    pub fn hovered(&self, rect: Rect) -> bool {
        self.position.is_some_and(|p| rect.contains(p))
    }

    pub fn focus(&self) -> Option<HitAction> {
        self.targets
            .iter()
            .rev()
            .find(|(rect, _)| self.hovered(*rect))
            .map(|(_, action)| *action)
    }

    pub fn track(&mut self, event: MouseEvent) -> Option<HitAction> {
        self.position = Some(Position::new(event.column, event.row));
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => self.pressed = self.focus(),
            MouseEventKind::Up(MouseButton::Left) => {
                let pressed = self.pressed.take();
                if self.focus() == pressed {
                    return pressed;
                }
            }
            _ => {}
        }
        None
    }
}

// Terminals supporting OSC 22 can display a pointing hand. Others still receive in-cell hover feedback.
#[derive(Default)]
pub struct TerminalPointer {
    hand: bool,
}

impl TerminalPointer {
    pub fn update(&mut self, hand: bool) -> io::Result<()> {
        if self.hand != hand {
            self.hand = hand;
            let mut out = io::stdout().lock();
            write!(out, "\x1b]22;{}\x1b\\", if hand { "pointer" } else { "" })?;
            out.flush()?;
        }
        Ok(())
    }
}

impl Drop for TerminalPointer {
    fn drop(&mut self) {
        let _ = self.update(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn mouse(kind: MouseEventKind, x: u16, y: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column: x,
            row: y,
            modifiers: KeyModifiers::NONE,
        }
    }
    #[test]
    fn click_requires_press_and_release_on_same_visible_control() {
        let mut p = Pointer::default();
        p.begin_frame(false);
        let key = KeyCode::Char('w');
        p.bind(Rect::new(1, 1, 6, 1), key);
        p.track(mouse(MouseEventKind::Moved, 3, 1));
        assert_eq!(p.focus(), Some(HitAction::Key(key)));
        p.track(mouse(MouseEventKind::Down(MouseButton::Left), 3, 1));
        assert_eq!(
            p.track(mouse(MouseEventKind::Up(MouseButton::Left), 12, 2)),
            None
        );
        p.track(mouse(MouseEventKind::Down(MouseButton::Left), 3, 1));
        assert_eq!(
            p.track(mouse(MouseEventKind::Up(MouseButton::Left), 3, 1)),
            Some(key.into())
        );
        p.track(mouse(MouseEventKind::Down(MouseButton::Left), 3, 1));
        p.begin_frame(true);
        p.bind(Rect::new(1, 1, 6, 1), KeyCode::Enter);
        assert!(p
            .track(mouse(MouseEventKind::Up(MouseButton::Left), 3, 1))
            .is_none());
    }
}
