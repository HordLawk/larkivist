use crate::report::{Reporter, Update};
use crate::storage::{FILE_TIME_FORMAT, day_folder_name, screenshots_dir};
use crate::timelapse::schedule_finished_days;
use chrono::NaiveDate;
use std::fs;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_secs(60);

// Returns the local day the screenshot belongs to, so the caller can tell when
// the day has changed.
fn take_screenshot() -> Result<(NaiveDate, PathBuf), String> {
    let monitor = xcap::Monitor::all()
        .map_err(|e| e.to_string())?
        .into_iter()
        .find(|m| m.is_primary().unwrap_or(false))
        .ok_or_else(|| "no primary monitor found".to_string())?;
    let image = monitor.capture_image().map_err(|e| e.to_string())?;

    let now = chrono::Local::now();
    let day = now.date_naive();
    let day_dir = screenshots_dir()?.join(day_folder_name(day));
    fs::create_dir_all(&day_dir).map_err(|e| e.to_string())?;

    let path = day_dir.join(format!("screenshot_{}.png", now.format(FILE_TIME_FORMAT)));
    image.save(&path).map_err(|e| e.to_string())?;

    Ok((day, path))
}

pub(crate) fn timer_loop(stop_rx: Receiver<()>, report: Reporter) {
    // Due immediately, so the first screenshot is taken without waiting.
    let mut next_deadline = Instant::now();
    let mut current_day: Option<NaiveDate> = None;

    loop {
        let now = Instant::now();
        if now < next_deadline {
            match stop_rx.recv_timeout(next_deadline - now) {
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }

        let outcome = take_screenshot();
        // Advance before anything else so a failed capture is never retried in
        // a tight loop: the next attempt is always at least INTERVAL away.
        next_deadline = advance_deadline(next_deadline, Instant::now());

        if let Ok((day, _)) = &outcome
            && current_day != Some(*day)
        {
            // First screenshot on a new day: every earlier day is finished.
            schedule_finished_days(*day, &report);
            current_day = Some(*day);
        }

        report.send(Update::Captured {
            next_deadline,
            result: outcome.map(|(_, path)| path),
        });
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_saves_file() {
        let (day, path) = take_screenshot().expect("capture failed");
        assert_eq!(
            path.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
            day_folder_name(day),
            "screenshot is not inside its day folder"
        );
        let size = fs::metadata(&path).unwrap().len();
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
