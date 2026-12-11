use crate::storage::{day_folder_name, exe_dir};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Event {
    // The window in front changed, or its title did.
    Focus {
        at: DateTime<Local>,
        app: String,
        title: String,
    },
    // The user stopped (`idle: true`) or resumed using the keyboard and mouse.
    Idle {
        at: DateTime<Local>,
        idle: bool,
    },
}

impl Event {
    fn at(&self) -> DateTime<Local> {
        match self {
            Event::Focus { at, .. } | Event::Idle { at, .. } => *at,
        }
    }
}

pub(crate) fn dir() -> Result<PathBuf, String> {
    let dir = exe_dir()?.join("activity");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

// One JSON object per line, in a file per day.
pub(crate) fn append(dir: &Path, event: &Event) -> io::Result<()> {
    let mut line = serde_json::to_vec(event)?;
    line.push(b'\n');
    let path = dir.join(format!(
        "{}.jsonl",
        day_folder_name(event.at().date_naive())
    ));
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(&line)?;
    file.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::temp_dir;

    #[test]
    fn events_round_trip_one_per_line_in_a_file_per_day() {
        let dir = temp_dir("activity-log");
        let focus = Event::Focus {
            at: Local::now(),
            app: "chrome".to_string(),
            title: "Gmail".to_string(),
        };
        let idle = Event::Idle {
            at: Local::now(),
            idle: true,
        };

        append(&dir, &focus).unwrap();
        append(&dir, &idle).unwrap();

        let path = dir.join(format!(
            "{}.jsonl",
            day_folder_name(focus.at().date_naive())
        ));
        let read: Vec<Event> = fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(read, vec![focus, idle]);

        fs::remove_dir_all(&dir).unwrap();
    }
}
