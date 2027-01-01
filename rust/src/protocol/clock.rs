//! Time base and real-time helpers for the audio threads.

use std::sync::LazyLock;
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::*;
use windows::core::w;

const NTP_EPOCH_OFFSET: u64 = 0x83AA_7E80;

/// The wall clock is read once, everything after comes from the monotonic counter, so a Windows clock sync in the
/// middle of a session cannot shift the timeline.
static BASE: LazyLock<(Instant, u64)> = LazyLock::new(|| {
    let unix = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    (Instant::now(), (NTP_EPOCH_OFFSET << 32).wrapping_add(to_ntp_units(unix)))
});

fn to_ntp_units(d: Duration) -> u64 {
    (d.as_secs() << 32) | (((d.subsec_nanos() as u64) << 32) / 1_000_000_000)
}

/// NTP time of an instant, which may lie before the clock base.
pub fn ntp_at(t: Instant) -> u64 {
    let (base, ntp) = *BASE;
    match t.checked_duration_since(base) {
        Some(after) => ntp.wrapping_add(to_ntp_units(after)),
        None => ntp.wrapping_sub(to_ntp_units(base.duration_since(t))),
    }
}

pub fn ntp_now() -> u64 {
    ntp_at(Instant::now())
}

pub fn raise_thread_priority(priority: THREAD_PRIORITY) {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), priority) };
}

/// Registers the thread as "Pro Audio" with the multimedia scheduler for as long as it lives.
pub struct ProAudio(HANDLE);

impl ProAudio {
    pub fn enter() -> ProAudio {
        raise_thread_priority(THREAD_PRIORITY_HIGHEST);
        let mut index = 0;
        ProAudio(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }.unwrap_or_default())
    }
}

impl Drop for ProAudio {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
        }
    }
}

/// Sleeps with about half a millisecond of accuracy; a plain sleep can take 15 ms.
pub struct PreciseTimer(HANDLE);

impl PreciseTimer {
    pub fn new() -> PreciseTimer {
        let access = TIMER_ALL_ACCESS.0;
        PreciseTimer(
            unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, access) }
                .unwrap_or_default(),
        )
    }

    pub fn wait(&self, duration: Duration) {
        let due = -(duration.as_nanos() as i64 / 100);
        unsafe {
            if !self.0.is_invalid() && SetWaitableTimer(self.0, &due, 0, None, None, false).is_ok() {
                WaitForSingleObject(self.0, 1000);
                return;
            }
        }
        std::thread::sleep(duration);
    }
}

impl Drop for PreciseTimer {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_second_is_two_to_the_32_units() {
        let now = Instant::now();
        let second = ntp_at(now + Duration::from_secs(1)).wrapping_sub(ntp_at(now));
        assert!(second.abs_diff(1 << 32) < 8);
        // Before the base as well.
        let before = BASE.0 - Duration::from_secs(1);
        assert!(BASE.1.wrapping_sub(ntp_at(before)).abs_diff(1 << 32) < 8);
    }
}
