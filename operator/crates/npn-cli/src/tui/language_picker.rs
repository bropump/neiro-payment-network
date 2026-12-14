use super::{pointer::Pointer, ui};
use crate::language::{tr, Language, ALL};
use crossterm::event::KeyCode;
use ratatui::{layout::Rect, widgets::Paragraph, Frame};

const SHORTCUTS: &[u8; ALL.len()] = b"1234567890ab";

pub struct Picker(Language);

impl Picker {
    pub fn open() -> Self {
        Self(crate::language::preference())
    }

    pub fn key(&mut self, key: KeyCode) -> bool {
        use KeyCode::*;
        let i = self.0 as usize;
        self.0 = match key {
            Up | Left | BackTab => ALL[(i + ALL.len() - 1) % ALL.len()],
            Down | Right | Tab => ALL[(i + 1) % ALL.len()],
            Char(c) => SHORTCUTS
                .iter()
                .position(|&n| char::from(n) == c)
                .map_or(self.0, |i| ALL[i]),
            Enter => return true,
            _ => self.0,
        };
        false
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.0.apply()
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, hit: &mut Pointer) {
        let width = area.width.min(54);
        let height = area.height.min(ALL.len() as u16 + 5);
        let rect = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let body = ui::dialog(frame, rect, tr("Language"));
        if body.height < 5 || body.width < 20 {
            frame.render_widget(
                Paragraph::new(tr("Enlarge the terminal or press Esc.")),
                body,
            );
            return;
        }
        let count = body.height as usize - 1;
        let offset = (self.0 as usize + 1).saturating_sub(count);
        for (i, option) in ALL.into_iter().enumerate().skip(offset).take(count) {
            let row = Rect::new(body.x, body.y + (i - offset) as u16, body.width, 1);
            let name = if option == Language::System {
                format!("{} · {}", option.label(), crate::language::system().label())
            } else {
                option.label().to_owned()
            };
            ui::action(
                frame,
                row,
                hit,
                KeyCode::Char(SHORTCUTS[i] as char).into(),
                &format!("[{}] {name}", SHORTCUTS[i] as char),
                self.0 == option,
            );
        }
        let left = body.width / 2;
        let y = body.bottom() - 1;
        ui::action(
            frame,
            Rect::new(body.x, y, left, 1),
            hit,
            KeyCode::Esc.into(),
            tr("[Esc] Cancel"),
            false,
        );
        ui::action(
            frame,
            Rect::new(body.x + left, y, body.width - left, 1),
            hit,
            KeyCode::Enter.into(),
            tr("[Enter] Save"),
            true,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::language::TEST_LANGUAGE;
    use ratatui::{backend::TestBackend, Terminal};

    #[test]
    fn browse_without_saving_or_changing_the_live_language() {
        let mut picker = Picker::open();
        let initial = crate::language::preference();
        for (index, option) in ALL.into_iter().enumerate() {
            assert!(!picker.key(KeyCode::Char(SHORTCUTS[index] as char)));
            assert_eq!(picker.0, option);
            assert!(!picker.key(KeyCode::Esc));
            assert_eq!(initial, crate::language::preference());
        }
        assert!(!picker.key(KeyCode::Down));
        assert_eq!(picker.0, Language::System);
        assert!(picker.key(KeyCode::Enter));
    }

    #[test]
    fn short_terminals_scroll_to_every_choice() {
        for (i, option) in ALL.into_iter().enumerate() {
            TEST_LANGUAGE.set(Some(option));
            let mut terminal = Terminal::new(TestBackend::new(44, 10)).unwrap();
            let mut hit = Pointer::default();
            terminal
                .draw(|f| Picker(option).render(f, f.area(), &mut hit))
                .unwrap();
            assert!(hit.has_action(KeyCode::Char(SHORTCUTS[i] as char)));
            assert!(hit.has_action(KeyCode::Enter));
            assert!(hit.has_action(KeyCode::Esc));
        }
        TEST_LANGUAGE.set(None);
    }

    #[test]
    fn localized_controls_fit_and_actions_remain_bound() {
        for (locale, title, save) in [
            (Language::English, "Language", "Save"),
            (Language::Spanish, "Idioma", "Guardar"),
            (Language::French, "Langue", "Sauver"),
        ] {
            TEST_LANGUAGE.set(Some(locale));
            let picker = Picker::open();
            for (width, height) in [(34, 10), (46, 16), (80, 24), (120, 36)] {
                let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
                let mut hit = Pointer::default();
                terminal
                    .draw(|f| picker.render(f, f.area(), &mut hit))
                    .unwrap();
                let text: String = terminal
                    .backend()
                    .buffer()
                    .content
                    .iter()
                    .map(|c| c.symbol())
                    .collect();
                for label in [title, save, "English", "Español", "Français"] {
                    assert!(text.contains(label), "{label} at {width} {text}");
                }
                for k in [
                    KeyCode::Char('1'),
                    KeyCode::Char('4'),
                    KeyCode::Esc,
                    KeyCode::Enter,
                ] {
                    assert!(hit.has_action(k));
                }
            }
        }
        TEST_LANGUAGE.set(None);
    }
}
