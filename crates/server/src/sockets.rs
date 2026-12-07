//! Unix domain sockets at any path length.
//!
//! Linux caps a Unix socket's address (`sockaddr_un.sun_path`) at 108 bytes. An installed server's sockets live in
//! `/run/polybius`, well under that; a server run from a temporary folder (a test, a development checkout with a deep
//! `POLYBIUS_DATA`) can pass it. When a path is near that limit, opening its parent folder and naming the socket
//! through `/proc/self/fd/<fd>/<name>` gives the kernel a short path to the same directory entry, thread-safely,
//! without changing the process's working folder.

use std::{
    fs::File,
    io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

/// Paths shorter than this fit in `sockaddr_un.sun_path` everywhere and need no indirection.
const DIRECT_MAX: usize = 100;

/// The address to pass to `bind` or `connect`, and the open parent directory keeping `/proc/self/fd/<fd>` alive while
/// the syscall runs, when one is needed.
fn address(path: &Path) -> io::Result<(PathBuf, Option<File>)> {
    if path.as_os_str().as_bytes().len() < DIRECT_MAX {
        return Ok((path.to_path_buf(), None));
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        if let (Some(parent), Some(name)) = (path.parent().filter(|p| !p.as_os_str().is_empty()), path.file_name()) {
            let dir = File::open(parent)?;
            let via = PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name);
            return Ok((via, Some(dir)));
        }
    }
    Ok((path.to_path_buf(), None))
}

/// Opens a Unix listener on `path`.
pub fn bind(path: &Path) -> io::Result<tokio::net::UnixListener> {
    let (via, _dir) = address(path)?;
    tokio::net::UnixListener::bind(&via)
}

/// Connects to the Unix socket at `path` (async).
pub async fn connect(path: &Path) -> io::Result<tokio::net::UnixStream> {
    let (via, _dir) = address(path)?;
    tokio::net::UnixStream::connect(&via).await
}

/// Connects to the Unix socket at `path` (blocking).
pub fn connect_sync(path: &Path) -> io::Result<std::os::unix::net::UnixStream> {
    let (via, _dir) = address(path)?;
    std::os::unix::net::UnixStream::connect(&via)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn sockets_bind_and_connect_past_sun_len() {
        let base = std::env::temp_dir().join(format!("polybius-sock-{}", std::process::id()));
        let deep = base.join("a".repeat(60)).join("b".repeat(60));
        std::fs::create_dir_all(&deep).unwrap();
        let path = deep.join("workspace.sock");
        assert!(path.as_os_str().as_bytes().len() > 120, "path should exceed SUN_LEN: {}", path.display());
        let _ = std::fs::remove_file(&path);

        let listener = bind(&path).unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut peer, _) = listener.accept().await.unwrap();
                let mut buf = [0u8; 4];
                peer.read_exact(&mut buf).await.unwrap();
                peer.write_all(&buf).await.unwrap();
            }
        });

        // Async connect.
        let mut client = connect(&path).await.unwrap();
        client.write_all(b"ping").await.unwrap();
        let mut reply = [0u8; 4];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply, b"ping");

        // Blocking connect (as `mcp-workspace` and the hooks do).
        let sync_path = path.clone();
        let got = tokio::task::spawn_blocking(move || {
            let mut stream = connect_sync(&sync_path).unwrap();
            stream.write_all(b"pong").unwrap();
            let mut out = [0u8; 4];
            stream.read_exact(&mut out).unwrap();
            out
        })
        .await
        .unwrap();
        assert_eq!(&got, b"pong");

        server.await.unwrap();
        let _ = std::fs::remove_dir_all(&base);
    }
}
