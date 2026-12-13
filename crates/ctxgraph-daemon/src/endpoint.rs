//! Where the daemon of one data home listens.

use std::io;
use std::path::{Path, PathBuf};

use ctxgraph_engine::Paths;

/// Longest socket path used as is; `sockaddr_un` holds 104 bytes on macOS
/// and 108 on Linux, including the terminating zero.
#[cfg(unix)]
const MAX_SOCKET_PATH_BYTES: usize = 100;

/// Hex digits of the data home's hash in fallback names.
const NAME_HASH_DIGITS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// Held by the running daemon (an OS file lock).
    pub lock: PathBuf,
    /// The Unix socket path, or the Windows pipe name.
    pub address: PathBuf,
}

fn name_hash(paths: &Paths, extra: &str) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(paths.data_dir.to_string_lossy().as_bytes());
    hasher.update(extra.as_bytes());
    hasher.finalize().to_hex()[..NAME_HASH_DIGITS].to_owned()
}

impl Endpoint {
    pub fn for_paths(paths: &Paths) -> Self {
        let dir = paths.state_dir.join("daemon");
        Self {
            lock: dir.join("daemon.lock"),
            address: Self::address(paths, &dir),
        }
    }

    #[cfg(unix)]
    fn address(paths: &Paths, dir: &Path) -> PathBuf {
        let socket = dir.join("daemon.sock");
        if socket.as_os_str().len() <= MAX_SOCKET_PATH_BYTES {
            return socket;
        }
        std::env::temp_dir()
            .join(format!("ctxgraph-{}", name_hash(paths, "")))
            .join("daemon.sock")
    }

    #[cfg(windows)]
    fn address(paths: &Paths, _: &Path) -> PathBuf {
        let user = std::env::var("USERNAME").unwrap_or_default();
        PathBuf::from(format!(r"\\.\pipe\ctxgraph-{}", name_hash(paths, &user)))
    }

    /// Creates the directories the daemon needs, private to this user.
    pub fn prepare(&self) -> io::Result<()> {
        let Some(lock_dir) = self.lock.parent() else {
            return Ok(());
        };
        create_private(lock_dir)?;
        #[cfg(unix)]
        if let Some(socket_dir) = self.address.parent()
            && socket_dir != lock_dir
        {
            // The fallback directory lies in the shared temporary directory,
            // where another user could have created it first; it must belong
            // to whoever owns the state directory.
            use std::os::unix::fs::MetadataExt as _;
            create_private(socket_dir)?;
            let owner = std::fs::metadata(lock_dir)?.uid();
            let metadata = std::fs::symlink_metadata(socket_dir)?;
            if !metadata.is_dir() || metadata.uid() != owner {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("{} is not a directory of this user", socket_dir.display()),
                ));
            }
        }
        Ok(())
    }
}

/// Creates `dir` (and its parents) and makes it private to its owner.
#[cfg(unix)]
fn create_private(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
}

#[cfg(windows)]
fn create_private(dir: &Path) -> io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_homes_move_the_socket_but_not_the_lock() {
        let short = Paths::new(Some(PathBuf::from("/h"))).unwrap();
        let endpoint = Endpoint::for_paths(&short);
        assert!(endpoint.lock.starts_with("/h"));
        let long = Paths::new(Some(PathBuf::from(format!("/{}", "d".repeat(150))))).unwrap();
        let moved = Endpoint::for_paths(&long);
        assert!(moved.lock.starts_with(&long.state_dir));
        #[cfg(unix)]
        {
            assert!(endpoint.address.starts_with("/h"));
            assert!(moved.address.starts_with(std::env::temp_dir()));
            assert!(moved.address.as_os_str().len() <= MAX_SOCKET_PATH_BYTES);
        }
        assert_ne!(Endpoint::for_paths(&long).address, endpoint.address);
    }

    #[cfg(unix)]
    #[test]
    fn prepared_directories_are_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths::new(Some(dir.path().to_path_buf())).unwrap();
        let endpoint = Endpoint::for_paths(&paths);
        endpoint.prepare().unwrap();
        let mode = std::fs::metadata(endpoint.lock.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }
}
