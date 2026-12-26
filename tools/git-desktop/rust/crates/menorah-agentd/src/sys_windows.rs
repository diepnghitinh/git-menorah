// Phần riêng của Windows. Không có SIGSTOP: bộ giới hạn chỉ đo (LIMITS_SUPPORTED = false), không
// gửi tín hiệu.

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::SystemInformation::{GetLocalTime, GlobalMemoryStatusEx, MEMORYSTATUSEX};

pub(crate) const LIMITS_SUPPORTED: bool = false;

pub(crate) fn signal_stop(_pid: i32) {}
pub(crate) fn signal_cont(_pid: i32) {}
pub(crate) fn signal_term(_pid: i32) {}
pub(crate) fn signal_kill(_pid: i32) {}

pub(crate) fn total_mem_mb() -> f64 {
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return 0.0;
    }
    m.ullTotalPhys as f64 / 1024.0 / 1024.0
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (m <= 2) as i64, m, d)
}

// (năm, tháng, ngày) theo giờ máy của `days_back` ngày trước (bỏ qua lệch 1 giờ lúc đổi mùa).
pub(crate) fn local_ymd(days_back: i64) -> (i32, u32, u32) {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe {
        GetLocalTime(&mut st);
    }
    let days = days_from_civil(st.wYear as i64, st.wMonth as i64, st.wDay as i64) - days_back;
    let (y, m, d) = civil_from_days(days);
    (y as i32, m as u32, d as u32)
}
