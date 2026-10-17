//! The handful of libc calls std does not wrap. Rust links libc anyway, so
//! declaring them here costs no dependency.

use std::fs::File;
use std::io;
use std::os::fd::{FromRawFd, OwnedFd};

const AF_NETLINK: i32 = 16;
const SOCK_RAW: i32 = 3;
const SOCK_CLOEXEC: i32 = 0o2_000_000;

unsafe extern "C" {
    fn socket(domain: i32, kind: i32, protocol: i32) -> i32;
    fn getuid() -> u32;
}

/// An unbound netlink socket. The kernel auto-binds it on first send, and
/// plain `read`/`write` work on it, so a `File` is all the wrapper needed.
pub fn netlink_socket(protocol: i32) -> io::Result<File> {
    // SAFETY: plain syscall; the returned descriptor is checked and then owned.
    let fd = unsafe { socket(AF_NETLINK, SOCK_RAW | SOCK_CLOEXEC, protocol) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh descriptor nobody else owns.
    Ok(File::from(unsafe { OwnedFd::from_raw_fd(fd) }))
}

pub fn uid() -> u32 {
    // SAFETY: getuid cannot fail.
    unsafe { getuid() }
}
