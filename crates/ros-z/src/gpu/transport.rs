use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read, Write},
    mem::offset_of,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd},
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
use parking_lot::Mutex;

use super::{BufferDescriptor, GpuBuffer, MAX_BUFFER_SIZE, fd};

mod worker;

const RETAINED_ALLOCATIONS: usize = 8;
const MAX_CONNECTIONS: usize = 8;
const TRANSPORT_TIMEOUT: Duration = Duration::from_millis(200);

fn endpoint_name(endpoint: &[u8; 16]) -> String {
    format!("ros-z-gpu-v3-{:032x}", u128::from_be_bytes(*endpoint))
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
        let mut allocations = self.allocations.lock();
        allocations.push_back((self.last_id, Arc::new(allocation)));
        if allocations.len() > RETAINED_ALLOCATIONS {
            let expired = allocations.pop_front();
            drop(allocations);
            drop(expired);
        }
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

/// Imports buffers on one CUDA stream, reusing up to eight publisher connections.
pub struct BufferImporter {
    stream: Arc<CudaStream>,
    transport: Transport,
}

impl BufferImporter {
    pub fn new(stream: Arc<CudaStream>) -> Self {
        Self {
            stream,
            transport: Transport::default(),
        }
    }

    pub fn stream(&self) -> &Arc<CudaStream> {
        &self.stream
    }

    /// Returns `None` for expired frames or a disconnected or interrupted exchange.
    /// A failed connection to an absent publisher returns [`PublisherNotFound`].
    pub fn import(&mut self, descriptor: &BufferDescriptor) -> Result<Option<GpuBuffer>> {
        let Some(allocation) = self.transport.acquire(descriptor)? else {
            return Ok(None);
        };
        GpuBuffer::import(
            self.stream.clone(),
            allocation.fd,
            allocation.size,
            allocation.mapped_size,
        )
        .inspect_err(|_| {
            self.transport.connections.pop_front();
        })
        .map(Some)
    }
}

struct Transport {
    connections: VecDeque<([u8; 16], UnixStream)>,
}

impl Default for Transport {
    fn default() -> Self {
        Self {
            connections: VecDeque::with_capacity(MAX_CONNECTIONS),
        }
    }
}

impl Transport {
    fn acquire(&mut self, descriptor: &BufferDescriptor) -> Result<Option<Allocation>> {
        let size = usize::try_from(descriptor.size)?;
        ensure!(
            (1..=MAX_BUFFER_SIZE).contains(&size),
            "invalid GPU image allocation size"
        );
        let endpoint = descriptor.endpoint;
        let cached = self
            .connections
            .iter()
            .position(|(key, _)| *key == endpoint)
            .and_then(|index| self.connections.remove(index));
        let connection = match cached {
            Some((_, connection)) => Ok(connection),
            None => connect(&endpoint_name(&endpoint)),
        };
        let result = connection.and_then(|mut connection| {
            let allocation = request(&mut connection, descriptor.allocation, size)?;
            if self.connections.len() == MAX_CONNECTIONS {
                self.connections.pop_back();
            }
            self.connections.push_front((endpoint, connection));
            Ok(allocation)
        });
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
    // The leading zero selects the abstract namespace; the length excludes padding.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    ensure!(
        endpoint.len() < address.sun_path.len(),
        "GPU endpoint too long"
    );
    for (slot, byte) in address.sun_path[1..].iter_mut().zip(endpoint.bytes()) {
        *slot = byte as _;
    }
    let length = offset_of!(libc::sockaddr_un, sun_path) + 1 + endpoint.len();
    let raw = unsafe {
        libc::socket(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC | libc::SOCK_NONBLOCK,
            0,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: socket returned a new descriptor, and length fits the initialized address.
    let stream = unsafe { UnixStream::from_raw_fd(raw) };
    if unsafe { libc::connect(raw, (&raw const address).cast(), length as _) } < 0 {
        let error = io::Error::last_os_error();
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
    let received = unsafe {
        libc::recv(
            connection.as_raw_fd(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            libc::MSG_WAITALL,
        )
    };
    if received < 0 {
        return Err(io::Error::last_os_error().into());
    }
    if received == 0 {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    ensure!(received == bytes.len() as isize, "incomplete GPU metadata");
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
        let mut transport = Transport::default();
        let mut descriptor = exporter.register(allocation()?)?;
        let received = transport
            .acquire(&descriptor)?
            .ok_or_else(|| eyre!("missing FD"))?;
        assert_eq!((received.size, received.mapped_size), (4095, 4096));
        for size in [4094, 4096] {
            descriptor.size = size;
            assert!(
                matches!(transport.acquire(&descriptor), Err(error) if error.to_string() == "GPU descriptor size mismatch")
            );
        }
        for size in [0, MAX_BUFFER_SIZE as u64 + 1] {
            descriptor.size = size;
            assert!(
                matches!(transport.acquire(&descriptor), Err(error) if error.to_string() == "invalid GPU image allocation size")
            );
        }
        Ok(())
    }

    #[test]
    fn disconnect_and_malformed_replies_force_reconnect() -> Result<()> {
        let mut exporter = BufferExporter::new()?;
        let descriptor = exporter.register(allocation()?)?;
        for capacity_bytes in [None, Some(0), Some(4), Some(8)] {
            let mut transport = Transport::default();
            let (client, mut server) = UnixStream::pair()?;
            client.set_read_timeout(Some(TRANSPORT_TIMEOUT))?;
            transport
                .connections
                .push_front((descriptor.endpoint, client));
            if let Some(count) = capacity_bytes {
                fd::send(&server, Some(&allocation()?.fd))?;
                server.write_all(&1_u64.to_le_bytes()[..count])?;
            }
            server.shutdown(std::net::Shutdown::Write)?;
            let result = transport.acquire(&descriptor);
            if matches!(capacity_bytes, Some(4 | 8)) {
                assert!(result.is_err());
            } else {
                assert!(result?.is_none());
            }
            assert!(transport.acquire(&descriptor)?.is_some());
        }
        Ok(())
    }

    #[test]
    fn reuses_connection_after_missing_id() -> Result<()> {
        let (client, mut server) = UnixStream::pair()?;
        client.set_read_timeout(Some(TRANSPORT_TIMEOUT))?;
        server.set_read_timeout(Some(TRANSPORT_TIMEOUT))?;
        let mut transport = Transport::default();
        transport.connections.push_front(([0; 16], client));
        for allocation in [1_u64, 2] {
            fd::send(&server, None)?;
            let descriptor = BufferDescriptor {
                endpoint: [0; 16],
                allocation,
                size: 4095,
            };
            assert!(transport.acquire(&descriptor)?.is_none());
            let mut request = [0; 16];
            server.read_exact(&mut request)?;
            assert_eq!(request[..8], allocation.to_le_bytes());
            assert_eq!(request[8..], descriptor.size.to_le_bytes());
        }
        Ok(())
    }

    #[test]
    fn distinguishes_eviction_disconnect_and_missing_publisher() -> Result<()> {
        let mut exporter = BufferExporter::new()?;
        let mut transport = Transport::default();
        let first = exporter.register(allocation()?)?;
        for _ in 1..RETAINED_ALLOCATIONS {
            exporter.register(allocation()?)?;
        }
        assert!(transport.acquire(&first)?.is_some());
        let last = exporter.register(allocation()?)?;
        assert_eq!(
            last.allocation,
            first.allocation + RETAINED_ALLOCATIONS as u64
        );
        assert!(transport.acquire(&first)?.is_none());
        assert!(transport.acquire(&last)?.is_some());
        drop(exporter);
        assert!(transport.acquire(&last)?.is_none());
        assert!(matches!(transport.acquire(&last), Err(error) if error.is::<PublisherNotFound>()));
        Ok(())
    }

    #[test]
    fn switches_publishers_even_for_equal_ids() -> Result<()> {
        use std::os::unix::fs::MetadataExt;

        fn socket_inode(transport: &Transport) -> Result<u64> {
            let socket = transport.connections[0].1.try_clone()?;
            Ok(File::from(OwnedFd::from(socket)).metadata()?.ino())
        }

        let mut first = BufferExporter::new()?;
        let mut second = BufferExporter::new()?;
        let a = first.register(allocation()?)?;
        let b = second.register(Allocation {
            size: 42,
            ..allocation()?
        })?;
        let mut transport = Transport::default();
        assert!(transport.acquire(&a)?.is_some());
        let original = socket_inode(&transport)?;
        assert!(
            transport
                .acquire(&BufferDescriptor { size: 0, ..a })
                .is_err()
        );
        assert_eq!(socket_inode(&transport)?, original);
        assert!(transport.acquire(&b)?.is_some());
        assert!(transport.acquire(&a)?.is_some());
        assert_eq!(socket_inode(&transport)?, original);

        drop(second);
        assert!(transport.acquire(&b)?.is_none());
        assert!(transport.acquire(&a)?.is_some());
        assert_eq!(socket_inode(&transport)?, original);
        Ok(())
    }

    #[test]
    fn evicts_least_recently_used_publisher() -> Result<()> {
        let mut transport = Transport::default();
        let mut exporter = BufferExporter::new()?;
        let descriptor = exporter.register(allocation()?)?;
        assert!(transport.acquire(&descriptor)?.is_some());
        for id in 1..MAX_CONNECTIONS {
            transport
                .connections
                .push_front(([id as u8; 16], UnixStream::pair()?.0));
        }
        assert!(transport.acquire(&descriptor)?.is_some());
        let mut another = BufferExporter::new()?;
        assert!(
            transport
                .acquire(&another.register(allocation()?)?)?
                .is_some()
        );
        assert_eq!(transport.connections.len(), MAX_CONNECTIONS);
        assert_eq!(transport.connections[1].0, descriptor.endpoint);
        assert!(!transport.connections.iter().any(|(key, _)| *key == [1; 16]));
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
