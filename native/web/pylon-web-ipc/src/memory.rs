//! Memory two processes see: without a name, so that no third one can open it, and passed on as a
//! handle. Of a fixed size on both systems, so neither side can pull it from under the other.

use std::io;

#[cfg(target_os = "linux")]
mod os {
    use std::{
        io,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
    };

    pub type Handle = OwnedFd;

    pub fn create(len: usize) -> io::Result<OwnedFd> {
        // SAFETY: the name is a valid C string, and the descriptor that comes back is ours alone.
        let fd = unsafe {
            let fd = libc::memfd_create(
                c"pylon-web".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            );
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            OwnedFd::from_raw_fd(fd)
        };
        // Sealed at this size: a side that shrank it would end the other with a bus error.
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        // SAFETY: plain calls on a descriptor that is open.
        unsafe {
            if libc::ftruncate(fd.as_raw_fd(), len as i64) != 0
                || libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) != 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(fd)
    }

    pub fn map(fd: &OwnedFd, len: usize) -> io::Result<*mut u8> {
        // SAFETY: `stat` is a valid place for the result, and the mapping is a new one, placed by
        // the system. Its size is checked against the file's, so all of it is backed.
        unsafe {
            let mut stat: libc::stat = std::mem::zeroed();
            if libc::fstat(fd.as_raw_fd(), &mut stat) != 0 {
                return Err(io::Error::last_os_error());
            }
            if (stat.st_size as u64) < len as u64 {
                return Err(io::Error::from(io::ErrorKind::InvalidData));
            }
            let base = libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            );
            if base == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(base.cast())
        }
    }

    /// # Safety
    /// `base` and `len` are of a mapping `map` made, and nothing uses it any more.
    pub unsafe fn unmap(base: *mut u8, len: usize) {
        // SAFETY: as the caller says.
        unsafe { libc::munmap(base.cast(), len) };
    }
}

#[cfg(windows)]
mod os {
    use std::{
        io,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS,
            MapViewOfFile, PAGE_READWRITE, UnmapViewOfFile,
        },
    };

    pub type Handle = OwnedHandle;

    pub fn create(len: usize) -> io::Result<OwnedHandle> {
        // SAFETY: no name and no attributes are allowed, and the handle that comes back is ours
        // alone.
        unsafe {
            let section = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                (len as u64 >> 32) as u32,
                len as u32,
                std::ptr::null(),
            );
            if section.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(OwnedHandle::from_raw_handle(section))
        }
    }

    pub fn map(section: &OwnedHandle, len: usize) -> io::Result<*mut u8> {
        // SAFETY: a new view, placed by the system; it fails when the section is smaller than `len`.
        let view = unsafe {
            MapViewOfFile(
                section.as_raw_handle(),
                FILE_MAP_READ | FILE_MAP_WRITE,
                0,
                0,
                len,
            )
        };
        if view.Value.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(view.Value.cast())
    }

    /// # Safety
    /// `base` is of a view `map` made, and nothing uses it any more.
    pub unsafe fn unmap(base: *mut u8, _len: usize) {
        // SAFETY: as the caller says.
        unsafe { UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: base.cast() }) };
    }
}

pub(crate) use os::Handle;

/// A piece of such memory, mapped for as long as this lives.
///
/// The other process can write any byte of it at any time. So it is reached through a raw pointer
/// only, bytes are copied in and out, and what both sides wait on is read with atomics.
pub struct SharedMemory {
    base: *mut u8,
    len: usize,
    handle: Handle,
}

// SAFETY: a mapping belongs to the process and not to a thread, and what is done through the
// pointer is each user's to answer for.
unsafe impl Send for SharedMemory {}
// SAFETY: as above.
unsafe impl Sync for SharedMemory {}

impl SharedMemory {
    /// New memory, all zero.
    pub fn new(len: usize) -> io::Result<Self> {
        Self::from_handle(os::create(len)?, len)
    }

    /// Memory the other process made, of at least `len` bytes.
    pub(crate) fn from_handle(handle: Handle, len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::from(io::ErrorKind::InvalidData));
        }
        let base = os::map(&handle, len)?;
        Ok(Self { base, len, handle })
    }

    pub(crate) fn handle(&self) -> &Handle {
        &self.handle
    }

    /// The start: aligned to a page, and valid for `len` bytes while this lives.
    pub fn base(&self) -> *mut u8 {
        self.base
    }

    pub fn len(&self) -> usize {
        self.len
    }

    /// Never: there is no memory of no size.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // SAFETY: the mapping is ours, and whoever used the pointer borrowed this.
        unsafe { os::unmap(self.base, self.len) };
    }
}
