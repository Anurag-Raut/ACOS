//! The FUSE mounts of one Session, in the event loop of the Session Controller.
//!
//! One epoll set holds a socket per started process and then the FUSE descriptor
//! that the `storage-exec` helper sent on it. The peer loop polls the set, so a
//! mount costs a descriptor and no thread. The first request of a process starts
//! the thread that serves it.

use std::collections::HashMap;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use rustix::event::epoll;

use super::fuse::{self, MountIds};
use super::{SharedStorage, StorageCaller};
use crate::permissions::PermissionStore;
use crate::DeliveryWake;

enum Source {
    Expected {
        listener: UnixListener,
        package: String,
        uid: u32,
    },
    Mounted {
        fd: OwnedFd,
        ids: MountIds,
        package: String,
        uid: u32,
    },
}

impl AsFd for Source {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            Self::Expected { listener, .. } => listener.as_fd(),
            Self::Mounted { fd, .. } => fd.as_fd(),
        }
    }
}

/// The FUSE mounts of one Session.
pub struct SharedMounts {
    epoll: OwnedFd,
    sources: Mutex<HashMap<u64, Source>>,
    shared: Arc<Mutex<SharedStorage>>,
    permissions: Arc<Mutex<PermissionStore>>,
    wake: Arc<DeliveryWake>,
}

impl std::fmt::Debug for SharedMounts {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SharedMounts")
            .field("sources", &self.sources().len())
            .finish()
    }
}

impl SharedMounts {
    /// An empty set.
    pub fn new(
        shared: Arc<Mutex<SharedStorage>>,
        permissions: Arc<Mutex<PermissionStore>>,
        wake: Arc<DeliveryWake>,
    ) -> io::Result<Self> {
        Ok(Self {
            epoll: epoll::create(epoll::CreateFlags::CLOEXEC)?,
            sources: Mutex::default(),
            shared,
            permissions,
            wake,
        })
    }

    /// The descriptor that is readable when [`Self::pump`] has work.
    #[must_use]
    pub fn poll_fd(&self) -> i32 {
        self.epoll.as_raw_fd()
    }

    fn sources(&self) -> MutexGuard<'_, HashMap<u64, Source>> {
        self.sources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn add(&self, source: Source) -> io::Result<()> {
        let key = source.as_fd().as_raw_fd() as u64;
        let mut sources = self.sources();
        epoll::add(
            &self.epoll,
            &source,
            epoll::EventData::new_u64(key),
            epoll::EventFlags::IN,
        )?;
        sources.insert(key, source);
        Ok(())
    }

    /// Wait on `socket` for the mount of a process that is about to start.
    pub fn expect(&self, socket: &Path, package: &str, uid: u32) -> io::Result<()> {
        match std::fs::remove_file(socket) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        self.add(Source::Expected {
            listener: UnixListener::bind(socket)?,
            package: package.to_string(),
            uid,
        })
    }

    /// Take the mounts that arrived and start to serve the ones in use.
    pub fn pump(&self) {
        let mut events = Vec::with_capacity(16);
        let none = rustix::time::Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if epoll::wait(
            &self.epoll,
            rustix::buffer::spare_capacity(&mut events),
            Some(&none),
        )
        .is_err()
        {
            return;
        }
        for event in events {
            let Some(source) = self.sources().remove(&event.data.u64()) else {
                continue;
            };
            let flags = event.flags;
            let _ = epoll::delete(&self.epoll, &source);
            match source {
                Source::Expected {
                    listener,
                    package,
                    uid,
                } => {
                    let mounted = listener
                        .accept()
                        .and_then(|(stream, _)| {
                            stream.set_read_timeout(Some(std::time::Duration::from_secs(1)))?;
                            fuse::receive_mount(&stream)
                        })
                        .and_then(|(fd, ids)| {
                            self.add(Source::Mounted {
                                fd,
                                ids,
                                package: package.clone(),
                                uid,
                            })
                        });
                    if let Err(error) = mounted {
                        eprintln!("raydo-art: shared storage of {package} did not start: {error}");
                    }
                }
                Source::Mounted {
                    fd,
                    ids,
                    package,
                    uid,
                } if !flags.contains(epoll::EventFlags::ERR) => {
                    self.serve(fd, ids, package, uid);
                }
                Source::Mounted { .. } => {}
            }
        }
    }

    fn serve(&self, fd: OwnedFd, ids: MountIds, package: String, uid: u32) {
        let shared = Arc::clone(&self.shared);
        let permissions = Arc::clone(&self.permissions);
        let wake = Arc::clone(&self.wake);
        let name = package.clone();
        let started = std::thread::Builder::new()
            .name("shared-storage".into())
            .stack_size(256 * 1024)
            .spawn(move || {
                let caller = || {
                    StorageCaller::for_uid(
                        &permissions
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner),
                        uid,
                    )
                };
                fuse::serve(&fd, shared, &package, ids, &caller, &|| wake.wake());
            });
        if let Err(error) = started {
            eprintln!("raydo-art: shared storage of {name} did not start: {error}");
        }
    }
}
