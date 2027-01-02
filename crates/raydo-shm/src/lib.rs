use std::io;
use std::os::fd::AsFd;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, Ordering};

use rustix::mm::{mmap, munmap, MapFlags, ProtFlags};
use rustix::thread::futex;

const PAGE: u64 = 4096;

struct Mapping {
    base: NonNull<core::ffi::c_void>,
}

unsafe impl Send for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        let _ = unsafe { munmap(self.base.as_ptr(), PAGE as usize) };
    }
}

fn map_word(fd: impl AsFd, offset: u64) -> io::Result<(Mapping, usize)> {
    if offset % 4 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "futex word offset is not 4-byte aligned",
        ));
    }
    let fd = fd.as_fd();
    let seals = rustix::fs::fcntl_get_seals(fd).map_err(io::Error::from)?;
    if !seals.contains(rustix::fs::SealFlags::SHRINK) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "shared region is not sealed against shrinking",
        ));
    }
    let size = rustix::fs::fstat(fd).map_err(io::Error::from)?.st_size;
    let end = offset
        .checked_add(4)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "futex word offset overflows"))?;
    if u64::try_from(size).map_or(true, |size| size < end) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "futex word lies beyond the end of the shared region",
        ));
    }
    let page = offset & !(PAGE - 1);
    let within = (offset - page) as usize;
    let ptr = unsafe {
        mmap(
            std::ptr::null_mut(),
            PAGE as usize,
            ProtFlags::READ | ProtFlags::WRITE,
            MapFlags::SHARED,
            fd,
            page,
        )
    }
    .map_err(io::Error::from)?;
    let base = NonNull::new(ptr).ok_or_else(|| io::Error::other("mmap returned null"))?;
    Ok((Mapping { base }, within))
}

fn word<'a>(mapping: &'a Mapping, within: usize) -> &'a AtomicU32 {
    unsafe { &*mapping.base.as_ptr().cast::<u8>().add(within).cast::<AtomicU32>() }
}

pub fn set_bit_and_wake(fd: impl AsFd, offset: u64, bit: u32, waiters: u32) -> io::Result<bool> {
    let (mapping, within) = map_word(fd, offset)?;
    let atom = word(&mapping, within);
    let old = atom.fetch_or(bit, Ordering::SeqCst);
    if old & bit != 0 {
        return Ok(false);
    }
    futex::wake(atom, futex::Flags::empty(), waiters).map_err(io::Error::from)?;
    Ok(true)
}

pub fn wake(fd: impl AsFd, offset: u64, waiters: u32) -> io::Result<usize> {
    let (mapping, within) = map_word(fd, offset)?;
    futex::wake(word(&mapping, within), futex::Flags::empty(), waiters).map_err(io::Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::os::unix::fs::FileExt;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn backing() -> File {
        let fd = rustix::fs::memfd_create(
            "raydo-shm-test",
            rustix::fs::MemfdFlags::CLOEXEC | rustix::fs::MemfdFlags::ALLOW_SEALING,
        )
        .unwrap();
        let f = File::from(fd);
        f.set_len(8192).unwrap();
        rustix::fs::fcntl_add_seals(&f, rustix::fs::SealFlags::SHRINK).unwrap();
        f
    }

    #[test]
    fn unsealed_region_is_refused_instead_of_mapped() {
        let fd = rustix::fs::memfd_create("raydo-shm-unsealed", rustix::fs::MemfdFlags::CLOEXEC).unwrap();
        let f = File::from(fd);
        f.set_len(8192).unwrap();
        assert!(set_bit_and_wake(&f, 8, 1, 1).is_err());
        assert!(wake(&f, 8, 1).is_err());
    }

    #[test]
    fn word_beyond_the_region_is_rejected() {
        let f = backing();
        assert!(set_bit_and_wake(&f, 8192, 1, 1).is_err());
        assert!(wake(&f, 8192 - 4 + 4, 1).is_err());
        assert!(wake(&f, 8188, 1).is_ok());
    }

    #[test]
    fn guest_cannot_shrink_a_sealed_region_under_the_mapping() {
        let f = backing();
        let guest = f.try_clone().unwrap();
        assert!(guest.set_len(0).is_err());
        assert!(set_bit_and_wake(&f, 8, 1, 1).unwrap());
    }

    #[test]
    fn set_bit_writes_the_shared_word_once() {
        let f = backing();
        assert!(set_bit_and_wake(&f, 8, 1, 1).unwrap());
        assert!(!set_bit_and_wake(&f, 8, 1, 1).unwrap());
        let mut buf = [0u8; 4];
        f.read_exact_at(&mut buf, 8).unwrap();
        assert_eq!(u32::from_le_bytes(buf), 1);
    }

    #[test]
    fn rejects_unaligned_offsets() {
        let f = backing();
        assert!(wake(&f, 6, 1).is_err());
    }

    #[test]
    fn wake_releases_a_blocked_waiter() {
        let f = Arc::new(backing());
        let (mapping, within) = map_word(&*f, 4100).unwrap();
        let started = Instant::now();
        let waiter = std::thread::spawn(move || {
            let atom = word(&mapping, within);
            while atom.load(Ordering::SeqCst) == 0 {
                let _ = futex::wait(atom, futex::Flags::empty(), 0, Some(&rustix::time::Timespec { tv_sec: 5, tv_nsec: 0 }));
            }
            started.elapsed()
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(set_bit_and_wake(&*f, 4100, 1, 1).unwrap());
        let waited = waiter.join().unwrap();
        assert!(waited < Duration::from_secs(3), "waiter woke after {waited:?}");
    }
}
