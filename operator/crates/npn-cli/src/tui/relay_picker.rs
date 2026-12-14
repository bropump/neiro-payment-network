use super::{pointer::Pointer, theme};
use crate::language::tr;
use anyhow::{anyhow, Result};
use crossterm::event::KeyCode;
use npn_core::{
    custom_relay::{self, CheckedRelay, ListingRequired, RelayStatus},
    EngineCommand, HostingMode,
};
use ratatui::{layout::Rect, Frame};
use tokio::task::JoinHandle;

enum Report {
    Checked(CheckedRelay),
    NeedsListing,
}

pub enum Action {
    Use(EngineCommand),
}

pub struct RelayPicker {
    mode: HostingMode,
    value: String,
    replace: bool,
    pending: Option<JoinHandle<Result<Report>>>,
    checked: Option<CheckedRelay>,
    message: Option<String>,
    failed: bool,
}

impl Drop for RelayPicker {
    fn drop(&mut self) {
        if let Some(task) = self.pending.take() {
            task.abort();
        }
    }
}

impl RelayPicker {
    pub fn new(mode: HostingMode, origin: Option<&str>) -> Self {
        Self {
            mode,
            value: origin.unwrap_or_default().into(),
            replace: true,
            pending: None,
            checked: None,
            message: None,
            failed: false,
        }
    }

    pub fn apply_failed(&mut self, msg: String) {
        self.failed = true;
        self.message = Some(msg);
    }

    fn usable(&self) -> bool {
        match self.mode {
            HostingMode::Npn => true,
            HostingMode::CustomRelay => self.checked.is_some(),
            HostingMode::PublicServer => false,
        }
    }

    pub async fn poll(&mut self) {
        if !self.pending.as_ref().is_some_and(|p| p.is_finished()) {
            return;
        }
        let Some(task) = self.pending.take() else {
            return;
        };
        let result = task
            .await
            .unwrap_or_else(|_| Err(anyhow!(tr("The check was interrupted."))));
        match result {
            Ok(Report::Checked(check)) => {
                self.message = Some(
                    match check.status {
                        RelayStatus::NeedsMigration => tr(
                            "Your previous wallet is recognized. Connecting binds this installation. Review the new URL before listing.",
                        ),
                        RelayStatus::NeedsListing => tr(
                            "Node and tunnel verified. Review the mainnet listing to begin serving at this URL.",
                        ),
                        RelayStatus::Online => {
                            tr("Online. The wallet addresses and tunnel challenge matched.")
                        }
                        RelayStatus::Offline => tr(
                            "Relay reachable. The operator is offline. The unsigned tunnel challenge passed.",
                        ),
                    }
                    .into(),
                );
                self.value = check.origin().to_owned();
                self.checked = Some(check);
            }
            Ok(Report::NeedsListing) => {
                self.message = Some(
                    tr("The relay requires a mainnet listing for this URL before serving.").into(),
                );
            }
            Err(err) => self.apply_failed(err.to_string()),
        }
    }

    pub fn verify(&mut self, node: &str, payer: &str) {
        if self.pending.is_some() || self.value.trim().is_empty() {
            return;
        }
        self.checked = None;
        self.failed = false;
        self.message = None;
        let Ok(key) = payer.parse() else {
            self.apply_failed(tr("Operator wallet unavailable").into());
            return;
        };
        let Ok(node_id) = node.parse() else {
            self.apply_failed(tr("Installation identity unavailable").into());
            return;
        };
        let origin = match custom_relay::normalize(&self.value, node_id) {
            Ok(origin) => origin,
            Err(e) => {
                self.apply_failed(e.to_string());
                return;
            }
        };
        let mode = self.mode;
        self.pending = Some(tokio::spawn(async move {
            match custom_relay::check(&origin, node_id, key).await {
                Ok(check) => Ok(Report::Checked(check)),
                Err(error) if mode == HostingMode::Npn && error.is::<ListingRequired>() => {
                    Ok(Report::NeedsListing)
                }
                Err(error) => Err(error),
            }
        }));
    }

    pub fn key(&mut self, k: KeyCode, node: &str, payer: &str) -> Option<Action> {
        if k == KeyCode::F(2) {
            self.verify(node, payer);
            return None;
        }
        if k == KeyCode::Enter {
            if self.pending.is_some() {
                return None;
            }
            if self.usable() {
                let command = match self.mode {
                    HostingMode::CustomRelay => EngineCommand::UseCustomRelay(self.checked.clone()?),
                    mode => EngineCommand::UpdateHosting(mode, self.value.clone()),
                };
                return Some(Action::Use(command));
            }
            self.verify(node, payer);
            return None;
        }
        if self.mode == HostingMode::CustomRelay
            && (matches!(k, KeyCode::Backspace)
                || matches!(k, KeyCode::Char(c) if !c.is_control()))
        {
            if let Some(task) = self.pending.take() {
                task.abort();
            }
            self.message = None;
            self.checked = None;
            self.failed = false;
            if self.replace {
                self.value.clear();
                self.replace = false;
            }
            super::edit(&mut self.value, k);
        }
        None
    }

    pub fn render(&self, frame: &mut Frame, area: Rect, hit: &mut Pointer, applying: bool) {
        use KeyCode::*;
        let mut panel = super::settings::SettingsDialog::new(area);
        let title = match self.mode {
            HostingMode::Npn => tr("NPN relay"),
            _ => tr("Custom relay"),
        };
        let compact = area.height < 19;
        if self.mode == HostingMode::CustomRelay && self.checked.is_none() {
            let value = if self.value.trim().is_empty() {
                tr("Enter URL")
            } else {
                &self.value
            };
            panel.input(tr("HTTPS address"), value);
        } else {
            panel.text(&self.value, theme::strong());
        }
        if !compact {
            panel.gap();
        }
        let hint = if applying {
            tr("Applying relay…")
        } else if self.pending.is_some() {
            tr("Verifying the operator URL and tunnel…")
        } else if let Some(message) = self.message.as_deref() {
            message
        } else {
            match self.mode {
                HostingMode::Npn => tr("NPN provides a stable URL for this installation."),
                _ => tr("Type or paste your relay’s HTTPS address, then verify it."),
            }
        };
        panel.text(
            hint,
            if self.failed {
                theme::rose_bold()
            } else {
                theme::muted_style()
            },
        );
        let mut footer = Vec::new();
        if !applying {
            if self.pending.is_none() && !self.value.trim().is_empty() {
                if !compact {
                    panel.gap();
                }
                panel.actions(&[(F(2), tr("[F2] Verify relay"), !self.usable())]);
            }
            footer.push((Esc, tr("[Esc] Cancel"), false));
            if self.pending.is_none() && self.usable() {
                footer.push((Enter, tr("[Enter] Use relay"), true));
            }
        }
        panel.finish(frame, hit, title, &footer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, Terminal};

    fn screen(picker: &RelayPicker, size: (u16, u16)) -> (String, Pointer) {
        let (w, h) = size;
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut pointer = Pointer::default();
        term.draw(|f| picker.render(f, f.area(), &mut pointer, false))
            .unwrap();
        let buffer = term.backend().buffer();
        let text = (0..h)
            .map(|y| (0..w).map(|x| buffer[(x, y)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        (text, pointer)
    }

    #[test]
    fn npn_and_custom_relay_pickers_render_and_dispatch_cleanly() {
        for size in [(46, 16), (80, 24), (125, 34)] {
            let mut npn = RelayPicker::new(HostingMode::Npn, Some(npn_core::DEFAULT_RELAY_URL));
            let (out, hit) = screen(&npn, size);
            assert!(out.contains("NPN relay"));
            assert!(out.contains("[F2] Verify relay"));
            assert!(hit.has_action(KeyCode::Enter));
            assert!(matches!(
                npn.key(KeyCode::Enter, "", ""),
                Some(Action::Use(EngineCommand::UpdateHosting(HostingMode::Npn, _)))
            ));

            let mut custom = RelayPicker::new(HostingMode::CustomRelay, None);
            let (out, hit) = screen(&custom, size);
            assert!(out.contains("Custom relay"));
            assert!(!hit.has_action(KeyCode::F(2)));
            assert!(!hit.has_action(KeyCode::Enter));
            for c in "https://relay.example.org".chars() {
                assert!(custom.key(KeyCode::Char(c), "", "").is_none());
            }
            let (typed, hit) = screen(&custom, size);
            assert!(typed.contains("https://relay.example.org"));
            assert!(hit.has_action(KeyCode::F(2)));
        }
    }
}
