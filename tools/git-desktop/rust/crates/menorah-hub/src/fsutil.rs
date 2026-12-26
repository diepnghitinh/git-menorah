// Ghi tệp an toàn: quyền 0600 cho tệp riêng, ghi nguyên tử (tệp tạm + đổi tên) cho tệp người dùng đang dùng.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

/// `fs.writeFileSync(file, data, { mode })`: quyền chỉ áp dụng khi tệp được tạo mới.
pub(crate) fn write_file_mode(file: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut f = opts.open(file)?;
    f.write_all(data)?;
    f.flush()
}

/// Đọc tệp văn bản; chưa có tệp = None. Byte không phải UTF-8 thành U+FFFD như Node.
pub(crate) fn read_text_opt(file: &Path) -> io::Result<Option<String>> {
    match fs::read(file) {
        Ok(b) => Ok(Some(String::from_utf8_lossy(&b).into_owned())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn existing_mode(file: &Path) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = fs::metadata(file) {
            return m.permissions().mode() & 0o777;
        }
    }
    #[cfg(not(unix))]
    let _ = file;
    0o600
}

#[cfg(windows)]
fn rename_busy(e: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
    e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(5 | 32 | 33))
}
#[cfg(not(windows))]
fn rename_busy(_e: &io::Error) -> bool {
    false
}

/// Ghi qua tệp tạm cạnh tệp đích rồi đổi tên đè; giữ quyền của tệp đang có (mới thì 0600).
pub(crate) fn write_atomic(file: &Path, data: &[u8]) -> io::Result<()> {
    let mode = existing_mode(file);
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut tmp = file.as_os_str().to_owned();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let tmp = Path::new(&tmp);
    write_file_mode(tmp, data, mode)?;
    // Windows: đổi tên đè tệp đang bị process khác mở (antivirus, editor, Claude Code) có thể báo EPERM/EBUSY một lúc — thử lại.
    let mut tries = 0;
    loop {
        match fs::rename(tmp, file) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if tries >= 10 || !rename_busy(&e) {
                    let _ = fs::remove_file(tmp);
                    return Err(e);
                }
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}

/// `fs.rmSync(file, { force: true })`.
pub(crate) fn remove_file_force(file: &Path) -> io::Result<()> {
    match fs::remove_file(file) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Lỗi tệp kèm đường dẫn, để người dùng biết tệp nào.
pub(crate) fn io_err(file: &Path, e: io::Error) -> String {
    format!("{}: {e}", file.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_keeps_mode_and_leaves_no_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sub").join("settings.json");
        write_atomic(&file, b"one").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "one");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
            write_atomic(&file, b"two").unwrap();
            assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o644);
        }
        write_atomic(&file, b"three").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "three");
        let names: Vec<_> = fs::read_dir(file.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1);
        assert_eq!(read_text_opt(&dir.path().join("missing")).unwrap(), None);
        remove_file_force(&dir.path().join("missing")).unwrap();
    }
}
