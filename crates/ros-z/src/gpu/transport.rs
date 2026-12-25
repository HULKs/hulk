use std::{
    collections::{HashMap, hash_map::Entry},
    io::{self, Write},
    os::{
        fd::{AsRawFd, OwnedFd},
        linux::net::SocketAddrExt,
        unix::net::{SocketAddr, UnixListener, UnixStream},
    },
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver},
    },
    time::Duration,
};

use color_eyre::eyre::{Result, ensure};
use cudarc::driver::{CudaStream, sys};
use nix::sys::socket::{self, AddressFamily, MsgFlags, SockFlag, SockType, UnixAddr};
use parking_lot::Mutex;

use super::{BufferDescriptor, GpuBuffer, allocation::export_fd, fd};
use crate::EndpointGlobalId;

mod worker;

const TRANSPORT_TIMEOUT: Duration = Duration::from_millis(200);

fn endpoint_name(endpoint: &EndpointGlobalId) -> String {
    format!("ros-z-gpu-{endpoint}")
}

struct Allocation {
    size: usize,
    mapped_size: usize,
    // The CUDA shareable handle retains the physical allocation independently
    // of the producer's virtual mapping.
    fd: OwnedFd,
}

type Allocations = Arc<Mutex<HashMap<u64, Arc<Allocation>>>>;

/// Keeps one export available while its [`BufferExporter`] lives. Dropping this
/// guard deregisters it without waiting for in-flight acquisitions or consumers.
#[must_use]
pub struct ExportedGpuBuffer {
    descriptor: BufferDescriptor,
    allocations: Weak<Mutex<HashMap<u64, Arc<Allocation>>>>,
}

impl ExportedGpuBuffer {
    /// Copies the descriptor for publication. Keep the guard and exporter alive
    /// until subscribers have acquired the allocation.
    pub fn descriptor(&self) -> BufferDescriptor {
        self.descriptor
    }
}

impl Drop for ExportedGpuBuffer {
    fn drop(&mut self) {
        if let Some(allocations) = self.allocations.upgrade() {
            // Release the lock before closing the shareable handle.
            let _removed = allocations.lock().remove(&self.descriptor.allocation);
        }
    }
}

/// Serves each allocation while both its exported buffer and this exporter live.
pub struct BufferExporter {
    endpoint: EndpointGlobalId,
    allocations: Allocations,
    stop: Arc<AtomicBool>,
    stopped: Receiver<()>,
}

impl BufferExporter {
    /// Binds the publisher's endpoint and starts its worker. Fails if the socket
    /// cannot be set up (including an endpoint already in use) or the thread
    /// cannot start. Dropping the exporter waits up to one second for shutdown.
    pub fn new(endpoint: EndpointGlobalId) -> Result<Self> {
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
            allocations,
            stop,
            stopped,
        })
    }

    /// Registers `size` bytes starting at offset zero in a caller-owned CUDA
    /// allocation. Both `size` and `mapped_size` are byte counts.
    /// Returns an error for zero or oversized logical lengths, CUDA export
    /// failures, or a stopped worker. Does not synchronize producer work.
    ///
    /// Keep the returned guard and exporter alive through acquisition. A descriptor
    /// alone keeps nothing alive: `.export(…)?.descriptor()` drops the temporary
    /// guard at the end of the statement.
    ///
    /// The caller retains ownership of the handle and any mappings. On success
    /// the CUDA FD holds an independent reference, so the caller may release
    /// the original handle and unmap its own view immediately.
    ///
    /// # Safety
    /// - Make the allocation's CUDA context current on this thread. Keep `handle`
    ///   valid through the call. It must denote a single CUDA VMM allocation
    ///   created for POSIX FD export. `mapped_size` must be its exact full
    ///   capacity in bytes, including padding.
    /// - Initialize the entire capacity, including padding, and complete all
    ///   prior GPU work before calling. Only share with trusted same-UID peers:
    ///   the FD lets them remap the entire allocation writable.
    /// - Avoid spawning untrusted children during export. `FD_CLOEXEC` is set
    ///   non-atomically after CUDA creates the FD, so a concurrent fork/exec
    ///   can leak it to the child.
    /// - Prevent writes and reuse through every alias until all exports of this
    ///   allocation have been deregistered and all in-flight acquisitions and
    ///   consumers (including their GPU work) have finished. Each repeated
    ///   export counts independently. Neither publication completion nor an
    ///   import acknowledgement establishes that consumers are done.
    pub unsafe fn export(
        &self,
        handle: sys::CUmemGenericAllocationHandle,
        size: usize,
        mapped_size: usize,
    ) -> Result<ExportedGpuBuffer> {
        ensure!(size > 0 && size <= mapped_size, "invalid GPU buffer size");
        self.register(Allocation {
            size,
            mapped_size,
            fd: unsafe { export_fd(handle, mapped_size)? },
        })
    }

    fn register(&self, allocation: Allocation) -> Result<ExportedGpuBuffer> {
        ensure!(
            matches!(self.stopped.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "GPU descriptor worker stopped"
        );
        let size = allocation.size as u64;
        let allocation = Arc::new(allocation);
        let mut allocations = self.allocations.lock();
        // A recreated exporter can reuse the same endpoint.
        let id = loop {
            let id = rand::random::<u64>();
            if let Entry::Vacant(entry) = allocations.entry(id) {
                entry.insert(allocation);
                break id;
            }
        };
        Ok(ExportedGpuBuffer {
            descriptor: BufferDescriptor {
                endpoint: self.endpoint,
                allocation: id,
                size,
            },
            allocations: Arc::downgrade(&self.allocations),
        })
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

/// No local publisher is listening at the descriptor's endpoint.
#[derive(Debug, thiserror::Error)]
#[error("GPU publisher not found")]
pub struct PublisherNotFound;

/// Imports buffers on one CUDA stream, opening a connection per acquisition.
pub struct BufferImporter {
    stream: Arc<CudaStream>,
}

impl BufferImporter {
    /// Retains the stream for imported buffers. Per-thread default CUDA streams
    /// are unsupported. Connection and CUDA setup happen on each [`Self::import`].
    pub fn new(stream: Arc<CudaStream>) -> Self {
        Self { stream }
    }

    /// Returns the exact stream shared by this importer and its buffers.
    pub fn stream(&self) -> &Arc<CudaStream> {
        &self.stream
    }

    /// Acquires a buffer from a trusted same-UID publisher and maps it read-only
    /// in the stream's context. The returned buffer owns the mapping and can
    /// outlive the importer, export guard, and publisher. Read-only access is
    /// local to this mapping; peers with the FD can create writable mappings.
    ///
    /// The stream must be outside CUDA graph capture during import. Complete
    /// all asynchronous reads before dropping the buffer; drop does not wait.
    ///
    /// Blocks for the socket exchange (200 ms timeout per I/O operation) and
    /// CUDA import. Returns `None` for expired frames or a disconnected or
    /// interrupted exchange. An absent publisher yields [`PublisherNotFound`].
    /// Timeouts, invalid sizes or replies, other socket errors, and CUDA
    /// failures return errors.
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
    ensure!(size > 0, "invalid GPU buffer size");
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
    ensure!(mapped_size >= size, "invalid GPU mapping size");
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
fn test_endpoint() -> EndpointGlobalId {
    EndpointGlobalId::new(rand::random())
}

#[cfg(test)]
mod tests {
    use std::{fs::File, io::Read};

    use color_eyre::eyre::eyre;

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
        let exporter = BufferExporter::new(test_endpoint())?;
        let registration = exporter.register(allocation()?)?;
        let mut descriptor = registration.descriptor();
        let received = acquire(&descriptor)?.ok_or_else(|| eyre!("missing FD"))?;
        assert_eq!((received.size, received.mapped_size), (4095, 4096));
        for size in [4094, 4096] {
            descriptor.size = size;
            assert!(
                matches!(acquire(&descriptor), Err(error) if error.to_string() == "GPU descriptor size mismatch")
            );
        }
        descriptor.size = 0;
        assert!(
            matches!(acquire(&descriptor), Err(error) if error.to_string() == "invalid GPU buffer size")
        );
        Ok(())
    }

    #[test]
    fn disconnect_and_malformed_replies_do_not_affect_next_request() -> Result<()> {
        use nix::poll::{PollFd, PollFlags, poll};
        use std::os::fd::AsFd;

        let endpoint = test_endpoint();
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
    fn registrations_remain_available_until_dropped_or_exporter_stops() -> Result<()> {
        let endpoint = test_endpoint();
        let exporter = BufferExporter::new(endpoint)?;
        let first = exporter.register(allocation()?)?;
        let descriptor = first.descriptor;
        let others = (0..8)
            .map(|_| exporter.register(allocation()?))
            .collect::<Result<Vec<_>>>()?;
        let last = exporter.register(allocation()?)?;
        assert!(acquire(&descriptor)?.is_some());
        drop(first);
        assert!(acquire(&descriptor)?.is_none());
        for registration in &others {
            assert!(acquire(&registration.descriptor)?.is_some());
        }
        assert!(acquire(&last.descriptor)?.is_some());
        drop(exporter);
        assert!(last.allocations.upgrade().is_none());
        assert!(matches!(acquire(&last.descriptor), Err(error) if error.is::<PublisherNotFound>()));

        let replacement = BufferExporter::new(endpoint)?;
        let current = replacement.register(allocation()?)?;
        assert!(acquire(&descriptor)?.is_none());
        assert!(acquire(&last.descriptor)?.is_none());
        drop(last);
        assert!(acquire(&current.descriptor)?.is_some());
        Ok(())
    }

    #[test]
    fn switches_between_live_publishers() -> Result<()> {
        let first = BufferExporter::new(test_endpoint())?;
        let second = BufferExporter::new(test_endpoint())?;
        let first_registration = first.register(allocation()?)?;
        let second_registration = second.register(Allocation {
            size: 42,
            ..allocation()?
        })?;
        let a = first_registration.descriptor;
        let b = second_registration.descriptor;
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
        let exporter = BufferExporter::new(test_endpoint())?;
        let registration = exporter.register(allocation()?)?;
        let descriptor = registration.descriptor;
        let mut connection = connect(&endpoint_name(&descriptor.endpoint))?;
        assert!(request(&mut connection, descriptor.allocation, 4095)?.is_some());
        assert_eq!(connection.read(&mut [0])?, 0);
        Ok(())
    }

    #[test]
    fn registration_rejects_worker_exit() -> Result<()> {
        let mut exporter = BufferExporter::new(test_endpoint())?;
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
