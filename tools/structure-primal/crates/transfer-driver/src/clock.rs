use std::os::raw::{c_int, c_long};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[repr(C)]
struct Timespec {
    seconds: c_long,
    nanoseconds: c_long,
}

extern "C" {
    fn clock_gettime(clock: c_int, time: *mut Timespec) -> c_int;
    fn signal(number: c_int, handler: extern "C" fn(c_int)) -> usize;
}

pub(crate) static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: c_int) {
    STOP.store(true, Ordering::Relaxed);
}

pub(crate) fn install_stop_handlers() {
    const SIGINT: c_int = 2;
    const SIGTERM: c_int = 15;
    // The handler only writes a lock-free atomic on the Linux benchmark host.
    unsafe {
        signal(SIGINT, stop);
        signal(SIGTERM, stop);
    }
}

pub(crate) fn monotonic_ns() -> u64 {
    let mut time = Timespec {
        seconds: 0,
        nanoseconds: 0,
    };
    const CLOCK_MONOTONIC: c_int = 1;
    assert_eq!(unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) }, 0);
    time.seconds as u64 * 1_000_000_000 + time.nanoseconds as u64
}

pub(crate) fn instant(deadline_ns: u64) -> Result<Instant, String> {
    let now = Instant::now();
    now.checked_add(Duration::from_nanos(
        deadline_ns.saturating_sub(monotonic_ns()),
    ))
    .ok_or_else(|| "deadline exceeds the worker clock range".into())
}
