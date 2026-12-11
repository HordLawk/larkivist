use crate::capture::timer_loop;
use crate::report::{Reporter, Update};
use crate::tracker;
use eframe::egui;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub(crate) fn run() -> eframe::Result {
    eframe::run_native(
        "larkivist",
        eframe::NativeOptions::default(),
        Box::new(|cc| Ok(Box::new(App::new(cc.egui_ctx.clone())))),
    )
}

struct App {
    report: Reporter,
    stop_tx: Option<Sender<()>>,
    tracker_stop: Arc<AtomicBool>,
    tracker: Option<JoinHandle<()>>,
    status_rx: Receiver<Update>,
    count: u32,
    activity: Option<u64>,
    next_deadline: Option<Instant>,
    last_message: String,
    notice: String,
}

impl App {
    fn new(ctx: egui::Context) -> Self {
        let (tx, status_rx) = mpsc::channel();
        Self {
            report: Reporter::new(tx, ctx),
            stop_tx: None,
            tracker_stop: Arc::new(AtomicBool::new(false)),
            tracker: None,
            status_rx,
            count: 0,
            activity: None,
            next_deadline: None,
            last_message: String::new(),
            notice: String::new(),
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            let running = self.stop_tx.is_some();
            if ui.button(if running { "Stop" } else { "Start" }).clicked() {
                if let Some(stop_tx) = self.stop_tx.take() {
                    let _ = stop_tx.send(());
                    self.tracker_stop.store(true, Ordering::Relaxed);
                    self.last_message = "Stopped.".to_string();
                } else {
                    // A tracker still shutting down would log everything twice.
                    if let Some(tracker) = self.tracker.take() {
                        let _ = tracker.join();
                    }
                    let (stop_tx, stop_rx) = mpsc::channel();
                    let report = self.report.clone();
                    std::thread::spawn(move || timer_loop(stop_rx, report));
                    self.tracker_stop.store(false, Ordering::Relaxed);
                    self.tracker = Some(tracker::spawn(
                        self.tracker_stop.clone(),
                        self.report.clone(),
                    ));
                    self.stop_tx = Some(stop_tx);
                    self.count = 0;
                    self.activity = Some(0);
                    self.next_deadline = None;
                    self.last_message = "Taking first screenshot...".to_string();
                }
            }

            for update in self.status_rx.try_iter() {
                match update {
                    Update::Captured {
                        next_deadline,
                        result,
                    } => {
                        self.next_deadline = Some(next_deadline);
                        self.last_message = match result {
                            Ok(path) => {
                                self.count += 1;
                                format!("Saved to {}", path.display())
                            }
                            Err(error) => format!("Failed: {error}"),
                        };
                    }
                    Update::ActivityLogged(events) => self.activity = Some(events),
                    Update::Notice(message) => self.notice = message,
                }
            }

            if self.stop_tx.is_some() {
                // Repaint once a second so the countdown stays fresh.
                ui.ctx().request_repaint_after(Duration::from_secs(1));
                ui.label(format!("Running: {} screenshots saved", self.count));
                if let Some(deadline) = self.next_deadline {
                    let secs = deadline.saturating_duration_since(Instant::now()).as_secs();
                    ui.label(format!("Next in {secs}s"));
                }
            }
            if let Some(events) = self.activity {
                ui.label(format!("Activity log: {events} events"));
            }
            if !self.last_message.is_empty() {
                ui.label(&self.last_message);
            }
            if !self.notice.is_empty() {
                ui.label(&self.notice);
            }
        });
    }
}
