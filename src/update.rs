//! Updates über GitHub-Releases. Aktiv nur, wenn das Programm per Setup oder als
//! portable Version (Velopack) läuft; die einzelne exe meldet „nicht verfügbar“.

use crate::core::job::{Job, Poll};
use eframe::egui::{self, Ui};
use velopack::{UpdateCheck, UpdateInfo, UpdateManager, sources::GithubSource};

const REPO: &str = "https://github.com/syncip/tiny_csv";
pub const RELEASES: &str = "https://github.com/syncip/tiny_csv/releases";

fn manager() -> Result<UpdateManager, String> {
    UpdateManager::new(GithubSource::new(REPO, None, false), None, None).map_err(|e| e.to_string())
}

#[derive(Default)]
enum State {
    #[default]
    Idle,
    /// Einzelne exe ohne Installation
    Unmanaged,
    Checking(Job<Result<Option<Box<UpdateInfo>>, String>>),
    Current,
    Available(Box<UpdateInfo>),
    Loading(Job<Result<Box<UpdateInfo>, String>>),
    Ready(Box<UpdateInfo>),
    Failed(String),
}

#[derive(Default)]
pub struct Updater {
    state: State,
}

impl Updater {
    pub fn check(&mut self) {
        if manager().is_err() {
            self.state = State::Unmanaged;
            return;
        }
        self.state = State::Checking(Job::spawn("Nach Updates suchen", |_| {
            match manager()?.check_for_updates().map_err(|e| e.to_string())? {
                UpdateCheck::UpdateAvailable(u) => Ok(Some(u.into())),
                _ => Ok(None),
            }
        }));
    }

    pub fn poll(&mut self) {
        let next = match &self.state {
            State::Checking(j) => match j.poll() {
                Poll::Ready(Ok(Some(u))) => State::Available(u),
                Poll::Ready(Ok(None)) => State::Current,
                Poll::Ready(Err(e)) => State::Failed(e),
                Poll::Failed => State::Failed("Unerwarteter Fehler".into()),
                Poll::Pending => return,
            },
            State::Loading(j) => match j.poll() {
                Poll::Ready(Ok(u)) => State::Ready(u),
                Poll::Ready(Err(e)) => State::Failed(e),
                Poll::Failed => State::Failed("Unerwarteter Fehler".into()),
                Poll::Pending => return,
            },
            _ => return,
        };
        self.state = next;
    }

    pub fn busy(&self) -> bool {
        matches!(self.state, State::Checking(_) | State::Loading(_))
    }

    /// Kurzer Hinweis für die Kopfzeile.
    pub fn badge(&self) -> Option<String> {
        match &self.state {
            State::Available(u) => Some(format!("Update {} verfügbar", u.TargetFullRelease.Version)),
            State::Ready(_) => Some("Update bereit".into()),
            _ => None,
        }
    }

    /// `true`, wenn jetzt neu gestartet und aktualisiert werden soll.
    pub fn ui(&mut self, ui: &mut Ui) -> bool {
        let mut restart = false;
        let mut next = None;
        match &self.state {
            State::Idle => {}
            State::Unmanaged => {
                ui.label("Diese Einzeldatei aktualisiert sich nicht selbst. Das können die installierte und die portable Version.");
                ui.hyperlink_to("Neueste Version herunterladen", RELEASES);
            }
            State::Checking(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Suche nach Updates …");
                });
            }
            State::Current => {
                ui.label("Du hast die neueste Version.");
            }
            State::Available(u) => {
                ui.label(format!("Version {} ist verfügbar.", u.TargetFullRelease.Version));
                if ui.button("Herunterladen").clicked() {
                    let u = u.clone();
                    next = Some(State::Loading(Job::spawn("Update laden", move |_| {
                        manager()?.download_updates(&u, None).map_err(|e| e.to_string())?;
                        Ok(u)
                    })));
                }
            }
            State::Loading(_) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Update wird geladen …");
                });
            }
            State::Ready(u) => {
                ui.label(format!("Version {} ist geladen.", u.TargetFullRelease.Version));
                restart = ui.button("Neu starten und aktualisieren").clicked();
            }
            State::Failed(e) => {
                ui.colored_label(ui.visuals().error_fg_color, "Die Suche nach Updates ist fehlgeschlagen.");
                ui.label(egui::RichText::new(e).weak());
            }
        }
        if !matches!(self.state, State::Checking(_) | State::Loading(_) | State::Available(_) | State::Ready(_))
            && ui.button("Nach Updates suchen").clicked()
        {
            self.check();
        }
        if let Some(s) = next {
            self.state = s;
        }
        restart
    }

    /// Bricht Suche oder Herunterladen ab.
    pub fn cancel(&mut self) -> bool {
        let on = self.busy();
        if on {
            self.state = State::Idle;
        }
        on
    }

    pub fn apply(&mut self) {
        if let State::Ready(u) = &self.state {
            let res = manager().and_then(|m| m.apply_updates_and_restart(&u.TargetFullRelease).map_err(|e| e.to_string()));
            if let Err(e) = res {
                self.state = State::Failed(e);
            }
        }
    }
}
