use std::{
    io,
    mem::{offset_of, size_of, zeroed},
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
};

use color_eyre::eyre::{Result, ensure};

#[repr(C)]
struct Rights {
    header: libc::cmsghdr,
    fd: RawFd,
}

// Exclude trailing padding: on 64-bit Linux it could hold a second FD.
const RIGHTS_LEN: usize = unsafe { libc::CMSG_LEN(size_of::<RawFd>() as u32) } as usize;
const _: () = assert!(offset_of!(Rights, fd) + size_of::<RawFd>() == RIGHTS_LEN);
pub(super) const SIZE_MISMATCH: u8 = 2;

pub(super) fn check_peer(stream: &UnixStream) -> Result<()> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = size_of::<libc::ucred>() as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&raw mut credentials).cast(),
            &mut size,
        )
    };
    if result < 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(
        size as usize == size_of::<libc::ucred>(),
        "incomplete GPU transport peer credentials"
    );
    ensure!(
        credentials.uid == unsafe { libc::geteuid() },
        "GPU transport peer has a different UID"
    );
    Ok(())
}

pub(super) fn send(stream: &UnixStream, fd: Option<&OwnedFd>) -> Result<()> {
    let mut status = u8::from(fd.is_some());
    let mut iov = libc::iovec {
        iov_base: (&raw mut status).cast(),
        iov_len: 1,
    };
    let mut control: Rights = unsafe { zeroed() };
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    if let Some(fd) = fd {
        control.header.cmsg_level = libc::SOL_SOCKET;
        control.header.cmsg_type = libc::SCM_RIGHTS;
        control.header.cmsg_len = RIGHTS_LEN as _;
        control.fd = fd.as_raw_fd();
        message.msg_control = (&raw mut control).cast();
        message.msg_controllen = RIGHTS_LEN as _;
    }
    let result = unsafe { libc::sendmsg(stream.as_raw_fd(), &message, libc::MSG_NOSIGNAL) };
    if result < 0 {
        return Err(io::Error::last_os_error().into());
    }
    ensure!(result == 1, "incomplete GPU descriptor response");
    Ok(())
}

pub(super) fn receive(stream: &UnixStream) -> Result<Option<OwnedFd>> {
    let mut status = 0u8;
    let mut iov = libc::iovec {
        iov_base: (&raw mut status).cast(),
        iov_len: 1,
    };
    let mut control: Rights = unsafe { zeroed() };
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = &mut iov;
    message.msg_iovlen = 1;
    message.msg_control = (&raw mut control).cast();
    message.msg_controllen = RIGHTS_LEN as _;
    let result = unsafe { libc::recvmsg(stream.as_raw_fd(), &mut message, libc::MSG_CMSG_CLOEXEC) };
    if result < 0 {
        return Err(io::Error::last_os_error().into());
    }
    let received = if message.msg_controllen == 0 {
        None
    } else {
        ensure!(
            message.msg_controllen as usize == RIGHTS_LEN
                && control.header.cmsg_level == libc::SOL_SOCKET
                && control.header.cmsg_type == libc::SCM_RIGHTS
                && control.header.cmsg_len as usize == RIGHTS_LEN,
            "invalid GPU descriptor ancillary data"
        );
        // Linux installs a fresh FD even on truncation. Own it before rejecting the reply.
        Some(unsafe { OwnedFd::from_raw_fd(control.fd) })
    };
    ensure!(
        message.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) == 0,
        "truncated GPU descriptor response"
    );
    if result == 0 && received.is_none() {
        return Err(io::Error::from(io::ErrorKind::UnexpectedEof).into());
    }
    ensure!(status != SIZE_MISMATCH, "GPU descriptor size mismatch");
    ensure!(
        result == 1 && status == u8::from(received.is_some()),
        "invalid GPU descriptor status"
    );
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs::File,
        io::{Read, Write},
    };

    #[test]
    fn transfers_owned_fd_and_missing_descriptor() -> Result<()> {
        let (sender, receiver) = UnixStream::pair()?;
        check_peer(&sender)?;
        let file = File::open("/dev/zero")?;
        let fd: OwnedFd = file.into();
        send(&sender, Some(&fd))?;
        drop(fd);
        let received = receive(&receiver)?.ok_or_else(|| color_eyre::eyre::eyre!("missing FD"))?;
        let flags = unsafe { libc::fcntl(received.as_raw_fd(), libc::F_GETFD) };
        assert!(flags >= 0 && flags & libc::FD_CLOEXEC != 0);
        let mut bytes = [1; 4];
        File::from(received).read_exact(&mut bytes)?;
        assert_eq!(bytes, [0; 4]);
        send(&sender, None)?;
        assert!(receive(&receiver)?.is_none());
        Ok(())
    }

    #[test]
    fn rejects_missing_fd_invalid_status_and_eof() -> Result<()> {
        let (mut sender, receiver) = UnixStream::pair()?;
        sender.write_all(&[1, 3])?;
        drop(sender);
        assert!(receive(&receiver).is_err());
        assert!(receive(&receiver).is_err());
        let error = receive(&receiver).unwrap_err();
        assert_eq!(
            error.downcast::<io::Error>()?.kind(),
            io::ErrorKind::UnexpectedEof
        );
        Ok(())
    }

    #[test]
    fn rejects_unexpected_credentials() -> Result<()> {
        let (sender, receiver) = UnixStream::pair()?;
        let enabled: libc::c_int = 1;
        // Ask Linux to attach SCM_CREDENTIALS to an otherwise valid empty reply.
        let result = unsafe {
            libc::setsockopt(
                receiver.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&raw const enabled).cast(),
                size_of::<libc::c_int>() as _,
            )
        };
        if result < 0 {
            return Err(io::Error::last_os_error().into());
        }
        send(&sender, None)?;
        assert!(receive(&receiver).is_err());
        Ok(())
    }

    #[test]
    fn closes_rights_on_status_mismatch_and_truncation() -> Result<()> {
        #[repr(C)]
        struct TwoRights {
            header: libc::cmsghdr,
            fds: [RawFd; 2],
        }

        for (mut status, len) in [(0u8, RIGHTS_LEN), (1, size_of::<TwoRights>())] {
            let (sender, receiver) = UnixStream::pair()?;
            let (socket, mut peer) = UnixStream::pair()?;
            let mut control: TwoRights = unsafe { zeroed() };
            control.header.cmsg_level = libc::SOL_SOCKET;
            control.header.cmsg_type = libc::SCM_RIGHTS;
            control.header.cmsg_len = len as _;
            control.fds = [socket.as_raw_fd(); 2];
            let mut iov = libc::iovec {
                iov_base: (&raw mut status).cast(),
                iov_len: 1,
            };
            let mut message: libc::msghdr = unsafe { zeroed() };
            message.msg_iov = &mut iov;
            message.msg_iovlen = 1;
            message.msg_control = (&raw mut control).cast();
            message.msg_controllen = control.header.cmsg_len;
            assert_eq!(unsafe { libc::sendmsg(sender.as_raw_fd(), &message, 0) }, 1);
            drop(socket);
            assert!(receive(&receiver).is_err());

            // A leaked copy keeps this peer open, returning WouldBlock instead of EOF.
            peer.set_nonblocking(true)?;
            assert_eq!(peer.read(&mut [0])?, 0);
        }
        Ok(())
    }
}
