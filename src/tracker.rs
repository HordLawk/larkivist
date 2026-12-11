use crate::activity_log::{self, Event};
use crate::idle;
use crate::report::{Reporter, Update};
use chrono::{DateTime, Local};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, EVENT_OBJECT_FOCUS, EVENT_OBJECT_NAMECHANGE, EVENT_SYSTEM_FOREGROUND,
    EnumChildWindows, GetForegroundWindow, GetMessageW, GetWindowTextW, GetWindowThreadProcessId,
    KillTimer, MSG, OBJID_WINDOW, PostThreadMessageW, SetTimer, TranslateMessage,
    WINEVENT_OUTOFCONTEXT, WM_APP, WM_TIMER,
};
use windows::core::{BOOL, PWSTR};

const EVENTS: [u32; 3] = [
    EVENT_SYSTEM_FOREGROUND,
    EVENT_OBJECT_FOCUS,
    EVENT_OBJECT_NAMECHANGE,
];
const TICK_MS: u32 = 1000;
const WM_WAKE: u32 = WM_APP + 1;
const IDLE_AFTER_SECS: u64 = 5 * 60;
const TITLE_LIMIT: usize = 300;

// Shell surfaces that flash into the foreground while the user is opening or
// switching apps. They say nothing about what the user was doing.
const IGNORED_APPS: &[&str] = &[
    "alttab",
    "lockapp",
    "logonui",
    "searchhost",
    "shellexperiencehost",
    "startmenuexperiencehost",
];

// Starts tracking on a thread of its own. It stops once `stop` is set.
pub(crate) fn spawn(stop: Arc<AtomicBool>, report: Reporter) -> JoinHandle<()> {
    std::thread::spawn(move || {
        if let Err(error) = track(&stop, &report) {
            report.send(Update::Notice(format!(
                "Activity tracking stopped: {error}"
            )));
        }
    })
}

fn track(stop: &AtomicBool, report: &Reporter) -> Result<(), String> {
    let mut session = Session::new(activity_log::dir()?, report.clone());
    session.foreground();
    pump(&EVENTS, TICK_MS, stop, |signal| match signal {
        Signal::Window(raw) => session.window_event(raw),
        Signal::Tick => session.tick(),
    })
}

struct Session {
    dir: PathBuf,
    report: Reporter,
    recorder: Recorder,
    names: HashMap<u32, Option<String>>,
    failing: bool,
}

impl Session {
    fn new(dir: PathBuf, report: Reporter) -> Self {
        Self {
            dir,
            report,
            recorder: Recorder::default(),
            names: HashMap::new(),
            failing: false,
        }
    }

    fn window_event(&mut self, raw: RawEvent) {
        // Titles also change in windows nobody is looking at. Only the window in
        // front counts, and by now it may already have moved on.
        let front = unsafe { GetForegroundWindow() }.0 as isize;
        if !raw.concerns(front) {
            return;
        }
        self.foreground();
    }

    fn foreground(&mut self) {
        let Some((frame, frame_pid, title)) = foreground_window() else {
            return;
        };
        let pid = if self.app_name(frame_pid).as_deref() == Some("applicationframehost") {
            unsafe { hosted_pid(frame) }.unwrap_or(frame_pid)
        } else {
            frame_pid
        };
        let Some(app) = self.app_name(pid) else {
            return;
        };
        if IGNORED_APPS.contains(&app.as_str()) {
            return;
        }
        let title: String = title.trim().chars().take(TITLE_LIMIT).collect();

        if let Some(event) = self.recorder.observe(Local::now(), &app, &title) {
            self.write(event);
        }
    }

    fn tick(&mut self) {
        let idle = idle::since_last_input().as_secs() >= IDLE_AFTER_SECS;
        if let Some(event) = self.recorder.set_idle(Local::now(), idle) {
            self.write(event);
            if !idle {
                // After a break a different window is often the one in front.
                self.foreground();
            }
        }
    }

    fn app_name(&mut self, pid: u32) -> Option<String> {
        if let Some(name) = self.names.get(&pid) {
            return name.clone();
        }
        let name = process_name(pid);
        if self.names.len() >= 512 {
            // Process ids are reused, so old entries cannot be trusted forever.
            self.names.clear();
        }
        self.names.insert(pid, name.clone());
        name
    }

    fn write(&mut self, event: Event) {
        if let Err(error) = activity_log::append(&self.dir, &event) {
            if !self.failing {
                self.failing = true;
                self.report
                    .send(Update::Notice(format!("Activity log: {error}")));
            }
            return;
        }
        self.report
            .send(Update::ActivityLogged(self.recorder.logged));
    }
}

#[derive(Default)]
struct Recorder {
    focus: Option<(String, String)>,
    idle: bool,
    logged: u64,
}

impl Recorder {
    // Logs the window in front when it differs from the last one logged.
    fn observe(&mut self, at: DateTime<Local>, app: &str, title: &str) -> Option<Event> {
        if self
            .focus
            .as_ref()
            .is_some_and(|(last_app, last_title)| last_app == app && last_title == title)
        {
            return None;
        }
        self.focus = Some((app.to_string(), title.to_string()));
        Some(self.log(Event::Focus {
            at,
            app: app.to_string(),
            title: title.to_string(),
        }))
    }

    fn set_idle(&mut self, at: DateTime<Local>, idle: bool) -> Option<Event> {
        if self.idle == idle {
            return None;
        }
        self.idle = idle;
        Some(self.log(Event::Idle { at, idle }))
    }

    fn log(&mut self, event: Event) -> Event {
        self.logged += 1;
        event
    }
}

// One window event as the hook saw it. The window handle is kept as an
// integer so the value can be sent between threads.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RawEvent {
    hwnd: isize,
    object: i32,
    child: i32,
}

impl RawEvent {
    // True when the event is about the window itself and that window is `front`.
    fn concerns(self, front: isize) -> bool {
        self.object == OBJID_WINDOW.0 && self.child == 0 && self.hwnd == front
    }
}

enum Signal {
    Window(RawEvent),
    Tick,
}

thread_local! {
    static PENDING: RefCell<Vec<RawEvent>> = const { RefCell::new(Vec::new()) };
}

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    object: i32,
    child: i32,
    _thread: u32,
    _time: u32,
) {
    PENDING.with_borrow_mut(|pending| {
        pending.push(RawEvent {
            hwnd: hwnd.0 as isize,
            object,
            child,
        })
    });
    // Wake the loop so the event is handled now instead of at the next tick.
    unsafe {
        let _ = PostThreadMessageW(GetCurrentThreadId(), WM_WAKE, WPARAM(0), LPARAM(0));
    }
}

// Runs a message loop on the calling thread until `stop` is set. Out-of-context
// window hooks need one: their callbacks arrive while the loop fetches messages.
fn pump(
    events: &[u32],
    tick_ms: u32,
    stop: &AtomicBool,
    mut on_signal: impl FnMut(Signal),
) -> Result<(), String> {
    let hooks: Vec<HWINEVENTHOOK> = events
        .iter()
        .map(|&event| unsafe {
            SetWinEventHook(
                event,
                event,
                None,
                Some(win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        })
        .collect();
    if let Some(failed) = hooks.iter().position(HWINEVENTHOOK::is_invalid) {
        for hook in &hooks[..failed] {
            unsafe {
                let _ = UnhookWinEvent(*hook);
            }
        }
        return Err(format!(
            "could not listen to window event {:#x}",
            events[failed]
        ));
    }
    let timer = unsafe { SetTimer(None, 0, tick_ms, None) };
    if timer == 0 {
        for hook in hooks {
            unsafe {
                let _ = UnhookWinEvent(hook);
            }
        }
        return Err("could not start the activity timer".to_string());
    }

    let mut msg = MSG::default();
    loop {
        // GetMessage answers 0 for WM_QUIT and -1 on failure.
        if unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 <= 0 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let pending = PENDING.with_borrow_mut(std::mem::take);
        for raw in pending {
            on_signal(Signal::Window(raw));
        }
        if msg.message == WM_TIMER {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            on_signal(Signal::Tick);
        }
    }

    unsafe {
        let _ = KillTimer(None, timer);
    }
    for hook in hooks {
        unsafe {
            let _ = UnhookWinEvent(hook);
        }
    }
    Ok(())
}

// The process owning the window in front, the window itself and its title.
fn foreground_window() -> Option<(HWND, u32, String)> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_invalid() {
            return None;
        }
        let mut buffer = [0u16; 1024];
        let len = GetWindowTextW(hwnd, &mut buffer) as usize;
        Some((
            hwnd,
            window_pid(hwnd)?,
            String::from_utf16_lossy(&buffer[..len]),
        ))
    }
}

fn window_pid(hwnd: HWND) -> Option<u32> {
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    (pid != 0).then_some(pid)
}

struct HostedFinder {
    frame_pid: u32,
    found: Option<u32>,
}

unsafe extern "system" fn find_hosted(child: HWND, context: LPARAM) -> BOOL {
    let finder = unsafe { &mut *(context.0 as *mut HostedFinder) };
    let Some(pid) = window_pid(child) else {
        return BOOL(1);
    };
    if pid == finder.frame_pid {
        return BOOL(1);
    }
    finder.found = Some(pid);
    BOOL(0)
}

// Store-style apps put their window inside a frame owned by ApplicationFrameHost.
// The app's own window is the frame's child that belongs to another process.
unsafe fn hosted_pid(frame: HWND) -> Option<u32> {
    let mut finder = HostedFinder {
        frame_pid: window_pid(frame)?,
        found: None,
    };
    unsafe {
        let _ = EnumChildWindows(
            Some(frame),
            Some(find_hosted),
            LPARAM(&mut finder as *mut HostedFinder as isize),
        );
    }
    finder.found
}

// Executable name without extension, in lowercase: "chrome" for chrome.exe.
fn process_name(pid: u32) -> Option<String> {
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buffer = [0u16; 1024];
        let mut len = buffer.len() as u32;
        let name = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut len,
        )
        .ok()
        .and_then(|()| {
            let path = String::from_utf16_lossy(&buffer[..len as usize]);
            let file = path.rsplit(['\\', '/']).next()?;
            Some(file.strip_suffix(".exe").unwrap_or(file).to_lowercase())
        });
        let _ = CloseHandle(process);
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{TimeDelta, TimeZone};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SetWindowTextW,
        WINDOW_EX_STYLE, WNDCLASSEXW, WS_OVERLAPPED,
    };
    use windows::core::w;

    fn at(seconds: i64) -> DateTime<Local> {
        Local.with_ymd_and_hms(2026, 12, 10, 9, 0, 0).unwrap() + TimeDelta::seconds(seconds)
    }

    #[test]
    fn recorder_logs_a_window_only_while_it_changes() {
        let mut recorder = Recorder::default();
        let first = recorder.observe(at(0), "chrome", "Inbox");
        assert_eq!(
            first,
            Some(Event::Focus {
                at: at(0),
                app: "chrome".to_string(),
                title: "Inbox".to_string(),
            })
        );
        assert_eq!(recorder.observe(at(10), "chrome", "Inbox"), None);
        // Another tab is a new entry.
        assert_ne!(recorder.observe(at(20), "chrome", "Sent"), None);
        assert_ne!(recorder.observe(at(30), "code", "main.rs"), None);
        assert_eq!(recorder.observe(at(40), "code", "main.rs"), None);
        assert_eq!(recorder.logged, 3);
    }

    #[test]
    fn recorder_logs_idle_transitions_only() {
        let mut recorder = Recorder::default();
        // The user starts out active.
        assert_eq!(recorder.set_idle(at(0), false), None);
        assert_eq!(
            recorder.set_idle(at(60), true),
            Some(Event::Idle {
                at: at(60),
                idle: true
            })
        );
        assert_eq!(recorder.set_idle(at(120), true), None);
        assert_eq!(
            recorder.set_idle(at(180), false),
            Some(Event::Idle {
                at: at(180),
                idle: false
            })
        );
    }

    #[test]
    fn only_the_window_in_front_is_logged() {
        let raw = RawEvent {
            hwnd: 7,
            object: OBJID_WINDOW.0,
            child: 0,
        };
        assert!(raw.concerns(7));
        // A window in the background changed its title.
        assert!(!raw.concerns(8));
        // A control inside the window changed, not the window.
        assert!(!RawEvent { child: 1, ..raw }.concerns(7));
        assert!(!RawEvent { object: 1, ..raw }.concerns(7));
    }

    #[test]
    fn process_name_is_the_executable_name_in_lowercase() {
        let name = process_name(std::process::id()).unwrap();
        assert!(name.starts_with("larkivist"), "{name}");
        assert_eq!(name, name.to_lowercase());
    }

    unsafe extern "system" fn test_window_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    fn hidden_window() -> HWND {
        let class = w!("LarkivistTrackerTest");
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }.unwrap().into();
        let class = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(test_window_proc),
            hInstance: hinstance,
            lpszClassName: class,
            ..Default::default()
        };
        unsafe {
            assert_ne!(RegisterClassExW(&class), 0, "class registration failed");
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class.lpszClassName,
                w!("start"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
            .unwrap()
        }
    }

    // Drives the real hook through a window of our own, which is never shown.
    #[test]
    fn title_changes_reach_the_hook() {
        let stop = Arc::new(AtomicBool::new(false));
        let (events_tx, events_rx) = mpsc::channel();
        let (ticking_tx, ticking_rx) = mpsc::channel();
        let pump_stop = stop.clone();
        let pump = std::thread::spawn(move || {
            pump(
                &[EVENT_OBJECT_NAMECHANGE],
                20,
                &pump_stop,
                |signal| match signal {
                    Signal::Window(raw) => {
                        let _ = events_tx.send(raw);
                    }
                    Signal::Tick => {
                        let _ = ticking_tx.send(());
                    }
                },
            )
        });
        // The first tick proves the hook is in place.
        ticking_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("the hook never started");

        let hwnd = hidden_window();
        let mut seen = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(5);
        for attempt in 0.. {
            if Instant::now() >= deadline {
                break;
            }
            let title = if attempt % 2 == 0 {
                w!("first")
            } else {
                w!("second")
            };
            unsafe {
                let _ = SetWindowTextW(hwnd, title);
            }
            // Windows all over the system change their titles; only ours counts.
            if let Ok(raw) = events_rx.recv_timeout(Duration::from_millis(100))
                && raw.hwnd == hwnd.0 as isize
            {
                seen.push(raw);
            }
        }

        stop.store(true, Ordering::Relaxed);
        pump.join().unwrap().unwrap();
        unsafe {
            DestroyWindow(hwnd).unwrap();
        }

        assert!(!seen.is_empty(), "the hook never reported our window");
        assert_eq!(seen[0].object, OBJID_WINDOW.0);
        assert_eq!(seen[0].child, 0);
    }
}
