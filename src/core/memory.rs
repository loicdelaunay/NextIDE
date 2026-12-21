//! Giving freed memory back to the system. The analyses of a large file or solution allocate a
//! lot for a moment (a syntax tree each); the allocator of Linux keeps what they free, which
//! would count as NextIDE's for the rest of the session (150 to 200 MB after a file of 30,000
//! lines). Windows and macOS give it back on their own.

/// Freed memory worth giving back.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const WORTH: usize = 48 * 1024 * 1024;

/// Background work ended: a little later, once what follows it is over too, the memory it freed
/// is given back. Calls made meanwhile are covered by the same pass.
pub fn release_soon() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        use std::sync::atomic::{AtomicBool, Ordering};
        static PENDING: AtomicBool = AtomicBool::new(false);
        if PENDING.swap(true, Ordering::Relaxed) {
            return;
        }
        let started = std::thread::Builder::new().name("nextide-memory".into()).spawn(|| {
            std::thread::sleep(std::time::Duration::from_secs(6));
            PENDING.store(false, Ordering::Relaxed);
            // SAFETY: plain calls of the C library, safe from any thread.
            unsafe {
                if libc::mallinfo2().fordblks > WORTH {
                    libc::malloc_trim(0);
                }
            }
        });
        if started.is_err() {
            PENDING.store(false, Ordering::Relaxed);
        }
    }
}
