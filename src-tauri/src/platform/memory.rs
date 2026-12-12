//! Process memory figures used by the spike measurements.
//!
//! Windows reports both the current working set and the peak working set
//! (the largest working set since process start) through
//! `K32GetProcessMemoryInfo`. The peak figure is a lower bound on the most
//! memory the process ever held resident, which is what we want when
//! reporting the cost of one offscreen render.

#[cfg(windows)]
pub fn peak_working_set_mb() -> f64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        ..unsafe { std::mem::zeroed() }
    };
    let ok = unsafe {
        K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut counters,
            std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
        )
    };
    if ok == 1 {
        counters.PeakWorkingSetSize as f64 / (1024.0 * 1024.0)
    } else {
        0.0
    }
}

#[cfg(not(windows))]
pub fn peak_working_set_mb() -> f64 {
    0.0
}
