use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};

use color_eyre::eyre::{Result, ensure, eyre};
use cudarc::driver::{CudaStream, sys};
use nix::sys::socket::{self, AddressFamily, MsgFlags, SockFlag, SockType, UnixAddr};
use parking_lot::Mutex;

use super::{BufferDescriptor, GpuBuffer, MAX_BUFFER_SIZE, fd};

mod worker;

const RETAINED_ALLOCATIONS: usize = 8;
const TRANSPORT_TIMEOUT: Duration = Duration::from_millis(200);

fn endpoint_name(endpoint: &[u8; 16]) -> String {
    format!("ros-z-gpu-{:032x}", u128::from_be_bytes(*endpoint))
}

struct Allocation {
    size: usize,
    mapped_size: usize,
    // The CUDA shareable handle retains the physical allocation independently
    // of the producer's virtual mapping.
    fd: OwnedFd,
}

type Allocations = Arc<Mutex<VecDeque<(u64, Arc<Allocation>)>>>;

/// Retains a bounded window for late subscribers. Every frame has a distinct
/// allocation, so imported buffers are never overwritten by a later frame.
pub struct BufferExporter {
    endpoint: [u8; 16],
    last_id: u64,
    allocations: Allocations,
    stop: Arc<AtomicBool>,
    stopped: Receiver<()>,
}

impl BufferExporter {
    pub fn new() -> Result<Self> {
        let mut endpoint = [0; 16];
        File::open("/dev/urandom")?.read_exact(&mut endpoint)?;
        let listener =
            UnixListener::bind_addr(&SocketAddr::from_abstract_name(endpoint_name(&endpoint))?)?;
        listener.set_nonblocking(true)?;
        let allocations = Allocations::default();
        let stop = Arc::new(AtomicBool::new(false));
        let worker_allocations = allocations.clone();
        let worker_stop = stop.clone();
        let (done, stopped) = mpsc::channel();
        std::thread::Builder::new()
            .name("ros-z-gpu".into())
            .spawn(move || {
                worker::run(listener, worker_allocations, worker_stop);
                let _ = done.send(());
            })?;
        Ok(Self {
            endpoint,
            last_id: 0,
            allocations,
            stop,
            stopped,
        })
    }

    pub fn allocate(
        &mut self,
        stream: Arc<CudaStream>,
        size: usize,
    ) -> Result<WritableGpuBuffer<'_>> {
        Ok(WritableGpuBuffer {
            exporter: self,
            buffer: GpuBuffer::allocate(stream, size)?,
        })
    }

    fn register(&mut self, allocation: Allocation) -> Result<BufferDescriptor> {
        ensure!(
            matches!(self.stopped.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "GPU descriptor worker stopped"
        );
        self.last_id = self
            .last_id
            .checked_add(1)
            .ok_or_else(|| eyre!("GPU allocation identifier exhausted"))?;
        let descriptor = BufferDescriptor {
            endpoint: self.endpoint,
            allocation: self.last_id,
            size: allocation.size as u64,
        };
        let mut expired = [const { None }; RETAINED_ALLOCATIONS];
        let mut allocations = self.allocations.lock();
        allocations.push_back((self.last_id, Arc::new(allocation)));
        let mut mapped_bytes: usize = allocations.iter().map(|(_, item)| item.mapped_size).sum();
        for slot in &mut expired {
            if allocations.len() <= RETAINED_ALLOCATIONS && mapped_bytes <= MAX_BUFFER_SIZE {
                break;
            }
            mapped_bytes -= allocations[0].1.mapped_size;
            *slot = allocations.pop_front();
        }
        drop(allocations);
        drop(expired);
        Ok(descriptor)
    }
}

impl Drop for BufferExporter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Err(error) = self.stopped.recv_timeout(Duration::from_secs(1)) {
            tracing::error!(%error, "GPU descriptor worker shutdown failed");
        }
    }
}

/// An unpublished allocation. Dropping it discards the frame.
pub struct WritableGpuBuffer<'a> {
    exporter: &'a mut BufferExporter,
    buffer: GpuBuffer,
}

impl WritableGpuBuffer<'_> {
    /// # Safety
    /// Bind the allocation context and enqueue accesses only within the requested
    /// byte range on the exact stream passed to `allocate`. Exclude concurrent
    /// CUDA graph capture on that stream through `finish` or drop. Never capture
    /// the pointer or reuse it after `finish` or drop, including on failure.
    pub unsafe fn device_ptr(&mut self) -> sys::CUdeviceptr {
        unsafe { self.buffer.writable_ptr() }
    }

    /// Complete producer work before making this frame available to subscribers.
    pub fn finish(mut self) -> Result<(Arc<GpuBuffer>, BufferDescriptor)> {
        self.buffer.finish()?;
        let buffer = Arc::new(self.buffer);
        let descriptor = self.exporter.register(Allocation {
            size: buffer.size(),
            mapped_size: buffer.mapped_size(),
            fd: buffer.export_fd()?,
        })?;
        Ok((buffer, descriptor))
    }
}

/// No local publisher is listening at the descriptor's endpoint.
#[derive(Debug, thiserror::Error)]
#[error("GPU publisher not found")]
pub struct PublisherNotFound;

/// Imports buffers on one CUDA stream, opening a connection per acquisition.
pub struct BufferImporter {
    stream: Arc<CudaStream>,
}

impl BufferImporter {
    pub fn new(stream: Arc<CudaStream>) -> Self {
        Self { stream }
    }

    pub fn stream(&self) -> &Arc<CudaStream> {
        &self.stream
    }

    /// Returns `None` for expired frames or a disconnected or interrupted exchange.
    /// A failed connection to an absent publisher returns [`PublisherNotFound`].
    pub fn import(&self, descriptor: &BufferDescriptor) -> Result<Option<GpuBuffer>> {
        let Some(allocation) = acquire(descriptor)? else {
            return Ok(None);
        };
        GpuBuffer::import(
            self.stream.clone(),
            allocation.fd,
            allocation.size,
            allocation.mapped_size,
        )
        .map(Some)
    }
}

fn acquire(descriptor: &BufferDescriptor) -> Result<Option<Allocation>> {
    let size = usize::try_from(descriptor.size)?;
    ensure!(
        (1..=MAX_BUFFER_SIZE).contains(&size),
        "invalid GPU image allocation size"
    );
    let result = connect(&endpoint_name(&descriptor.endpoint))
        .and_then(|mut connection| request(&mut connection, descriptor.allocation, size));
    match result {
        Err(error)
            if error.downcast_ref::<io::Error>().is_some_and(|error| {
                matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::UnexpectedEof
                )
            }) =>
        {
            Ok(None)
        }
        result => result,
    }
}

fn request(connection: &mut UnixStream, id: u64, size: usize) -> Result<Option<Allocation>> {
    let mut request = [0; 16];
    request[..8].copy_from_slice(&id.to_le_bytes());
    request[8..].copy_from_slice(&(size as u64).to_le_bytes());
    // write_all would silently retry an interrupted exchange.
    ensure!(
        connection.write(&request)? == request.len(),
        "incomplete GPU request"
    );
    let Some(fd) = fd::receive(connection)? else {
        return Ok(None);
    };
    let mapped_size = usize::try_from(receive_capacity(connection)?)?;
    ensure!(
        (size..=MAX_BUFFER_SIZE).contains(&mapped_size),
        "invalid GPU mapping size"
    );
    Ok(Some(Allocation {
        size,
        mapped_size,
        fd,
    }))
}

// Linux AF_UNIX reports EAGAIN immediately on a full backlog with SOCK_NONBLOCK.
fn connect(endpoint: &str) -> Result<UnixStream> {
    let address = UnixAddr::new_abstract(endpoint.as_bytes())?;
    let stream = UnixStream::from(socket::socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::SOCK_CLOEXEC | SockFlag::SOCK_NONBLOCK,
        None,
    )?);
    if let Err(error) = socket::connect(stream.as_raw_fd(), &address) {
        let error = io::Error::from(error);
        return match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                Err(PublisherNotFound.into())
            }
            _ => Err(error.into()),
        };
    }
    stream.set_nonblocking(false)?;
    fd::check_peer(&stream)?;
    stream.set_read_timeout(Some(TRANSPORT_TIMEOUT))?;
    stream.set_write_timeout(Some(TRANSPORT_TIMEOUT))?;
    Ok(stream)
}

fn receive_capacity(connection: &UnixStream) -> Result<u64> {
    // One timed receive prevents a slow peer from restarting the timeout per byte.
    let mut bytes = [0; 8];
    let received = socket::recv(connection.as_raw_fd(), &mut bytes, MsgFlags::MSG_WAITALL)
        .map_err(io::Error::from)?;
    if received == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    ensure!(received == bytes.len(), "incomplete GPU metadata");
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allocation() -> Result<Allocation> {
        Ok(Allocation {
            size: 4095,
            mapped_size: 4096,
            fd: File::open("/dev/zero")?.into(),
        })
    }

    #[test]
    fn checks_logical_size_before_sending_fd_and_capacity() -> Result<()> {
        let mut exporter = BufferExporter::new()?;
        let mut descriptor = exporter.register(allocation()?)?;
        let received = acquire(&descriptor)?.ok_or_else(|| eyre!("missing FD"))?;
        assert_eq!((received.size, received.mapped_size), (4095, 4096));
        for size in [4094, 4096] {
            descriptor.size = size;
            assert!(
                matches!(acquire(&descriptor), Err(error) if error.to_string() == "GPU descriptor size mismatch")
            );
        }
        for size in [0, MAX_BUFFER_SIZE as u64 + 1] {
            descriptor.size = size;
            assert!(
                matches!(acquire(&descriptor), Err(error) if error.to_string() == "invalid GPU image allocation size")
            );
        }
        Ok(())
    }

    #[test]
    fn disconnect_and_malformed_replies_do_not_affect_next_request() -> Result<()> {
        use nix::poll::{PollFd, PollFlags, poll};
        use std::os::fd::AsFd;

        let endpoint = u128::from(std::process::id()).to_be_bytes();
        let listener =
            UnixListener::bind_addr(&SocketAddr::from_abstract_name(endpoint_name(&endpoint))?)?;
        listener.set_nonblocking(true)?;
        let descriptor = BufferDescriptor {
            endpoint,
            allocation: 1,
            size: 4095,
        };
        enum Reply<'a> {
            Disconnect,
            Capacity(&'a [u8]),
            Stall,
        }
        let exchange = |reply: Reply| -> Result<Option<Allocation>> {
            let descriptor = descriptor.clone();
            let client = std::thread::spawn(move || acquire(&descriptor));
            let mut sockets = [PollFd::new(listener.as_fd(), PollFlags::POLLIN)];
            ensure!(poll(&mut sockets, 1000_u16)? == 1, "no GPU request");
            let (mut server, _) = listener.accept()?;
            server.set_read_timeout(Some(Duration::from_secs(1)))?;
            server
                .read_exact(&mut [0; 16])
                .map_err(|e| eyre!("mock request failed: {e}"))?;
            match reply {
                Reply::Disconnect => {}
                Reply::Capacity(bytes) => {
                    fd::send(&server, Some(&allocation()?.fd))?;
                    server.write_all(bytes)?;
                }
                Reply::Stall => assert!(matches!(server.read(&mut [0]), Ok(0))),
            }
            drop(server);
            client.join().map_err(|_| eyre!("GPU client panicked"))?
        };

        assert!(exchange(Reply::Disconnect)?.is_none());
        assert!(exchange(Reply::Capacity(&[]))?.is_none());
        assert!(
            matches!(exchange(Reply::Capacity(&[0; 4])), Err(e) if e.to_string() == "incomplete GPU metadata")
        );
        assert!(
            matches!(exchange(Reply::Capacity(&[0; 8])), Err(e) if e.to_string() == "invalid GPU mapping size")
        );
        assert!(
            matches!(exchange(Reply::Stall), Err(e) if e.downcast_ref::<io::Error>()
            .is_some_and(|e| matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)))
        );
        assert!(exchange(Reply::Capacity(&4096_u64.to_le_bytes()))?.is_some());
        Ok(())
    }

    #[test]
    fn sends_id_and_logical_size_for_missing_id() -> Result<()> {
        let (mut client, mut server) = UnixStream::pair()?;
        client.set_read_timeout(Some(TRANSPORT_TIMEOUT))?;
        server.set_read_timeout(Some(TRANSPORT_TIMEOUT))?;
        fd::send(&server, None)?;
        let allocation = 2_u64;
        assert!(request(&mut client, allocation, 4095)?.is_none());
        let mut request = [0; 16];
        server.read_exact(&mut request)?;
        assert_eq!(request[..8], allocation.to_le_bytes());
        assert_eq!(request[8..], 4095_u64.to_le_bytes());
        Ok(())
    }

    #[test]
    fn distinguishes_eviction_from_missing_publisher() -> Result<()> {
        let mut exporter = BufferExporter::new()?;
        let first = exporter.register(allocation()?)?;
        for _ in 1..RETAINED_ALLOCATIONS {
            exporter.register(allocation()?)?;
        }
        assert!(acquire(&first)?.is_some());
        let last = exporter.register(allocation()?)?;
        assert_eq!(
            last.allocation,
            first.allocation + RETAINED_ALLOCATIONS as u64
        );
        assert!(acquire(&first)?.is_none());
        let large = exporter.register(Allocation {
            mapped_size: MAX_BUFFER_SIZE - 4096,
            ..allocation()?
        })?;
        assert!(acquire(&last)?.is_some());
        let last = exporter.register(Allocation {
            mapped_size: MAX_BUFFER_SIZE,
            ..allocation()?
        })?;
        assert!(acquire(&large)?.is_none());
        assert!(acquire(&last)?.is_some());
        drop(exporter);
        assert!(matches!(acquire(&last), Err(error) if error.is::<PublisherNotFound>()));
        Ok(())
    }

    #[test]
    fn switches_publishers_even_for_equal_ids() -> Result<()> {
        let mut first = BufferExporter::new()?;
        let mut second = BufferExporter::new()?;
        let a = first.register(allocation()?)?;
        let b = second.register(Allocation {
            size: 42,
            ..allocation()?
        })?;
        assert!(acquire(&a)?.is_some());
        assert!(acquire(&BufferDescriptor { size: 0, ..a }).is_err());
        assert!(acquire(&b)?.is_some());
        assert!(acquire(&a)?.is_some());
        drop(second);
        assert!(matches!(acquire(&b), Err(error) if error.is::<PublisherNotFound>()));
        assert!(acquire(&a)?.is_some());
        Ok(())
    }

    #[test]
    fn closes_connection_after_one_request() -> Result<()> {
        let mut exporter = BufferExporter::new()?;
        let descriptor = exporter.register(allocation()?)?;
        let mut connection = connect(&endpoint_name(&descriptor.endpoint))?;
        assert!(request(&mut connection, descriptor.allocation, 4095)?.is_some());
        assert_eq!(connection.read(&mut [0])?, 0);
        Ok(())
    }

    #[test]
    fn registration_rejects_id_wraparound_and_worker_exit() -> Result<()> {
        let mut exporter = BufferExporter::new()?;
        exporter.last_id = u64::MAX;
        assert!(exporter.register(allocation()?).is_err());
        exporter.last_id = 0;
        let (done, stopped) = mpsc::channel();
        let actual_worker = std::mem::replace(&mut exporter.stopped, stopped);
        done.send(())?;
        assert!(exporter.register(allocation()?).is_err());
        drop(done);
        assert!(exporter.register(allocation()?).is_err());
        exporter.stopped = actual_worker;
        assert!(exporter.allocations.lock().is_empty());
        Ok(())
    }
}
