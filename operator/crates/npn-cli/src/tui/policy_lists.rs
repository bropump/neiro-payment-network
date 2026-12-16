use crate::language::tr;
use super::{pointer::Pointer, settings::SettingsDialog, theme};
use anyhow::{Context, Result};
use crossterm::event::KeyCode;
use npn_core::{
    policy::{
        ProgramsConfig, SponsorshipPolicy, DEFAULT_ALLOWED_PROGRAMS, LAUNCH_EXTRA_PROGRAMS,
        OTC_EXTRA_PROGRAMS,
    },
    NEIRO_MINT,
};
use ratatui::{layout::Rect, Frame};
use solana_sdk::pubkey::Pubkey;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Programs,
    Mints,
}

pub struct Dialog {
    kind: Kind,
    entries: Vec<String>,
    selected: usize,
    input: String,
    error: Option<String>,
}

impl Dialog {
    pub fn programs(policy: &SponsorshipPolicy) -> Self {
        let entries = if policy.programs.is_all() {
            DEFAULT_ALLOWED_PROGRAMS.iter().map(|s| (*s).to_owned()).collect()
        } else {
            policy.programs.as_slice().to_vec()
        };
        Self::new(Kind::Programs, entries)
    }

    pub fn mints(policy: &SponsorshipPolicy) -> Self {
        let optional = policy
            .mints
            .iter()
            .filter(|mint| mint.as_str() != NEIRO_MINT)
            .cloned()
            .collect();
        Self::new(Kind::Mints, optional)
    }

    fn new(kind: Kind, entries: Vec<String>) -> Self {
        Self {
            kind,
            entries,
            selected: 0,
            input: String::new(),
            error: None,
        }
    }

    fn apply_preset(&mut self, extra: &[&str]) {
        self.entries = DEFAULT_ALLOWED_PROGRAMS
            .iter()
            .chain(extra.iter())
            .map(|s| (*s).to_owned())
            .collect();
        self.selected = 0;
        self.error = None;
    }

    fn matches_preset(&self, extra: &[&str]) -> bool {
        self.entries.len() == DEFAULT_ALLOWED_PROGRAMS.len() + extra.len()
            && DEFAULT_ALLOWED_PROGRAMS
                .iter()
                .chain(extra.iter())
                .all(|id| self.entries.iter().any(|e| e == id))
    }

    pub fn paste(&mut self, text: &str) {
        self.error = None;
        self.input.extend(text.chars().filter_map(|ch| {
            if ch.is_whitespace() {
                Some(' ')
            } else if ch.is_control() {
                None
            } else {
                Some(ch)
            }
        }));
    }

    fn add_input(&mut self) -> Result<()> {
        let mut batch = Vec::new();
        for token in self
            .input
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
        {
            let id = token
                .parse::<Pubkey>()
                .context(tr("Enter a valid Solana address"))?
                .to_string();
            if (self.kind == Kind::Mints && id == NEIRO_MINT)
                || self.entries.contains(&id)
                || batch.contains(&id)
            {
                continue;
            }
            batch.push(id);
        }
        if !batch.is_empty() {
            self.entries.extend(batch);
            self.selected = self.entries.len() - 1;
        }
        self.input.clear();
        Ok(())
    }

    fn save(&mut self, current: &SponsorshipPolicy) -> Result<SponsorshipPolicy> {
        self.add_input()?;
        let mut next = current.clone();
        match self.kind {
            Kind::Programs => {
                next.programs = ProgramsConfig::Allowlist(self.entries.clone());
            }
            Kind::Mints => {
                next.mints = vec![NEIRO_MINT.to_owned()];
                next.mints.extend(self.entries.iter().cloned());
            }
        }
        Ok(next)
    }

    pub fn key(&mut self, key: KeyCode, current: &SponsorshipPolicy) -> Option<SponsorshipPolicy> {
        use KeyCode::*;
        self.error = None;
        match key {
            F(1) if self.kind == Kind::Programs => self.apply_preset(&[]),
            F(2) if self.kind == Kind::Programs => self.apply_preset(&OTC_EXTRA_PROGRAMS),
            F(5) if self.kind == Kind::Programs => self.apply_preset(&LAUNCH_EXTRA_PROGRAMS),
            Enter => match self.save(current) {
                Ok(next) => return Some(next),
                Err(err) => self.error = Some(err.to_string()),
            },
            F(3) => {
                if let Err(err) = self.add_input() {
                    self.error = Some(err.to_string());
                }
            }
            F(4) if !self.entries.is_empty() => {
                self.entries.remove(self.selected);
                self.selected = self.selected.min(self.entries.len().saturating_sub(1));
            }
            Up => self.selected = self.selected.saturating_sub(1),
            Down => self.selected = (self.selected + 1).min(self.entries.len().saturating_sub(1)),
            _ => super::edit(&mut self.input, key),
        }
        None
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, hit: &mut Pointer) {
        use KeyCode::*;
        let mut panel = SettingsDialog::new(area);
        let title = match self.kind {
            Kind::Programs => {
                panel.actions(&[
                    (F(1), "[F1] Core 8", self.matches_preset(&[])),
                    (F(2), "[F2] +OTC", self.matches_preset(&OTC_EXTRA_PROGRAMS)),
                    (
                        F(5),
                        "[F5] +Launches",
                        self.matches_preset(&LAUNCH_EXTRA_PROGRAMS),
                    ),
                ]);
                panel.text(
                    "Other programs run via sponsor_only_programs = All without fee-payer access.",
                    theme::muted_style(),
                );
                tr("Programs")
            }
            Kind::Mints => {
                panel.value(tr("Fee mint"), tr("NEIRO · required"));
                tr("Mints")
            }
        };
        if let Some(address) = self.entries.get(self.selected) {
            let name = if self.kind == Kind::Mints {
                tr("Additional mint")
            } else {
                tr("Program")
            };
            panel.text(
                &localized!("{name} {} of {}", name, self.selected + 1, self.entries.len()),
                theme::muted_style(),
            );
            panel.text(address, theme::strong());
            let mut actions = Vec::new();
            if self.selected > 0 {
                actions.push((Up, tr("[↑] Prev"), false));
            }
            if self.selected + 1 < self.entries.len() {
                actions.push((Down, tr("[↓] Next"), false));
            }
            actions.push((F(4), tr("[F4] Remove"), false));
            panel.actions(&actions);
        }
        if self.kind == Kind::Programs && self.entries.is_empty() && self.input.is_empty() {
            panel.text(tr("An empty list blocks all programs."), theme::muted_style());
        }
        panel.input(
            if self.kind == Kind::Mints {
                tr("Add mint address")
            } else {
                tr("Add program ID")
            },
            &self.input,
        );
        if !self.input.is_empty() {
            panel.actions(&[(F(3), tr("[F3] Add"), false)]);
        }
        if let Some(err) = &self.error {
            panel.text(err, theme::rose_bold());
        }
        panel.finish(
            frame,
            hit,
            title,
            &[(Esc, tr("[Esc] Cancel"), false), (Enter, tr("[Enter] Save"), true)],
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn program_presets_never_save_all_and_invalid_pastes_are_atomic() {
        let current = SponsorshipPolicy::default();
        let other = Pubkey::new_unique().to_string();
        let mut dialog = Dialog::programs(&current);
        assert!(dialog.matches_preset(&[]));
        dialog.paste(&format!("{other}\ninvalid"));
        assert!(dialog.key(KeyCode::Enter, &current).is_none());
        assert_eq!(dialog.entries.len(), DEFAULT_ALLOWED_PROGRAMS.len());
        dialog.input.clear();
        dialog.paste(&other);
        let next = dialog.key(KeyCode::Enter, &current).unwrap();
        assert!(!next.programs.is_all());
        assert!(next.programs.as_slice().contains(&other));

        let mut dialog = Dialog::programs(&next);
        dialog.key(KeyCode::F(2), &next);
        let otc = dialog.key(KeyCode::Enter, &next).unwrap();
        assert!(!otc.programs.is_all());
        assert_eq!(
            otc.programs.as_slice().len(),
            DEFAULT_ALLOWED_PROGRAMS.len() + OTC_EXTRA_PROGRAMS.len()
        );

        let mut dialog = Dialog::programs(&otc);
        dialog.key(KeyCode::F(5), &otc);
        let launches = dialog.key(KeyCode::Enter, &otc).unwrap();
        assert_eq!(
            launches.programs.as_slice().len(),
            DEFAULT_ALLOWED_PROGRAMS.len() + LAUNCH_EXTRA_PROGRAMS.len()
        );

        let mut dialog = Dialog::programs(&launches);
        dialog.key(KeyCode::F(1), &launches);
        let core = dialog.key(KeyCode::Enter, &launches).unwrap();
        assert!(!core.programs.is_all());
        assert_eq!(core.programs.as_slice().len(), DEFAULT_ALLOWED_PROGRAMS.len());
    }

    #[test]
    fn removing_every_optional_mint_keeps_neiro() {
        let current = SponsorshipPolicy::default();
        let other = Pubkey::new_unique().to_string();
        let mut dialog = Dialog::mints(&current);
        dialog.paste(&format!("{NEIRO_MINT}, {other}, {other}"));
        let next = dialog.key(KeyCode::Enter, &current).unwrap();
        assert_eq!(next.mints, [NEIRO_MINT, &other]);
        let mut dialog = Dialog::mints(&next);
        dialog.key(KeyCode::F(4), &next);
        dialog.key(KeyCode::F(4), &next);
        assert_eq!(
            dialog.key(KeyCode::Enter, &next).unwrap().mints,
            [NEIRO_MINT]
        );
    }
}
