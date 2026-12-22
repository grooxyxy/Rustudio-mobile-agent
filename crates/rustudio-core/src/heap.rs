//! Giving freed memory back to the system.
//!
//! glibc keeps what a program frees: after a place load the thousands of
//! small blocks behind it (the file's property tables before they are shared,
//! decoded images, asset bytes) stayed in the process for good. On Linux the
//! editor held the same 1.8 GB with the compact property store as without
//! it, where Windows fell by 1 GB. `malloc_trim` returns the free pages; it
//! is called at the two moments a lot was just freed.

/// Returns free heap pages to the system (glibc, and bionic on Android;
/// nothing elsewhere, where the allocator does it by itself).
pub fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: malloc_trim only releases memory the allocator holds free.
        unsafe {
            libc::malloc_trim(0);
        }
    }
    #[cfg(target_os = "android")]
    {
        // bionic's allocators (scudo, jemalloc) keep freed pages for a
        // while too; `mallopt(M_PURGE, 0)` (malloc.h, API 28+) returns
        // them now, as malloc_trim does on glibc. What the process holds
        // is what `lmkd` judges it by, so a place closed or a Play session
        // ended should show in the resident size at once.
        const M_PURGE: libc::c_int = -101;
        extern "C" {
            // (bionic's; the libc crate doesn't declare it for Android)
            fn mallopt(param: libc::c_int, value: libc::c_int) -> libc::c_int;
        }
        // SAFETY: mallopt with M_PURGE only releases memory the allocator
        // holds free; an unknown option (an older bionic) returns 0.
        unsafe {
            mallopt(M_PURGE, 0);
        }
    }
}

/// Called every frame with whether assets are still loading: trims once,
/// a second after a burst of loading ends.
pub fn settle(busy: bool) {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::Instant;
    static PENDING: AtomicBool = AtomicBool::new(false);
    if !busy && !PENDING.load(Ordering::Relaxed) {
        return;
    }
    static STATE: Mutex<(bool, Option<Instant>)> = Mutex::new((false, None));
    let mut s = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if busy {
        PENDING.store(true, Ordering::Relaxed);
        *s = (true, None);
    } else if s.0 {
        match s.1 {
            None => s.1 = Some(Instant::now()),
            Some(t) if t.elapsed().as_secs_f32() >= 1.0 => {
                *s = (false, None);
                PENDING.store(false, Ordering::Relaxed);
                drop(s);
                trim();
            }
            Some(_) => {}
        }
    }
}
