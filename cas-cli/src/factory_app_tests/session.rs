//! `crates/cas-factory-runtime/src/factory/session.rs` keeps the fixtures; these tests need the installed program.

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::ui::factory::session::bind_factory_socket;
use std::fs;
use crate::ui::factory::session::session_fixtures::*;
use crate::ui::factory::session::*;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn bind_and_cleanup_preserve_held_sockets_with_spaces_cas_c636() {
    #[cfg(target_os = "macos")]
    use socket_cleanup::macos::tests::with_empty_inventory;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;

    // Darwin's sockaddr_un path is only 104 bytes; keep the disposable
    // HOME short while still exercising spaces in the bound pathname.
    let home = tempfile::tempdir_in("/tmp").unwrap();
    let spaced_home = home.path().join("home with spaces");
    fs::create_dir(&spaced_home).unwrap();
    let _env = crate::test_env_guard::TestEnvGuard::with_vars(&[(
        "HOME",
        spaced_home.to_str().unwrap(),
    )]);
    let manager = SessionManager::new();
    manager.ensure_dir().unwrap();
    let path = socket_path("lease");
    stale_socket(&path);
    // Unrelated Darwin socket churn can invalidate every pair of reads.
    // A conflicting pair must retain even this known-closed fixture.
    #[cfg(target_os = "macos")]
    assert_eq!(
        with_empty_inventory(1, 2, || bind_factory_socket(&path))
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::AddrInUse
    );
    let inventory = cas_factory_ops::host::host().capture_runtime_inventory(false);
    #[cfg(target_os = "macos")]
    let live = with_empty_inventory(2, 2, || bind_factory_socket(&path)).unwrap();
    #[cfg(target_os = "linux")]
    let live = bind_factory_socket(&path).unwrap();
    assert!(
        inventory.validate().is_err(),
        "socket binding invalidates inventory"
    );
    assert_eq!(
        bind_factory_socket(&path).unwrap_err().kind(),
        std::io::ErrorKind::AddrInUse
    );
    let datagram = std::os::unix::net::UnixDatagram::bind(gui_socket_path("lease")).unwrap();
    let nonlistener_path = socket_path("bound");
    // A bound stream socket need not listen. A refused connect must never
    // be mistaken for proof that its filesystem entry has no holder.
    // SAFETY: AF_UNIX and SOCK_STREAM are valid socket arguments; the
    // return value is checked before it is used as a file descriptor.
    let raw = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    assert!(raw >= 0, "{}", std::io::Error::last_os_error());
    // SAFETY: socket returned a fresh descriptor that is owned only here;
    // this transfers it exactly once into OwnedFd.
    let nonlistener = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: an all-zero sockaddr_un is a valid base for assigning its
    // family, optional Darwin length, and NUL-terminated pathname below.
    let mut address: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    address.sun_family = libc::AF_UNIX as _;
    let bytes = nonlistener_path.as_os_str().as_bytes();
    assert!(bytes.len() < address.sun_path.len());
    for (to, from) in address.sun_path.iter_mut().zip(bytes) {
        *to = *from as _;
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + bytes.len() + 1;
    #[cfg(target_os = "macos")]
    {
        address.sun_len = length as _;
    }
    assert_eq!(
        // SAFETY: nonlistener owns a live descriptor; address is initialized
        // and length stays within sockaddr_un because bytes fit sun_path.
        unsafe {
            libc::bind(
                nonlistener.as_raw_fd(),
                (&address as *const libc::sockaddr_un).cast(),
                length as _,
            )
        },
        0,
        "{}",
        std::io::Error::last_os_error()
    );
    assert!(std::os::unix::net::UnixStream::connect(&nonlistener_path).is_err());
    manager.cleanup_stale().unwrap();
    assert!(path.exists());
    assert!(gui_socket_path("lease").exists());
    assert!(nonlistener_path.exists());
    drop((live, datagram, nonlistener));
    #[cfg(target_os = "macos")]
    with_empty_inventory(3, 3, || manager.cleanup_stale()).unwrap();
    #[cfg(target_os = "linux")]
    manager.cleanup_stale().unwrap();
    assert!(!path.exists());
    assert!(!gui_socket_path("lease").exists());
    assert!(!nonlistener_path.exists());
}
