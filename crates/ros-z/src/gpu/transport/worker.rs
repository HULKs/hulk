use std::{
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::net::{UnixListener, UnixStream},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use color_eyre::eyre::Result;

use super::{Allocations, TRANSPORT_TIMEOUT, fd};

const MAX_CLIENTS: usize = 64;

struct Client {
    connection: UnixStream,
    request: [u8; 16],
    filled: usize,
    deadline: Option<Instant>,
}

impl Client {
    fn new(connection: UnixStream) -> Result<Self> {
        connection.set_nonblocking(true)?;
        fd::check_peer(&connection)?;
        Ok(Self {
            connection,
            request: [0; 16],
            filled: 0,
            deadline: Some(Instant::now() + TRANSPORT_TIMEOUT),
        })
    }

    fn service(&mut self, allocations: &Allocations) -> Result<bool> {
        let count = match self.connection.read(&mut self.request[self.filled..]) {
            Ok(0) => return Ok(false),
            Ok(count) => count,
            Err(error) if transient(&error) => return Ok(true),
            Err(error) => return Err(error.into()),
        };
        self.filled += count;
        if self.filled < self.request.len() {
            self.deadline
                .get_or_insert_with(|| Instant::now() + TRANSPORT_TIMEOUT);
            return Ok(true);
        }

        let (id, size) = self.request.split_at(8);
        let allocation = allocations
            .lock()
            .iter()
            .find(|(key, _)| key.to_le_bytes() == id)
            .map(|(_, allocation)| allocation.clone());

        // Drop a backpressured connection: retrying a partial reply could duplicate the FD.
        match allocation {
            None => fd::send(&self.connection, None)?,
            Some(allocation) if (allocation.size as u64).to_le_bytes() != size => {
                self.connection.write_all(&[fd::SIZE_MISMATCH])?;
            }
            Some(allocation) => {
                fd::send(&self.connection, Some(&allocation.fd))?;
                self.connection
                    .write_all(&(allocation.mapped_size as u64).to_le_bytes())?;
            }
        }
        self.filled = 0;
        self.deadline = None;
        Ok(true)
    }
}

fn transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

fn poll_input(socket: &impl AsRawFd) -> libc::pollfd {
    libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    }
}

pub(super) fn run(listener: UnixListener, allocations: Allocations, stop: Arc<AtomicBool>) {
    let mut clients = Vec::<Client>::with_capacity(MAX_CLIENTS);
    let mut sockets = Vec::with_capacity(MAX_CLIENTS + 1);
    let mut accept_after = Instant::now();
    while !stop.load(Ordering::Acquire) {
        sockets.clear();
        sockets.push(poll_input(&listener));
        let now = Instant::now();
        let mut timeout = TRANSPORT_TIMEOUT;
        if now < accept_after {
            // poll ignores negative descriptors while servicing established clients.
            sockets[0].fd = -1;
            timeout = timeout.min(accept_after - now);
        }
        for client in &clients {
            sockets.push(poll_input(&client.connection));
            if let Some(deadline) = client.deadline {
                timeout = timeout.min(deadline.saturating_duration_since(now));
            }
        }
        let millis = timeout.as_nanos().div_ceil(1_000_000);
        // SAFETY: sockets holds one initialized entry per live socket for the entire call.
        if unsafe { libc::poll(sockets.as_mut_ptr(), sockets.len() as _, millis as _) } < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            tracing::error!(%error, "GPU listener poll failed");
            break;
        }
        if stop.load(Ordering::Acquire) {
            break;
        }

        // One request per ready client and one accept per round, even under load.
        let mut events = sockets[1..].iter();
        clients.retain_mut(|client| {
            let ready = events.next().is_some_and(|socket| socket.revents != 0);
            if client
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline)
            {
                return false;
            }
            !ready
                || client.service(&allocations).unwrap_or_else(|error| {
                    tracing::warn!(%error, "GPU descriptor request failed");
                    false
                })
        });
        if sockets[0].revents == 0 {
            continue;
        }
        match listener.accept() {
            Ok((connection, _)) if clients.len() < MAX_CLIENTS => match Client::new(connection) {
                Ok(client) => clients.push(client),
                Err(error) => tracing::warn!(%error, "GPU descriptor connection failed"),
            },
            Ok(_) => {}
            Err(error) if transient(&error) => {}
            Err(error)
                if matches!(
                    error.raw_os_error(),
                    Some(
                        libc::EMFILE
                            | libc::ENFILE
                            | libc::ENOBUFS
                            | libc::ENOMEM
                            | libc::ECONNABORTED
                            | libc::EPROTO
                    )
                ) =>
            {
                tracing::warn!(%error, "retrying GPU listener accept");
                accept_after = Instant::now() + Duration::from_millis(50);
            }
            Err(error) => {
                tracing::error!(%error, "GPU listener failed");
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs::File,
        os::{
            linux::net::SocketAddrExt,
            unix::{fs::FileExt, net::SocketAddr},
        },
        sync::mpsc,
    };

    use super::super::{Allocation, BufferExporter, endpoint_name, request};
    use super::*;

    fn connect(exporter: &BufferExporter) -> io::Result<UnixStream> {
        let address = SocketAddr::from_abstract_name(endpoint_name(&exporter.endpoint))?;
        let stream = UnixStream::connect_addr(&address)?;
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        Ok(stream)
    }

    fn expect_missing(stream: &mut UnixStream) -> io::Result<()> {
        let mut status = [1];
        stream.read_exact(&mut status)?;
        assert_eq!(status, [0]);
        Ok(())
    }

    #[test]
    fn fragmented_requests_allow_other_clients_and_only_stalled_requests_expire() -> Result<()> {
        let exporter = BufferExporter::new()?;
        let mut fragmented = connect(&exporter)?;
        fragmented.write_all(&[0; 7])?;
        let mut other = connect(&exporter)?;
        other.write_all(&[0; 16])?;
        expect_missing(&mut other)?;
        fragmented.write_all(&[0; 9])?;
        expect_missing(&mut fragmented)?;

        fragmented.write_all(&[0])?;
        assert_eq!(fragmented.read(&mut [0])?, 0);
        other.write_all(&[0; 16])?;
        expect_missing(&mut other)?;
        Ok(())
    }

    #[test]
    fn nonreader_cannot_block_or_redirect_another_clients_fd() -> Result<()> {
        let mut exporter = BufferExporter::new()?;
        let mut register = |byte| -> Result<u64> {
            let file = tempfile::tempfile()?;
            file.write_all_at(&[byte], 0)?;
            let descriptor = exporter.register(Allocation {
                size: 1,
                mapped_size: 1,
                fd: file.into(),
            })?;
            Ok(descriptor.allocation)
        };
        let slow_id = register(11)?;
        let healthy_id = register(42)?;
        let mut healthy = connect(&exporter)?;
        assert!(request(&mut healthy, 0, 1)?.is_none());
        let mut slow = connect(&exporter)?;
        let batch = [slow_id.to_le_bytes(), 1u64.to_le_bytes()]
            .concat()
            .repeat(256);
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            assert!(Instant::now() < deadline, "nonreader was not disconnected");
            match slow.write_all(&batch) {
                Ok(()) => continue,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
                    ) =>
                {
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }

        let allocation = request(&mut healthy, healthy_id, 1)?
            .ok_or_else(|| io::Error::other("missing healthy FD"))?;
        let mut byte = [0];
        File::from(allocation.fd).read_exact_at(&mut byte, 0)?;
        assert_eq!(byte, [42]);
        let queued = fd::receive(&slow)?.ok_or_else(|| io::Error::other("missing queued FD"))?;
        File::from(queued).read_exact_at(&mut byte, 0)?;
        assert_eq!(byte, [11]);
        Ok(())
    }

    #[test]
    fn full_worker_shuts_down_with_idle_clients() -> Result<()> {
        let exporter = BufferExporter::new()?;
        let mut clients = Vec::new();
        for _ in 0..MAX_CLIENTS {
            let mut client = connect(&exporter)?;
            client.write_all(&[0; 16])?;
            expect_missing(&mut client)?;
            clients.push(client);
        }
        assert_eq!(connect(&exporter)?.read(&mut [0])?, 0);
        let (done, stopped) = mpsc::channel();
        std::thread::spawn(move || {
            drop(exporter);
            let _ = done.send(());
        });
        stopped.recv_timeout(Duration::from_secs(2))?;
        for mut client in clients {
            assert_eq!(client.read(&mut [0])?, 0);
        }
        Ok(())
    }
}
