//! The control channel between the daemon and the host: newline-delimited JSON both ways.
//!
//! On Unix it is one end of a socket pair (fd 3 in the host). Windows passes two anonymous
//! pipes instead, one per direction, as inherited handles; [`Control`] reads from one and
//! writes to the other.

#[cfg(unix)]
pub use std::os::unix::net::UnixStream as Control;

#[cfg(windows)]
pub use imp::{Control, HostEnds};

#[cfg(windows)]
mod imp {
    use std::fs::File;
    use std::io::{self, Read, Write};
    use std::os::windows::io::OwnedHandle;

    /// One side of the control channel.
    #[derive(Debug)]
    pub struct Control {
        read: File,
        write: File,
    }

    /// The host's ends of a new channel, for the spawner to pass on.
    #[derive(Debug)]
    pub struct HostEnds {
        /// What the host reads (the daemon's messages).
        pub read: OwnedHandle,
        /// Where the host writes.
        pub write: OwnedHandle,
    }

    impl Control {
        /// A new channel: the daemon's side, and the ends the host gets.
        pub fn pair() -> io::Result<(Control, HostEnds)> {
            let (to_host_read, to_host_write) = io::pipe()?;
            let (from_host_read, from_host_write) = io::pipe()?;
            Ok((
                Control {
                    read: File::from(OwnedHandle::from(from_host_read)),
                    write: File::from(OwnedHandle::from(to_host_write)),
                },
                HostEnds {
                    read: OwnedHandle::from(to_host_read),
                    write: OwnedHandle::from(from_host_write),
                },
            ))
        }

        /// The host's side, from the handles it inherited.
        pub fn from_handles(read: OwnedHandle, write: OwnedHandle) -> Control {
            Control {
                read: File::from(read),
                write: File::from(write),
            }
        }

        pub fn try_clone(&self) -> io::Result<Control> {
            Ok(Control {
                read: self.read.try_clone()?,
                write: self.write.try_clone()?,
            })
        }
    }

    impl Read for Control {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.read.read(buf)
        }
    }

    impl Write for Control {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.write.write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.write.flush()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{BufRead, BufReader};

        #[test]
        fn lines_go_both_ways() {
            let (mut daemon, ends) = Control::pair().unwrap();
            let mut host = Control::from_handles(ends.read, ends.write);
            daemon.write_all(b"hello\n").unwrap();
            let mut line = String::new();
            BufReader::new(host.try_clone().unwrap())
                .read_line(&mut line)
                .unwrap();
            assert_eq!(line, "hello\n");
            host.write_all(b"ready\n").unwrap();
            line.clear();
            BufReader::new(daemon).read_line(&mut line).unwrap();
            assert_eq!(line, "ready\n");
        }
    }
}
