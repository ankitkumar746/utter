//! Who is at the other end of a unix socket. The one system call here has no safe
//! wrapper in std or rustix on macOS.
#![allow(unsafe_code)]

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

/// Whether the process at the other end of `stream` runs as this user.
pub fn is_me(stream: &UnixStream) -> bool {
    let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
    // SAFETY: `getpeereid` only writes the two integers it is given; the descriptor is
    // open for the whole call (borrowed from `stream`).
    let ok = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } == 0;
    ok && uid == rustix::process::getuid().as_raw()
}
