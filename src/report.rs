use eframe::egui;
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::time::Instant;

pub(crate) enum Update {
    Captured {
        next_deadline: Instant,
        result: Result<PathBuf, String>,
    },
    // An activity event was written; the number counts this session.
    ActivityLogged(u64),
    Notice(String),
}

// Delivers updates from worker threads and wakes the window so they show up
// even while no screenshot session is running.
#[derive(Clone)]
pub(crate) struct Reporter {
    tx: Sender<Update>,
    ctx: egui::Context,
}

impl Reporter {
    pub(crate) fn new(tx: Sender<Update>, ctx: egui::Context) -> Self {
        Self { tx, ctx }
    }

    pub(crate) fn send(&self, update: Update) {
        if self.tx.send(update).is_ok() {
            self.ctx.request_repaint();
        }
    }
}
