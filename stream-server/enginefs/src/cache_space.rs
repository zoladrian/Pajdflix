use std::{future::Future, io, path::Path};

pub const SYSTEM_RESERVE: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Shortage {
    pub available_bytes: u64,
    pub required_bytes: u64,
}

impl Shortage {
    pub fn message(self) -> String {
        const MIB: u64 = 1024 * 1024;
        format!(
            "Za mało miejsca na cache pobierania. Wolne {} MiB, potrzeba {} MiB. Zwolnij miejsce i spróbuj ponownie.",
            self.available_bytes / MIB,
            self.required_bytes.div_ceil(MIB)
        )
    }
}

impl std::fmt::Display for Shortage {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message())
    }
}

impl std::error::Error for Shortage {}

type WriteShortages = std::collections::HashMap<String, (std::time::Instant, Shortage)>;
static WRITE_SHORTAGES: std::sync::LazyLock<parking_lot::Mutex<WriteShortages>> =
    std::sync::LazyLock::new(Default::default);

pub fn require(path: &Path, growth: u64) -> anyhow::Result<()> {
    let available_bytes = available(path)?;
    let required_bytes = SYSTEM_RESERVE.saturating_add(growth);
    if available_bytes < required_bytes {
        return Err(Shortage { available_bytes, required_bytes }.into());
    }
    Ok(())
}

pub(crate) fn record_write_shortage(hash: &str, shortage: Shortage) {
    let mut failures = WRITE_SHORTAGES.lock();
    failures.retain(|_, (at, _)| at.elapsed().as_secs() <= 45);
    if !failures.contains_key(hash) {
        tracing::warn!(info_hash = hash, reason = "storage_full",
            available_bytes = shortage.available_bytes, required_bytes = shortage.required_bytes,
            "download_cache_write_refused");
    }
    failures.insert(hash.to_owned(), (std::time::Instant::now(), shortage));
}

pub fn recent_write_shortage(hash: &str) -> Option<Shortage> {
    WRITE_SHORTAGES.lock().get(hash)
        .and_then(|(at, shortage)| (at.elapsed().as_secs() <= 45).then_some(*shortage))
}

pub fn clear_write_shortages() {
    WRITE_SHORTAGES.lock().clear();
}

pub async fn check(
    path: &Path,
    required_bytes: u64,
    cleanup: impl Future<Output = ()>,
) -> io::Result<Option<Shortage>> {
    check_with(|| available(path), required_bytes, cleanup).await
}

async fn check_with(
    mut measure: impl FnMut() -> io::Result<u64>,
    required_bytes: u64,
    cleanup: impl Future<Output = ()>,
) -> io::Result<Option<Shortage>> {
    if measure()? >= required_bytes {
        return Ok(None);
    }
    cleanup.await;
    let available_bytes = measure()?;
    Ok((available_bytes < required_bytes).then_some(Shortage {
        available_bytes,
        required_bytes,
    }))
}

#[cfg(unix)]
pub fn available(path: &Path) -> io::Result<u64> {
    use std::{ffi::CString, mem::MaybeUninit, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes())?;
    let mut info = MaybeUninit::<libc::statvfs>::uninit();
    // statvfs writes the structure on success and the path is NUL-terminated.
    if unsafe { libc::statvfs(path.as_ptr(), info.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    #[allow(clippy::unnecessary_cast)]
    Ok((info.f_bavail as u64).saturating_mul(info.f_frsize as u64))
}

#[cfg(windows)]
pub fn available(path: &Path) -> io::Result<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut bytes = 0;
    // The first output counts bytes available to the caller, including filesystem quotas.
    if unsafe {
        GetDiskFreeSpaceExW(
            path.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[tokio::test]
    async fn rechecks_space_after_cleanup_and_reports_the_new_values() {
        let free = Cell::new(25);
        let result = check_with(|| Ok(free.get()), 100, async {
            free.set(53);
        })
        .await
        .unwrap();
        assert_eq!(
            result,
            Some(Shortage {
                available_bytes: 53,
                required_bytes: 100
            })
        );
        let result = check_with(|| Ok(free.get()), 100, async {
            free.set(100);
        })
        .await
        .unwrap();
        assert_eq!(result, None);
        let result = check_with(|| Ok(free.get()), 100, async {
            panic!("space was already sufficient");
        })
        .await
        .unwrap();
        assert_eq!(result, None);
    }
}
