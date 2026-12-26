// Phần riêng của Unix: tín hiệu cho bộ giới hạn, tổng RAM, ngày theo giờ máy.

pub(crate) const LIMITS_SUPPORTED: bool = true;

fn kill(pid: i32, sig: libc::c_int) {
    if pid != 0 {
        unsafe {
            libc::kill(pid, sig);
        }
    }
}

pub(crate) fn signal_stop(pid: i32) {
    kill(pid, libc::SIGSTOP)
}
pub(crate) fn signal_cont(pid: i32) {
    kill(pid, libc::SIGCONT)
}
pub(crate) fn signal_term(pid: i32) {
    kill(pid, libc::SIGTERM)
}
pub(crate) fn signal_kill(pid: i32) {
    kill(pid, libc::SIGKILL)
}
pub(crate) fn signal_hup(pid: i32) {
    kill(pid, libc::SIGHUP)
}

#[cfg(target_os = "macos")]
pub(crate) fn total_mem_mb() -> f64 {
    let mut n: u64 = 0;
    let mut len = std::mem::size_of::<u64>();
    let rc = unsafe { libc::sysctlbyname(c"hw.memsize".as_ptr(), (&mut n as *mut u64).cast(), &mut len, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return 0.0;
    }
    n as f64 / 1024.0 / 1024.0
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn total_mem_mb() -> f64 {
    let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
    if pages <= 0 || size <= 0 {
        return 0.0;
    }
    pages as f64 * size as f64 / 1024.0 / 1024.0
}

// (năm, tháng, ngày) theo giờ máy của thời điểm `days_back` × 24 giờ trước.
pub(crate) fn local_ymd(days_back: i64) -> (i32, u32, u32) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let t = (now - days_back * 86400) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::localtime_r(&t, &mut tm);
    }
    (tm.tm_year + 1900, (tm.tm_mon + 1) as u32, tm.tm_mday as u32)
}
