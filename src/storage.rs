use chrono::{NaiveDate, NaiveDateTime, Timelike};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub(crate) const FILE_TIME_FORMAT: &str = "%Y-%m-%d_%H-%M-%S%.3f";

pub(crate) fn exe_dir() -> Result<PathBuf, String> {
    let dir = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .parent()
        .ok_or_else(|| "executable has no parent directory".to_string())?
        .to_path_buf();
    Ok(dir)
}

pub(crate) fn screenshots_dir() -> Result<PathBuf, String> {
    let dir = exe_dir()?.join("screenshots");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

pub(crate) fn day_folder_name(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

fn parse_day(name: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(name, "%Y-%m-%d").ok()
}

// Days before `today` that still have their screenshot folder and no video.
pub(crate) fn finished_days(root: &Path, today: NaiveDate) -> io::Result<Vec<NaiveDate>> {
    let mut days = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let Some(day) = parse_day(&entry.file_name().to_string_lossy()) else {
            continue;
        };
        if entry.file_type()?.is_dir() && day < today && !root.join(video_file_name(day)).exists() {
            days.push(day);
        }
    }
    days.sort_unstable();
    Ok(days)
}

pub(crate) fn video_file_name(day: NaiveDate) -> String {
    format!("{}.mp4", day_folder_name(day))
}

// The day's screenshots, oldest first.
pub(crate) fn png_files(day_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(day_dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "png") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

// Minute of the day a screenshot was taken, read from its file name.
pub(crate) fn minute_of_day(path: &Path) -> Option<usize> {
    let stem = path.file_stem()?.to_str()?;
    let time = stem.strip_prefix("screenshot_")?;
    let time = NaiveDateTime::parse_from_str(time, FILE_TIME_FORMAT).ok()?;
    Some(time.time().num_seconds_from_midnight() as usize / 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    #[test]
    fn finished_days_are_past_days_without_a_video() {
        let root = temp_dir("finished-days");
        for name in ["2026-12-06", "2026-12-07", "2026-12-08"] {
            fs::create_dir(root.join(name)).unwrap();
        }
        fs::write(root.join("2026-12-06.mp4"), b"video").unwrap();
        fs::write(
            root.join("screenshot_2026-12-05_10-00-00.000.png"),
            b"file that is not a day",
        )
        .unwrap();
        fs::write(root.join("2026-12-07.part.mp4"), b"unfinished").unwrap();

        let today = parse_day("2026-12-08").unwrap();
        let days = finished_days(&root, today).unwrap();

        assert_eq!(days, vec![parse_day("2026-12-07").unwrap()]);
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn minute_is_read_from_the_file_name() {
        assert_eq!(
            minute_of_day(Path::new("screenshot_2026-12-07_00-00-59.999.png")),
            Some(0)
        );
        assert_eq!(
            minute_of_day(Path::new("screenshot_2026-12-07_14-30-05.123.png")),
            Some(14 * 60 + 30)
        );
        assert_eq!(minute_of_day(Path::new("notes.png")), None);
    }
}
