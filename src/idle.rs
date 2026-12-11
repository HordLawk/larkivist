use std::time::Duration;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};

// How long ago the user last touched the keyboard or mouse.
pub(crate) fn since_last_input() -> Duration {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // The tick count wraps after about 49 days of uptime, hence the wrapping subtraction.
    unsafe {
        if !GetLastInputInfo(&mut info).as_bool() {
            return Duration::ZERO;
        }
        Duration::from_millis(u64::from(GetTickCount().wrapping_sub(info.dwTime)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::SystemInformation::GetTickCount64;

    #[test]
    fn idle_time_never_exceeds_uptime() {
        let uptime = Duration::from_millis(unsafe { GetTickCount64() });
        assert!(since_last_input() <= uptime);
    }
}
