use crate::report::{Reporter, Update};
use crate::storage::{
    day_folder_name, exe_dir, finished_days, minute_of_day, png_files, screenshots_dir,
    video_file_name,
};
use chrono::NaiveDate;
use ffmpeg_sidecar::command::FfmpegCommand;
use std::borrow::Cow;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{self, Sender};

// Every minute of the day is one frame, so a position in the video always
// shows the same time of day.
const MINUTES_PER_DAY: usize = 24 * 60;
const FPS: u32 = 10;
const X264_PRESET: &str = "medium";
const X264_CRF: u8 = 23;

struct EncodeJob {
    root: PathBuf,
    day: NaiveDate,
    report: Reporter,
}

// The process-wide encoder thread, started on first use. Having exactly one
// means a day is never encoded twice at once, even across Stop and Start.
static ENCODER: Mutex<Option<Sender<EncodeJob>>> = Mutex::new(None);

pub(crate) fn schedule_finished_days(today: NaiveDate, report: &Reporter) {
    let found = screenshots_dir().and_then(|root| {
        finished_days(&root, today)
            .map_err(|e| e.to_string())
            .map(|days| (root, days))
    });
    let (root, days) = match found {
        Ok(found) => found,
        Err(error) => {
            return report.send(Update::Notice(format!(
                "Failed to look for finished days: {error}"
            )));
        }
    };

    let mut encoder = ENCODER.lock().unwrap();
    for day in days {
        let sender = encoder.get_or_insert_with(spawn_encoder);
        let _ = sender.send(EncodeJob {
            root: root.clone(),
            day,
            report: report.clone(),
        });
    }
}

fn spawn_encoder() -> Sender<EncodeJob> {
    let (jobs, pending) = mpsc::channel::<EncodeJob>();
    std::thread::spawn(move || {
        for job in pending {
            encode_job(job);
        }
    });
    jobs
}

fn encode_job(job: EncodeJob) {
    let EncodeJob { root, day, report } = job;
    report.send(Update::Notice(format!("Encoding timelapse for {day}...")));

    let result = exe_dir()
        .and_then(|dir| {
            ensure_ffmpeg_in(&dir, |notice| {
                report.send(Update::Notice(notice.to_string()));
            })
        })
        .and_then(|ffmpeg| encode_day(&root, day, &ffmpeg));

    let notice = match result {
        Ok(video) => format!("Saved timelapse to {}", video.display()),
        Err(error) => format!("Failed to make the {day} timelapse: {error}"),
    };
    report.send(Update::Notice(notice));
}

// ffmpeg lives in `dir`, downloaded once on first use.
fn ensure_ffmpeg_in(dir: &Path, notify: impl Fn(&str)) -> Result<PathBuf, String> {
    let ffmpeg = dir.join(if cfg!(windows) {
        "ffmpeg.exe"
    } else {
        "ffmpeg"
    });
    if ffmpeg.exists() {
        return Ok(ffmpeg);
    }
    notify("Downloading ffmpeg (one-time, about 90 MB)...");
    let url = ffmpeg_sidecar::download::ffmpeg_download_url().map_err(|e| format!("{e:#}"))?;
    let archive = ffmpeg_sidecar::download::download_ffmpeg_package(url, dir)
        .map_err(|e| format!("could not download ffmpeg: {e:#}"))?;
    ffmpeg_sidecar::download::unpack_ffmpeg_without_extras(&archive, dir)
        .map_err(|e| format!("could not unpack ffmpeg: {e:#}"))?;
    Ok(ffmpeg)
}

// Turns one day's screenshots into a video next to their folder, then deletes
// them. Nothing is deleted unless the video was written in full.
fn encode_day(root: &Path, day: NaiveDate, ffmpeg: &Path) -> Result<PathBuf, String> {
    let day_dir = root.join(day_folder_name(day));
    let shots = png_files(&day_dir).map_err(|e| format!("{}: {e}", day_dir.display()))?;

    // Minutes without a screenshot stay black.
    let mut timeline: Vec<Option<PathBuf>> = vec![None; MINUTES_PER_DAY];
    for path in shots {
        if let Some(minute) = minute_of_day(&path) {
            timeline[minute] = Some(path);
        }
    }
    let first = timeline.iter().flatten().next().ok_or("no screenshots")?;
    let (width, height) =
        image::image_dimensions(first).map_err(|e| format!("{}: {e}", first.display()))?;
    // H.264 only accepts even frame sizes.
    let (width, height) = (width & !1, height & !1);

    let video = root.join(video_file_name(day));
    let partial = root.join(format!("{}.part.mp4", day_folder_name(day)));

    let size = format!("{width}x{height}");
    let fps = FPS.to_string();
    let crf = X264_CRF.to_string();
    let mut command = FfmpegCommand::new_with_path(ffmpeg);
    command
        .args([
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgba",
            "-s",
            size.as_str(),
            "-framerate",
            fps.as_str(),
            "-i",
            "pipe:0",
        ])
        .args([
            "-an",
            "-c:v",
            "libx264",
            "-preset",
            X264_PRESET,
            "-crf",
            crf.as_str(),
            "-pix_fmt",
            "yuv420p",
            "-y",
        ])
        .output(&partial);

    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start ffmpeg: {e}"))?;
    let mut stdin = child.take_stdin().ok_or("ffmpeg has no stdin")?;
    // Drain stderr while frames are written, or ffmpeg blocks once that pipe
    // fills up and stops reading frames.
    let stderr = child.take_stderr();
    let log = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut stderr) = stderr {
            let _ = stderr.read_to_end(&mut bytes);
        }
        String::from_utf8_lossy(&bytes).into_owned()
    });
    drop(child.take_stdout());

    let black = vec![0u8; (width * height * 4) as usize];
    let mut written = Ok(());
    for minute in &timeline {
        let frame: Cow<[u8]> = match minute {
            Some(path) => match load_frame(path, width, height) {
                Ok(frame) => Cow::Owned(frame),
                Err(error) => {
                    written = Err(error);
                    break;
                }
            },
            None => Cow::Borrowed(&black),
        };
        written = stdin.write_all(&frame).map_err(|e| e.to_string());
        if written.is_err() {
            break;
        }
    }
    // EOF tells ffmpeg to finish the file.
    drop(stdin);
    let status = child.wait().map_err(|e| e.to_string())?;
    let log = log.join().unwrap_or_default();

    if !status.success() {
        let cause = log
            .split(['\r', '\n'])
            .find(|line| line.contains("[error]"))
            .unwrap_or("no error message");
        return Err(format!("ffmpeg failed: {cause}"));
    }
    // ffmpeg still reports success when it is given fewer frames than a full
    // day, so a frame that could not be read must fail the whole day.
    written.map_err(|e| format!("could not feed frames to ffmpeg: {e}"))?;

    fs::rename(&partial, &video)
        .map_err(|e| format!("could not finalize {}: {e}", partial.display()))?;
    for path in timeline.into_iter().flatten() {
        fs::remove_file(&path).map_err(|e| {
            format!(
                "saved {}, but could not delete {}: {e}",
                video.display(),
                path.display()
            )
        })?;
    }
    let _ = fs::remove_dir(&day_dir);
    Ok(video)
}

// Decodes a screenshot as raw RGBA pixels at the video's frame size.
fn load_frame(path: &Path, width: u32, height: u32) -> Result<Vec<u8>, String> {
    let image = image::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut image = image.into_rgba8();
    if image.width() != width || image.height() != height {
        image =
            image::imageops::resize(&image, width, height, image::imageops::FilterType::Triangle);
    }
    Ok(image.into_raw())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;
    use chrono::NaiveDate;
    use image::RgbaImage;

    fn save_screenshot(dir: &Path, time: &str, size: (u32, u32), color: [u8; 3]) -> PathBuf {
        let path = dir.join(format!("screenshot_{time}.png"));
        let [r, g, b] = color;
        RgbaImage::from_pixel(size.0, size.1, image::Rgba([r, g, b, 255]))
            .save(&path)
            .unwrap();
        path
    }

    // ffmpeg next to the app binary, so the tests and the app share one
    // download. Tests run in parallel, but only one of them may download.
    fn app_ffmpeg() -> PathBuf {
        static DOWNLOAD: Mutex<()> = Mutex::new(());
        let _download = DOWNLOAD.lock().unwrap();
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("debug");
        ensure_ffmpeg_in(&dir, |_| {}).expect("ffmpeg is unavailable")
    }

    // First pixel of every frame in a video, decoded back to RGB.
    fn decode_frames(ffmpeg: &Path, video: &Path) -> Vec<[u8; 3]> {
        let mut command = FfmpegCommand::new_with_path(ffmpeg);
        command
            .input(video)
            .args(["-f", "rawvideo", "-pix_fmt", "rgb24"])
            .pipe_stdout();
        let mut child = command.spawn().unwrap();
        let frames = child
            .iter()
            .unwrap()
            .filter_frames()
            .map(|frame| [frame.data[0], frame.data[1], frame.data[2]])
            .collect();
        child.wait().unwrap();
        frames
    }

    fn is_color(actual: [u8; 3], expected: [u8; 3]) -> bool {
        actual
            .iter()
            .zip(expected)
            .all(|(a, e)| a.abs_diff(e) <= 12)
    }

    #[test]
    fn day_becomes_a_wall_clock_video() {
        let root = temp_dir("encode");
        let day = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let day_dir = root.join(day_folder_name(day));
        fs::create_dir_all(&day_dir).unwrap();
        // The odd-sized first screenshot sets the (even) frame size, so the
        // others have to be rescaled.
        save_screenshot(&day_dir, "2026-12-07_09-00-10.000", (63, 33), [255, 0, 0]);
        save_screenshot(&day_dir, "2026-12-07_09-01-10.000", (128, 64), [0, 0, 255]);
        save_screenshot(&day_dir, "2026-12-07_13-37-10.000", (62, 32), [0, 255, 0]);

        let video = encode_day(&root, day, &app_ffmpeg()).expect("encoding failed");

        assert!(
            fs::metadata(&video).is_ok_and(|m| m.len() > 0),
            "no video was written"
        );
        assert!(!day_dir.exists(), "the day's screenshots were not deleted");
        assert!(
            !root.join("2026-12-07.part.mp4").exists(),
            "the unfinished file was left behind"
        );

        let frames = decode_frames(&app_ffmpeg(), &video);
        assert_eq!(frames.len(), MINUTES_PER_DAY);
        for (minute, color) in [
            (9 * 60, [255, 0, 0]),
            (9 * 60 + 1, [0, 0, 255]),
            (13 * 60 + 37, [0, 255, 0]),
        ] {
            assert!(
                is_color(frames[minute], color),
                "minute {minute} is {:?}, not {color:?}",
                frames[minute]
            );
        }
        for minute in [0, 9 * 60 + 2, MINUTES_PER_DAY - 1] {
            assert!(
                is_color(frames[minute], [0, 0, 0]),
                "unrecorded minute {minute} is not black"
            );
        }

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn screenshots_are_kept_when_a_frame_cannot_be_read() {
        let root = temp_dir("unreadable-frame");
        let day = NaiveDate::from_ymd_opt(2026, 12, 7).unwrap();
        let day_dir = root.join(day_folder_name(day));
        fs::create_dir_all(&day_dir).unwrap();
        let good = save_screenshot(&day_dir, "2026-12-07_09-00-10.000", (64, 32), [255, 0, 0]);
        let corrupt = day_dir.join("screenshot_2026-12-07_09-05-10.000.png");
        fs::write(&corrupt, b"not a png").unwrap();

        let error = encode_day(&root, day, &app_ffmpeg()).expect_err("encoding should fail");

        assert!(error.contains(&corrupt.display().to_string()), "{error}");
        assert!(
            good.exists() && corrupt.exists(),
            "screenshots were deleted"
        );
        assert!(
            !root.join(video_file_name(day)).exists(),
            "a video was saved"
        );

        fs::remove_dir_all(&root).unwrap();
    }
}
