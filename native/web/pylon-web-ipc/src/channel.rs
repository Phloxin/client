//! The control channel: messages in order, each a JSON value with bytes beside it and, from the
//! client, sometimes shared memory. A socket pair on Linux, two anonymous pipes on Windows; neither
//! has a name.
//!
//! The channel's end is the other process's end: whoever reads nothing more knows the other is gone,
//! however that came about.
//!
//! A message on the wire: its length after this head (`u32`), how much of that is JSON (`u32`), the
//! size of the memory beside it or 0 (`u64`), that memory's handle in the receiving process
//! (`u64`, Windows; on Linux it travels as a descriptor), then the JSON, then the bytes. All little
//! endian.

use std::io;

use serde::{Serialize, de::DeserializeOwned};

use crate::{memory::SharedMemory, messages::MAX_MESSAGE};

const HEAD: usize = 24;
/// Up to this size a message goes out in one write.
const TOGETHER: usize = 64 * 1024;
/// The most memory the client hands over in one piece.
const MAX_MEMORY: u64 = 64 * 1024 * 1024;

fn invalid(why: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, why)
}

/// A message as it came.
pub struct Packet<T> {
    pub message: T,
    pub bytes: Vec<u8>,
    pub memory: Option<SharedMemory>,
}

/// The sending half.
pub struct Sender {
    out: os::Out,
}

/// The receiving half.
pub struct Receiver {
    from: os::In,
    takes_memory: bool,
}

impl Sender {
    /// Sends one message, waiting until all of it is written. An error is the end of the channel,
    /// except `InvalidInput` for a message over the limit, of which nothing went out.
    pub fn send<T: Serialize>(
        &mut self,
        message: &T,
        bytes: &[u8],
        memory: Option<&SharedMemory>,
    ) -> io::Result<()> {
        let json = serde_json::to_vec(message)?;
        let len = json.len() + bytes.len();
        if len > MAX_MESSAGE {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let handle = match memory {
            Some(memory) => self.out.lend(memory)?,
            None => 0,
        };
        let mut start = Vec::with_capacity(HEAD + json.len() + bytes.len().min(TOGETHER));
        start.extend_from_slice(&(len as u32).to_le_bytes());
        start.extend_from_slice(&(json.len() as u32).to_le_bytes());
        start.extend_from_slice(&memory.map_or(0, |m| m.len() as u64).to_le_bytes());
        start.extend_from_slice(&handle.to_le_bytes());
        start.extend_from_slice(&json);
        if bytes.len() <= TOGETHER {
            start.extend_from_slice(bytes);
            self.out.write(&start, memory)
        } else {
            self.out.write(&start, memory)?;
            self.out.write(bytes, None)
        }
    }
}

impl Receiver {
    /// Waits for the next message. None once the other side has closed the channel between two
    /// messages. After an error nothing more can be read.
    pub fn receive<T: DeserializeOwned>(&mut self) -> io::Result<Option<Packet<T>>> {
        let mut head = [0; HEAD];
        if !self.from.read(&mut head)? {
            return Ok(None);
        }
        let word = |at: usize| u32::from_le_bytes(head[at..at + 4].try_into().expect("4 bytes"));
        let long = |at: usize| u64::from_le_bytes(head[at..at + 8].try_into().expect("8 bytes"));
        let (len, json_len) = (word(0) as usize, word(4) as usize);
        let (memory_len, handle) = (long(8), long(16));
        if len > MAX_MESSAGE || json_len > len {
            return Err(invalid("a message's size is wrong"));
        }
        if memory_len > MAX_MEMORY || (memory_len > 0 && !self.takes_memory) {
            return Err(invalid("memory where none is taken"));
        }
        let mut json = vec![0; len];
        if !self.from.read(&mut json)? {
            return Err(io::Error::from(io::ErrorKind::UnexpectedEof));
        }
        let memory = if memory_len > 0 {
            Some(SharedMemory::from_handle(
                self.from.lent(handle)?,
                memory_len as usize,
            )?)
        } else {
            None
        };
        self.from.nothing_left_over()?;
        let bytes = json.split_off(json_len);
        Ok(Some(Packet {
            message: serde_json::from_slice(&json)?,
            bytes,
            memory,
        }))
    }
}

/// A new channel: this process's end, and the one the helper is to be started with.
pub fn pair() -> io::Result<(HostEnd, ChildEnd)> {
    os::pair()
}

pub use os::{ChildEnd, HostEnd};

#[cfg(target_os = "linux")]
mod os {
    use std::{
        collections::VecDeque,
        io,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
            unix::net::UnixStream,
        },
        sync::Arc,
    };

    use super::{Receiver, Sender, invalid};
    use crate::memory::{Handle, SharedMemory};

    pub struct HostEnd(UnixStream);

    pub struct ChildEnd(UnixStream);

    pub(super) fn pair() -> io::Result<(HostEnd, ChildEnd)> {
        let (ours, theirs) = UnixStream::pair()?;
        Ok((HostEnd(ours), ChildEnd(theirs)))
    }

    impl HostEnd {
        /// The two halves. The client takes no memory from the helper.
        pub fn connect(self) -> (Sender, Receiver) {
            halves(self.0, false)
        }
    }

    impl ChildEnd {
        /// The descriptor the helper is to inherit.
        pub fn descriptor(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        /// How the helper is told of it on its command line.
        pub fn argument(&self) -> String {
            self.descriptor().to_string()
        }

        /// In the helper: the end that `argument` names.
        ///
        /// # Safety
        /// The descriptor is the one this process was started with for this purpose, and nothing
        /// else uses it.
        pub unsafe fn inherited(argument: &str) -> io::Result<Self> {
            let fd: RawFd = argument.parse().map_err(|_| invalid("not a descriptor"))?;
            // SAFETY: a plain call, which fails for a descriptor that is not open.
            if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 {
                return Err(io::Error::last_os_error());
            }
            // SAFETY: it is open, and as the caller says, ours alone.
            Ok(Self(UnixStream::from(unsafe { OwnedFd::from_raw_fd(fd) })))
        }

        pub fn connect(self) -> (Sender, Receiver) {
            halves(self.0, true)
        }
    }

    fn halves(stream: UnixStream, takes_memory: bool) -> (Sender, Receiver) {
        let stream = Arc::new(stream);
        let from = In {
            stream: Arc::clone(&stream),
            lent: VecDeque::new(),
        };
        (
            Sender {
                out: Out { stream },
            },
            Receiver { from, takes_memory },
        )
    }

    pub(super) struct Out {
        stream: Arc<UnixStream>,
    }

    impl Drop for Out {
        /// The other side reads to the end though our receiving half may still be open.
        fn drop(&mut self) {
            let _ = self.stream.shutdown(std::net::Shutdown::Write);
        }
    }

    /// Room for the control message of one descriptor, aligned as its header has to be.
    type ControlSpace = [u64; 4];

    impl Out {
        pub fn lend(&self, _memory: &SharedMemory) -> io::Result<u64> {
            Ok(0)
        }

        /// Writes it all, with the memory's descriptor on the first byte.
        pub fn write(&mut self, mut data: &[u8], memory: Option<&SharedMemory>) -> io::Result<()> {
            let mut descriptor = memory.map(|memory| memory.handle().as_raw_fd());
            while !data.is_empty() {
                let mut part = libc::iovec {
                    iov_base: data.as_ptr().cast_mut().cast(),
                    iov_len: data.len(),
                };
                let mut space: ControlSpace = [0; 4];
                // SAFETY: every pointer in `message` is to something that outlives the call: `part`
                // to `data`, which is only read, and the control part to `space`, which the assert
                // shows is large enough for the one descriptor `CMSG_FIRSTHDR` and `CMSG_DATA`
                // write into.
                let sent = unsafe {
                    let mut message: libc::msghdr = std::mem::zeroed();
                    message.msg_iov = &mut part;
                    message.msg_iovlen = 1;
                    if let Some(descriptor) = descriptor {
                        let size = size_of::<RawFd>() as u32;
                        assert!(libc::CMSG_SPACE(size) as usize <= size_of::<ControlSpace>());
                        message.msg_control = space.as_mut_ptr().cast();
                        message.msg_controllen = libc::CMSG_SPACE(size) as _;
                        let head = libc::CMSG_FIRSTHDR(&message);
                        (*head).cmsg_level = libc::SOL_SOCKET;
                        (*head).cmsg_type = libc::SCM_RIGHTS;
                        (*head).cmsg_len = libc::CMSG_LEN(size) as _;
                        std::ptr::write_unaligned(libc::CMSG_DATA(head).cast(), descriptor);
                    }
                    libc::sendmsg(self.stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL)
                };
                if sent < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(error);
                }
                descriptor = None;
                data = &data[sent as usize..];
            }
            Ok(())
        }
    }

    pub(super) struct In {
        stream: Arc<UnixStream>,
        /// Descriptors that came and have not been asked for yet.
        lent: VecDeque<OwnedFd>,
    }

    impl In {
        /// Fills `out`. False when the channel ended before the first byte.
        pub fn read(&mut self, out: &mut [u8]) -> io::Result<bool> {
            let mut at = 0;
            while at < out.len() {
                let rest = &mut out[at..];
                let mut part = libc::iovec {
                    iov_base: rest.as_mut_ptr().cast(),
                    iov_len: rest.len(),
                };
                let mut space: ControlSpace = [0; 4];
                // SAFETY: as in `write`: every pointer outlives the call, and the lengths are those
                // of what they point to. The control headers walked are the ones the kernel wrote
                // into `space`, and each descriptor in them is new and ours alone.
                let got = unsafe {
                    let mut message: libc::msghdr = std::mem::zeroed();
                    message.msg_iov = &mut part;
                    message.msg_iovlen = 1;
                    message.msg_control = space.as_mut_ptr().cast();
                    message.msg_controllen = size_of::<ControlSpace>() as _;
                    let fd = self.stream.as_raw_fd();
                    let got = libc::recvmsg(fd, &mut message, libc::MSG_CMSG_CLOEXEC);
                    if got >= 0 {
                        let mut head = libc::CMSG_FIRSTHDR(&message);
                        while !head.is_null() {
                            if (*head).cmsg_level == libc::SOL_SOCKET
                                && (*head).cmsg_type == libc::SCM_RIGHTS
                            {
                                let size = (*head).cmsg_len - libc::CMSG_LEN(0) as usize;
                                for i in 0..size / size_of::<RawFd>() {
                                    let at = libc::CMSG_DATA(head).cast::<RawFd>().add(i);
                                    let fd = std::ptr::read_unaligned(at);
                                    self.lent.push_back(OwnedFd::from_raw_fd(fd));
                                }
                            }
                            head = libc::CMSG_NXTHDR(&message, head);
                        }
                    }
                    got
                };
                match got {
                    0 if at == 0 => return Ok(false),
                    0 => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                    got if got > 0 => at += got as usize,
                    _ => {
                        let error = io::Error::last_os_error();
                        if error.kind() != io::ErrorKind::Interrupted {
                            return Err(error);
                        }
                    }
                }
            }
            Ok(true)
        }

        pub fn lent(&mut self, _handle: u64) -> io::Result<Handle> {
            let lent = self.lent.pop_front();
            lent.ok_or_else(|| invalid("memory was named and did not come"))
        }

        /// A descriptor nobody named is not kept.
        pub fn nothing_left_over(&mut self) -> io::Result<()> {
            if self.lent.is_empty() {
                return Ok(());
            }
            self.lent.clear();
            Err(invalid("a descriptor that was not named"))
        }
    }
}

#[cfg(windows)]
mod os {
    use std::{
        io::{self, BufReader, PipeReader, PipeWriter, Read, Write},
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle},
    };

    use windows_sys::Win32::{
        Foundation::{DUPLICATE_SAME_ACCESS, DuplicateHandle},
        System::Threading::GetCurrentProcess,
    };

    use super::{Receiver, Sender, invalid};
    use crate::memory::{Handle, SharedMemory};

    pub struct HostEnd {
        from: PipeReader,
        out: PipeWriter,
    }

    pub struct ChildEnd {
        from: OwnedHandle,
        out: OwnedHandle,
    }

    pub(super) fn pair() -> io::Result<(HostEnd, ChildEnd)> {
        let (from_child, child_out) = io::pipe()?;
        let (child_from, to_child) = io::pipe()?;
        Ok((
            HostEnd {
                from: from_child,
                out: to_child,
            },
            ChildEnd {
                from: child_from.into(),
                out: child_out.into(),
            },
        ))
    }

    impl HostEnd {
        /// The two halves. Memory is lent to `helper`, a handle to the helper's process that allows
        /// it. The client takes none from the helper.
        pub fn connect(self, helper: OwnedHandle) -> (Sender, Receiver) {
            (
                Sender {
                    out: Out {
                        pipe: self.out,
                        helper: Some(helper),
                    },
                },
                Receiver {
                    from: In {
                        pipe: BufReader::new(self.from),
                    },
                    takes_memory: false,
                },
            )
        }
    }

    impl ChildEnd {
        /// The handles the helper is to inherit.
        pub fn handles(&self) -> [RawHandle; 2] {
            [self.from.as_raw_handle(), self.out.as_raw_handle()]
        }

        /// How the helper is told of them on its command line.
        pub fn argument(&self) -> String {
            let [from, out] = self.handles();
            format!("{}:{}", from as usize, out as usize)
        }

        /// In the helper: the end that `argument` names.
        ///
        /// # Safety
        /// The handles are the ones this process was started with for this purpose, and nothing else
        /// uses them.
        pub unsafe fn inherited(argument: &str) -> io::Result<Self> {
            use windows_sys::Win32::Foundation::{HANDLE_FLAG_INHERIT, SetHandleInformation};
            let mut handles = argument.split(':').map(|number| {
                let number: usize = number.parse().map_err(|_| invalid("not a handle"))?;
                let handle = number as RawHandle;
                // SAFETY: a plain call, which fails for a handle that is not open. No child of this
                // process is to inherit it.
                if unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: it is open, and as the caller says, ours alone.
                Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
            });
            match (handles.next(), handles.next(), handles.next()) {
                (Some(from), Some(out), None) => Ok(Self {
                    from: from?,
                    out: out?,
                }),
                _ => Err(invalid("not two handles")),
            }
        }

        pub fn connect(self) -> (Sender, Receiver) {
            (
                Sender {
                    out: Out {
                        pipe: self.out.into(),
                        helper: None,
                    },
                },
                Receiver {
                    from: In {
                        pipe: BufReader::new(PipeReader::from(self.from)),
                    },
                    takes_memory: true,
                },
            )
        }
    }

    pub(super) struct Out {
        pipe: PipeWriter,
        helper: Option<OwnedHandle>,
    }

    impl Out {
        /// Gives the other process a handle to the memory and says which it is there.
        pub fn lend(&self, memory: &SharedMemory) -> io::Result<u64> {
            let Some(helper) = &self.helper else {
                return Err(invalid("the helper lends no memory"));
            };
            let mut theirs = std::ptr::null_mut();
            // SAFETY: all three handles are open, and `theirs` is a valid place for the result.
            let given = unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    memory.handle().as_raw_handle(),
                    helper.as_raw_handle(),
                    &mut theirs,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            };
            if given == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(theirs as usize as u64)
        }

        pub fn write(&mut self, data: &[u8], _memory: Option<&SharedMemory>) -> io::Result<()> {
            self.pipe.write_all(data)
        }
    }

    pub(super) struct In {
        pipe: BufReader<PipeReader>,
    }

    impl In {
        /// Fills `out`. False when the channel ended before the first byte.
        pub fn read(&mut self, out: &mut [u8]) -> io::Result<bool> {
            let mut at = 0;
            while at < out.len() {
                match self.pipe.read(&mut out[at..]) {
                    Ok(0) if at == 0 => return Ok(false),
                    Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
                    Ok(got) => at += got,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(error) => return Err(error),
                }
            }
            Ok(true)
        }

        pub fn lent(&mut self, handle: u64) -> io::Result<Handle> {
            if handle == 0 {
                return Err(invalid("memory was named and did not come"));
            }
            // SAFETY: only the helper takes memory (`takes_memory`), and only from the client, which
            // made this handle for it just now (`lend`) and told nobody else.
            Ok(unsafe { OwnedHandle::from_raw_handle(handle as usize as RawHandle) })
        }

        pub fn nothing_left_over(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{SurfaceId, ToHelper, ToHost};

    /// Both ends in this process.
    fn both() -> ((Sender, Receiver), (Sender, Receiver)) {
        let (host, child) = pair().unwrap();
        #[cfg(windows)]
        let host = {
            use std::os::windows::io::{AsHandle, BorrowedHandle};
            // SAFETY: the pseudo handle of this process is always valid; it is only cloned.
            let me = unsafe {
                BorrowedHandle::borrow_raw(
                    windows_sys::Win32::System::Threading::GetCurrentProcess(),
                )
            };
            host.connect(me.as_handle().try_clone_to_owned().unwrap())
        };
        #[cfg(target_os = "linux")]
        let host = host.connect();
        (host, child.connect())
    }

    const POST: ToHelper = ToHelper::Post {
        surface: SurfaceId(7),
    };

    #[test]
    fn messages_of_every_size_arrive_whole_and_in_order_both_ways() {
        let ((mut to_child, mut from_child), (mut to_host, mut from_host)) = both();
        let sizes = [0, 1, 1000, TOGETHER, TOGETHER + 1, 5_000_000, 3];
        let filled = |size: usize| (0..size).map(|i| (i * 7 + size) as u8).collect::<Vec<_>>();
        let echo = std::thread::spawn(move || {
            while let Some(packet) = from_host.receive::<ToHelper>().unwrap() {
                assert_eq!(packet.message, POST);
                let surface = SurfaceId(7);
                let posted = ToHost::Posted { surface };
                to_host.send(&posted, &packet.bytes, None).unwrap();
            }
        });
        let sending = std::thread::spawn(move || {
            for size in sizes {
                to_child.send(&POST, &filled(size), None).unwrap();
            }
        });
        for size in sizes {
            let packet = from_child.receive::<ToHost>().unwrap().unwrap();
            assert!(packet.bytes == filled(size), "{size} bytes");
        }
        sending.join().unwrap();
        echo.join().unwrap();
        assert!(from_child.receive::<ToHost>().unwrap().is_none());
    }

    #[test]
    fn memory_lent_to_the_helper_is_the_same_memory() {
        let ((mut to_child, _from_child), (_to_host, mut from_host)) = both();
        let first = SharedMemory::new(10_000).unwrap();
        let second = SharedMemory::new(4096).unwrap();
        // SAFETY: inside the mappings, which nothing else uses yet.
        unsafe {
            first.base().add(9_999).write_volatile(41);
            second.base().write_volatile(42);
        }
        to_child.send(&POST, &[1], Some(&first)).unwrap();
        to_child.send(&POST, &[], None).unwrap();
        to_child.send(&POST, &[], Some(&second)).unwrap();
        let mut next = || from_host.receive::<ToHelper>().unwrap().unwrap().memory;
        let (first_there, none, second_there) = (next().unwrap(), next(), next().unwrap());
        assert!(none.is_none());
        assert_eq!((first_there.len(), second_there.len()), (10_000, 4096));
        // SAFETY: inside the mappings; both ends are on this thread.
        unsafe {
            assert_eq!(first_there.base().add(9_999).read_volatile(), 41);
            assert_eq!(second_there.base().read_volatile(), 42);
            first_there.base().write_volatile(43);
            assert_eq!(first.base().read_volatile(), 43);
        }
    }

    #[test]
    fn a_message_over_the_limit_is_refused_and_the_channel_stays_good() {
        let ((mut to_child, _from_child), (_to_host, mut from_host)) = both();
        let error = to_child
            .send(&POST, &vec![0; MAX_MESSAGE], None)
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        to_child.send(&POST, &[5], None).unwrap();
        let packet = from_host.receive::<ToHelper>().unwrap().unwrap();
        assert_eq!(packet.bytes, [5]);
    }

    /// What a helper that has been taken over could write.
    #[test]
    fn a_head_that_lies_is_an_error_and_not_an_allocation() {
        let head = |len: u32, json: u32, memory: u64| {
            let mut head = Vec::new();
            head.extend_from_slice(&len.to_le_bytes());
            head.extend_from_slice(&json.to_le_bytes());
            head.extend_from_slice(&memory.to_le_bytes());
            head.extend_from_slice(&0u64.to_le_bytes());
            head
        };
        for bad in [
            head(u32::MAX, 0, 0),
            head(2, 3, 0),
            head(2, 2, 4096),
            head(2, 2, u64::MAX),
        ] {
            let ((_to_child, mut from_child), (mut to_host, _from_host)) = both();
            to_host.out.write(&bad, None).unwrap();
            let error = from_child.receive::<ToHost>().err().unwrap();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        }
    }

    #[test]
    fn a_channel_cut_inside_a_message_is_an_error_and_between_two_the_end() {
        let ((_to_child, mut from_child), (mut to_host, from_host)) = both();
        to_host.out.write(&[1, 0, 0], None).unwrap();
        drop((to_host, from_host));
        let error = from_child.receive::<ToHost>().err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        let ((_to_child, mut from_child), child) = both();
        drop(child);
        assert!(from_child.receive::<ToHost>().unwrap().is_none());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_descriptor_the_client_did_not_ask_for_is_refused_and_not_kept() {
        let ((_to_child, mut from_child), (mut to_host, _from_host)) = both();
        let memory = SharedMemory::new(4096).unwrap();
        let mut plain = Vec::new();
        let json = br#""Ready""#;
        plain.extend_from_slice(&(json.len() as u32).to_le_bytes());
        plain.extend_from_slice(&(json.len() as u32).to_le_bytes());
        plain.extend_from_slice(&[0; 16]);
        plain.extend_from_slice(json);
        to_host.out.write(&plain, Some(&memory)).unwrap();
        let error = from_child.receive::<ToHost>().err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        from_child.from.nothing_left_over().unwrap();
    }
}
