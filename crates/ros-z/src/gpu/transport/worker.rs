use std::{
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::net::{UnixListener, UnixStream},
    },
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use color_eyre::eyre::Result;
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, poll},
};

use super::{Allocations, TRANSPORT_TIMEOUT, fd};

const MAX_CLIENTS: usize = 64;

struct Client {
    connection: UnixStream,
    request: [u8; 16],
    filled: usize,
    deadline: Instant,
}

impl Client {
    fn new(connection: UnixStream) -> Result<Self> {
        connection.set_nonblocking(true)?;
        fd::check_peer(&connection)?;
        Ok(Self {
            connection,
            request: [0; 16],
            filled: 0,
            deadline: Instant::now() + TRANSPORT_TIMEOUT,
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
            return Ok(true);
        }

        let (id, size) = self.request.split_at(8);
        let id = u64::from_le_bytes(id.try_into()?);
        let allocation = allocations.lock().get(&id).cloned();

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
        Ok(false)
    }
}

fn transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
    )
}

pub(super) fn run(listener: UnixListener, allocations: Allocations, stop: Arc<AtomicBool>) {
    let mut clients = Vec::<Client>::with_capacity(MAX_CLIENTS);
    let mut accept_after = Instant::now();
    while !stop.load(Ordering::Acquire) {
        let now = Instant::now();
        let mut timeout = TRANSPORT_TIMEOUT;
        let mut sockets: [_; MAX_CLIENTS + 1] =
            std::array::from_fn(|_| PollFd::new(listener.as_fd(), PollFlags::POLLIN));
        if now < accept_after {
            sockets[0].set_events(PollFlags::empty());
            timeout = timeout.min(accept_after - now);
        }
        for (socket, client) in sockets[1..].iter_mut().zip(&clients) {
            *socket = PollFd::new(client.connection.as_fd(), PollFlags::POLLIN);
            timeout = timeout.min(client.deadline.saturating_duration_since(now));
        }
        let millis = timeout.as_nanos().div_ceil(1_000_000) as u16;
        match poll(&mut sockets[..=clients.len()], millis) {
            Ok(_) => {}
            Err(Errno::EINTR) => continue,
            Err(error) => {
                tracing::error!(%error, "GPU listener poll failed");
                break;
            }
        }
        if stop.load(Ordering::Acquire) {
            break;
        }

        // Service every ready client before accepting another connection.
        let ready = sockets.map(|socket| socket.any() == Some(true));
        let mut events = ready[1..].iter().copied();
        clients.retain_mut(|client| {
            let readable = events.next().unwrap_or(false);
            if Instant::now() >= client.deadline {
                return false;
            }
            !readable
                || client.service(&allocations).unwrap_or_else(|error| {
                    tracing::warn!(%error, "GPU descriptor request failed");
                    false
                })
        });
        if !ready[0] {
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

    use super::super::{Allocation, BufferExporter, endpoint_name, request, test_endpoint};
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
        let exporter = BufferExporter::new(test_endpoint())?;
        let mut fragmented = connect(&exporter)?;
        fragmented.write_all(&[0; 7])?;
        let mut other = connect(&exporter)?;
        other.write_all(&[0; 16])?;
        expect_missing(&mut other)?;
        fragmented.write_all(&[0; 9])?;
        expect_missing(&mut fragmented)?;

        let mut stalled = connect(&exporter)?;
        stalled.write_all(&[0])?;
        assert_eq!(stalled.read(&mut [0])?, 0);
        let mut other = connect(&exporter)?;
        other.write_all(&[0; 16])?;
        expect_missing(&mut other)?;
        Ok(())
    }

    #[test]
    fn nonreader_cannot_block_or_redirect_another_clients_fd() -> Result<()> {
        let exporter = BufferExporter::new(test_endpoint())?;
        let register = |byte| {
            let file = tempfile::tempfile()?;
            file.write_all_at(&[byte], 0)?;
            exporter.register(Allocation {
                size: 1,
                mapped_size: 1,
                fd: file.into(),
            })
        };
        let slow_registration = register(11)?;
        let healthy_registration = register(42)?;
        let mut slow = connect(&exporter)?;
        let slow_id = slow_registration.descriptor.allocation;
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

        let healthy_id = healthy_registration.descriptor.allocation;
        let allocation = request(&mut connect(&exporter)?, healthy_id, 1)?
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
        let exporter = BufferExporter::new(test_endpoint())?;
        let mut clients = Vec::new();
        for _ in 0..MAX_CLIENTS {
            clients.push(connect(&exporter)?);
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
