use std::{
    io,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

pub(super) use crate::ports::shutdown::SIGNAL;
pub use crate::ports::shutdown::request_shutdown;
#[cfg(unix)]
extern "C" fn signal(_: libc::c_int) {
    SIGNAL.store(true, Ordering::Relaxed)
}
#[cfg(windows)]
unsafe extern "system" fn signal(event: u32) -> i32 {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_SHUTDOWN_EVENT,
    };
    match event {
        CTRL_BREAK_EVENT | CTRL_C_EVENT | CTRL_CLOSE_EVENT | CTRL_SHUTDOWN_EVENT => {
            SIGNAL.store(true, Ordering::Relaxed);
            1
        }
        _ => 0,
    }
}
pub fn install_signals() -> io::Result<()> {
    #[cfg(unix)]
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        for sig in [libc::SIGINT, libc::SIGTERM] {
            if libc::sigaction(sig, &action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    #[cfg(windows)]
    if unsafe { windows_sys::Win32::System::Console::SetConsoleCtrlHandler(Some(signal), 1) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) const ESTOP_POLL_INTERVAL: Duration = Duration::from_secs(2);

pub(super) fn stop_check_due(deadline: &mut Instant, now: Instant) -> bool {
    if now < *deadline {
        return false;
    }
    *deadline = now + Duration::from_millis(250);
    true
}

pub(super) fn estop_poll_due(deadline: &mut Instant, now: Instant) -> bool {
    if now < *deadline {
        return false;
    }
    *deadline = now + ESTOP_POLL_INTERVAL;
    true
}

#[test]
fn stop_checks_are_throttled_independently_of_api_ticks() {
    let start = Instant::now();
    let mut deadline = start;
    let ticks = (0..50).map(|i| start + Duration::from_millis(i * 20));
    assert_eq!(
        ticks
            .filter(|&at| stop_check_due(&mut deadline, at))
            .count(),
        4
    );
}

#[test]
fn estop_poll_is_decoupled_from_stop_checks_at_two_second_cadence() {
    let start = Instant::now();
    let mut stop_deadline = start;
    let mut estop_deadline = start;
    let ticks: Vec<Instant> = (0..24)
        .map(|i| start + Duration::from_millis(i * 250))
        .collect();
    let stop_fires = ticks
        .iter()
        .filter(|&&at| stop_check_due(&mut stop_deadline, at))
        .count();
    let estop_fires = ticks
        .iter()
        .filter(|&&at| estop_poll_due(&mut estop_deadline, at))
        .count();
    assert_eq!(stop_fires, 24);
    assert_eq!(estop_fires, 3);
}
