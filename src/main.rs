use eframe::egui;
use std::fs;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(60);

fn main() -> eframe::Result {
    eframe::run_native(
        "larkivist",
        eframe::NativeOptions::default(),
        Box::new(|_cc| Ok(Box::new(MyApp::default()))),
    )
}

fn take_screenshot() -> Result<String, String> {
    let monitor = xcap::Monitor::all()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .ok_or_else(|| "no primary monitor found".to_string())?;
    let image = monitor.capture_image().map_err(|e| e.to_string())?;

    let dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or_else(|| "executable has no parent directory".to_string())?
        .join("screenshots");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let file_name = format!(
        "screenshot_{}.png",
        chrono::Local::now().format("%Y-%m-%d_%H-%M-%S%.3f")
    );
    let path = dir.join(file_name);
    image.save(&path).map_err(|e| e.to_string())?;

    Ok(path.display().to_string())
}

struct TimerEvent {
    next_deadline: Instant,
    outcome: Result<String, String>,
}

struct TimerSession {
    // Dropping this sender is the stop signal: the timer thread's recv_timeout
    // returns Disconnected and the thread exits without taking further captures.
    stop_tx: Sender<()>,
    status_rx: Receiver<TimerEvent>,
}

fn timer_loop(stop_rx: Receiver<()>, status_tx: Sender<TimerEvent>) {
    let mut next_deadline = Instant::now() + INTERVAL;
    let outcome = take_screenshot();
    let _ = status_tx.send(TimerEvent { next_deadline, outcome });

    loop {
        let now = Instant::now();
        if now < next_deadline {
            match stop_rx.recv_timeout(next_deadline - now) {
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        let outcome = take_screenshot();
        // Advance before reporting so a failed capture is never retried in a
        // tight loop: the next attempt is always at least INTERVAL away.
        next_deadline = advance_deadline(next_deadline, Instant::now());
        let _ = status_tx.send(TimerEvent { next_deadline, outcome });
    }
}

// First grid slot strictly after `now`. Fully-missed intervals (system sleep,
// suspended process) are skipped in closed form, so waking up after a long gap
// produces exactly one capture instead of a burst.
fn advance_deadline(deadline: Instant, now: Instant) -> Instant {
    match now.checked_duration_since(deadline) {
        Some(behind) => deadline + INTERVAL * (behind.as_secs() / 60 + 1) as u32,
        None => deadline,
    }
}

#[derive(Default)]
struct MyApp {
    session: Option<TimerSession>,
    count: u32,
    next_deadline: Option<Instant>,
    last_message: String,
}

impl eframe::App for MyApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        egui::CentralPanel::default().show(ui, |ui| {
            let running = self.session.is_some();
            if ui.button(if running { "Stop" } else { "Start" }).clicked() {
                if running {
                    if let Some(session) = self.session.take() {
                        let _ = session.stop_tx.send(());
                    }
                    self.last_message = "Stopped.".to_string();
                } else {
                    let (stop_tx, stop_rx) = mpsc::channel();
                    let (status_tx, status_rx) = mpsc::channel();
                    std::thread::spawn(move || timer_loop(stop_rx, status_tx));
                    self.session = Some(TimerSession { stop_tx, status_rx });
                    self.count = 0;
                    self.next_deadline = None;
                    self.last_message = "Taking first screenshot...".to_string();
                }
            }

            if let Some(session) = &self.session {
                for event in session.status_rx.try_iter() {
                    match event.outcome {
                        Ok(path) => {
                            self.count += 1;
                            self.last_message = format!("Saved to {path}");
                        }
                        Err(error) => self.last_message = format!("Failed: {error}"),
                    }
                    self.next_deadline = Some(event.next_deadline);
                }
                // Repaint once a second so the countdown and status stay fresh.
                ui.ctx().request_repaint_after(Duration::from_secs(1));
                ui.label(format!("Running: {} screenshots saved", self.count));
                if let Some(deadline) = self.next_deadline {
                    let secs = deadline.saturating_duration_since(Instant::now()).as_secs();
                    ui.label(format!("Next in {secs}s"));
                }
            }
            if !self.last_message.is_empty() {
                ui.label(&self.last_message);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_saves_file() {
        let path = take_screenshot().expect("capture failed");
        let file = std::path::Path::new(&path);
        assert!(file.exists(), "file not created at {path}");
        let size = fs::metadata(file).unwrap().len();
        assert!(size > 0, "file is empty");
    }

    #[test]
    fn deadline_advances_one_interval_when_on_time() {
        let base = Instant::now();
        assert_eq!(
            advance_deadline(base, base + Duration::from_millis(200)),
            base + INTERVAL
        );
    }

    #[test]
    fn deadline_skips_missed_intervals_without_burst() {
        let base = Instant::now();
        let woke = base + Duration::from_secs(125);
        assert_eq!(advance_deadline(base, woke), base + INTERVAL * 3);
    }

    #[test]
    fn future_deadline_is_kept() {
        let base = Instant::now();
        assert_eq!(advance_deadline(base + INTERVAL, base), base + INTERVAL);
    }
}
