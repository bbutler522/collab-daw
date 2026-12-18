//! A named, cross-process wake-up: POSIX named semaphores on macOS and
//! Linux, a named auto-reset event on Windows.
//!
//! Only the app-to-host direction uses it. The host blocks in [`Signal::wait`]
//! between blocks; the app's audio thread calls [`Signal::post`], one system
//! call that never blocks. The reply direction is a spin on shared memory,
//! because the audio thread must not sleep.

use std::io;

/// A name that fits every platform's limit (macOS allows 31 bytes).
pub fn unique_name(n: u64) -> String {
    let pid = std::process::id();
    if cfg!(windows) {
        format!("Local\\cdaw.{pid:x}.{n:x}")
    } else {
        format!("/cdaw.{pid:x}.{n:x}")
    }
}

#[cfg(unix)]
mod imp {
    use std::ffi::CString;
    use std::io;
    use std::sync::atomic::{AtomicBool, Ordering};

    pub struct Signal {
        sem: *mut libc::sem_t,
        name: CString,
        owner: AtomicBool,
    }

    // POSIX semaphores are safe to use from any thread.
    unsafe impl Send for Signal {}
    unsafe impl Sync for Signal {}

    impl Signal {
        pub fn create(name: &str) -> io::Result<Self> {
            let name = CString::new(name).map_err(io::Error::other)?;
            // SAFETY: valid C string; the variadic mode and value are u32s.
            let sem = unsafe {
                libc::sem_open(
                    name.as_ptr(),
                    libc::O_CREAT | libc::O_EXCL,
                    0o600 as libc::c_uint,
                    0 as libc::c_uint,
                )
            };
            if sem == libc::SEM_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                sem,
                name,
                owner: AtomicBool::new(true),
            })
        }

        pub fn open(name: &str) -> io::Result<Self> {
            let name = CString::new(name).map_err(io::Error::other)?;
            // SAFETY: valid C string.
            let sem = unsafe { libc::sem_open(name.as_ptr(), 0) };
            if sem == libc::SEM_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                sem,
                name,
                owner: AtomicBool::new(false),
            })
        }

        #[inline]
        pub fn post(&self) {
            // SAFETY: the semaphore is open for our lifetime.
            unsafe { libc::sem_post(self.sem) };
        }

        pub fn wait(&self) -> io::Result<()> {
            loop {
                // SAFETY: as above.
                if unsafe { libc::sem_wait(self.sem) } == 0 {
                    return Ok(());
                }
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }

        /// Removes the name; both sides keep their open handles.
        pub fn unlink(&self) {
            if self.owner.swap(false, Ordering::AcqRel) {
                // SAFETY: valid C string.
                unsafe { libc::sem_unlink(self.name.as_ptr()) };
            }
        }
    }

    impl Drop for Signal {
        fn drop(&mut self) {
            self.unlink();
            // SAFETY: opened in create/open, closed once.
            unsafe { libc::sem_close(self.sem) };
        }
    }
}

#[cfg(windows)]
mod imp {
    use std::io;
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
        SYNCHRONIZATION_SYNCHRONIZE,
    };

    pub struct Signal {
        handle: HANDLE,
    }

    unsafe impl Send for Signal {}
    unsafe impl Sync for Signal {}

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    impl Signal {
        pub fn create(name: &str) -> io::Result<Self> {
            let name = wide(name);
            // SAFETY: valid wide string; auto-reset, initially unsignalled.
            let handle = unsafe { CreateEventW(std::ptr::null(), 0, 0, name.as_ptr()) };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }

        pub fn open(name: &str) -> io::Result<Self> {
            let name = wide(name);
            // SAFETY: valid wide string.
            let handle = unsafe {
                OpenEventW(
                    EVENT_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
                    0,
                    name.as_ptr(),
                )
            };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }

        #[inline]
        pub fn post(&self) {
            // SAFETY: the handle is open for our lifetime.
            unsafe { SetEvent(self.handle) };
        }

        pub fn wait(&self) -> io::Result<()> {
            // SAFETY: as above.
            match unsafe { WaitForSingleObject(self.handle, INFINITE) } {
                WAIT_OBJECT_0 => Ok(()),
                _ => Err(io::Error::last_os_error()),
            }
        }

        /// Named events disappear with their last handle.
        pub fn unlink(&self) {}
    }

    impl Drop for Signal {
        fn drop(&mut self) {
            // SAFETY: opened once, closed once.
            unsafe { CloseHandle(self.handle) };
        }
    }
}

pub use imp::Signal;

impl Signal {
    /// Creates a signal under a fresh name and returns both.
    pub fn create_unique(n: u64) -> io::Result<(Self, String)> {
        let name = unique_name(n);
        Ok((Signal::create(&name)?, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[test]
    fn wakes_a_waiter() {
        let (a, name) = Signal::create_unique(999_001).unwrap();
        let b = Arc::new(Signal::open(&name).unwrap());
        let waiter = {
            let b = Arc::clone(&b);
            std::thread::spawn(move || {
                let t = Instant::now();
                b.wait().unwrap();
                t.elapsed()
            })
        };
        std::thread::sleep(Duration::from_millis(30));
        a.post();
        let waited = waiter.join().unwrap();
        assert!(waited >= Duration::from_millis(20), "{waited:?}");
        // A post with nobody waiting is remembered.
        a.post();
        b.wait().unwrap();
    }
}
