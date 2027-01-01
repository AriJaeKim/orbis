//! One-shot wake for a socket reader also waiting for a subscription event.
#[cfg(windows)]
pub(crate) use fw_core::windows_host::SocketWake;

#[cfg(unix)]
pub(crate) use unix::SocketWake;

#[cfg(unix)]
mod unix {
    use std::{
        io,
        net::{Shutdown, TcpStream},
        os::{fd::AsRawFd, unix::net::UnixStream},
        time::Duration,
    };

    pub(crate) struct SocketWake(UnixStream, UnixStream);

    impl SocketWake {
        pub(crate) fn new() -> io::Result<Self> {
            UnixStream::pair().map(|(rx, tx)| Self(rx, tx))
        }

        pub(crate) fn signal(&self) {
            // EOF wakes poll even if signalled before the consumer starts waiting.
            let _ = self.1.shutdown(Shutdown::Write);
        }

        #[allow(unsafe_code, reason = "waits on the socket through the platform poll call")]
        pub(crate) fn wait_readable(
            &self,
            socket: &TcpStream,
            timeout: Duration,
        ) -> io::Result<bool> {
            let mut fds = [socket.as_raw_fd(), self.0.as_raw_fd()].map(|fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            });
            let ms = timeout.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32;
            // SAFETY: both sockets remain borrowed and the array contains two writable pollfds.
            if unsafe { libc::poll(fds.as_mut_ptr(), 2, ms) } < 0 {
                let err = io::Error::last_os_error();
                if err.kind() != io::ErrorKind::Interrupted {
                    return Err(err);
                }
            }
            Ok(fds[0].revents != 0)
        }
    }
}
