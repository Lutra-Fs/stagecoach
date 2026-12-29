//! Private two-line credentials shared by native mail and calendar clients.
use std::{
    io::{Error, ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
/// Read the owner's credential file: a regular file only the owner may read (no group or
/// other access, no execute bits: `0o400` and `0o600` alike), at most 8 KiB, holding a
/// username line and a password line. The permissions are read from the opened file itself
/// (`fstat`), so the check and the read see the same inode and nothing can be swapped in
/// between.
///
/// A symlink is followed to the file it names, when that file stands on its own as a secret
/// and sits in a directory its owner alone can write (not group- or world-writable, owned by
/// the reading user): a redirection is trusted exactly as far as the place it points to.
pub fn read_secret(path: &Path) -> Result<(String, String), Error> {
    let bad = || Error::new(ErrorKind::InvalidData, "invalid private secret file");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|_| bad())?;
    let meta = file.metadata().map_err(|_| bad())?;
    if !meta.is_file() || meta.mode() & 0o177 != 0 || meta.len() > 8192 {
        return Err(bad());
    }
    if std::fs::symlink_metadata(path)
        .map_err(|_| bad())?
        .file_type()
        .is_symlink()
        && !placed_secret_dir(path)
    {
        return Err(bad());
    }
    let mut text = String::new();
    file.take(8193)
        .read_to_string(&mut text)
        .map_err(|_| bad())?;
    if text.len() > 8192 || text.contains(['\0', '\r']) {
        return Err(bad());
    }
    let mut lines = text.lines();
    let user = lines.next().ok_or_else(bad)?;
    let pass = lines.next().ok_or_else(bad)?;
    if user.is_empty() || pass.is_empty() || lines.next().is_some() || user.contains(':') {
        return Err(bad());
    }
    Ok((user.into(), pass.into()))
}

/// Whether the directory holding the file a symlink resolves to is the owner's alone.
fn placed_secret_dir(link: &Path) -> bool {
    let Some(dir) = link
        .canonicalize()
        .ok()
        .and_then(|t| t.parent().map(Path::to_path_buf))
    else {
        return false;
    };
    std::fs::metadata(&dir)
        .map(|m| m.is_dir() && m.mode() & 0o022 == 0 && m.uid() == unsafe { libc::geteuid() })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::{symlink, PermissionsExt},
        path::PathBuf,
    };

    /// A scratch directory under the system temp dir, removed when dropped.
    struct Scratch(PathBuf);
    impl Scratch {
        fn new() -> Self {
            let mut seed = [0u8; 8];
            let mut file = std::fs::File::open("/dev/urandom").unwrap();
            file.read_exact(&mut seed).unwrap();
            let path = std::env::temp_dir()
                .join(format!("stagecoach-secret-{}", u64::from_le_bytes(seed)));
            std::fs::create_dir_all(&path).unwrap();
            // A secrets directory is the owner's alone, whatever the umask says.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            Self(path)
        }
        fn secret(&self, contents: &str, mode: u32) -> PathBuf {
            let path = self
                .0
                .join(format!("secret-{}", self.0.read_dir().unwrap().count()));
            std::fs::write(&path, contents).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            path
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn owner_only_modes_are_accepted_and_any_wider_access_is_refused() {
        let scratch = Scratch::new();
        // Read-only and read-write for the owner alone; the special bits (setuid, setgid,
        // sticky) do not widen access and are tolerated.
        for mode in [0o400, 0o600, 0o16400, 0o2600] {
            let path = scratch.secret("user@example.test\napp-pass\n", mode);
            assert_eq!(
                read_secret(&path).unwrap(),
                ("user@example.test".into(), "app-pass".into()),
                "{mode:o}"
            );
        }
        // Any group or other access, and any execute bit, is refused.
        for mode in [
            0o644, 0o640, 0o604, 0o664, 0o700, 0o1700, 0o744, 0o47644, 0o1777,
        ] {
            let path = scratch.secret("user@example.test\napp-pass\n", mode);
            assert!(read_secret(&path).is_err(), "{mode:o} must be refused");
        }
        // The contents are still checked: two nonempty lines, no NUL or CR, no colon in the user.
        for contents in [
            "",
            "user\n",
            "user\npass\nextra\n",
            "u:user\npass\n",
            "user\npa\0ss\n",
            "user\npa\rss\n",
        ] {
            let path = scratch.secret(contents, 0o400);
            assert!(read_secret(&path).is_err(), "{contents:?}");
        }
        let big = scratch.secret(&format!("user\n{}\n", "p".repeat(9000)), 0o400);
        assert!(read_secret(&big).is_err());
    }

    #[test]
    fn a_symlink_is_followed_and_its_target_is_what_is_checked() {
        let scratch = Scratch::new();
        let target = scratch.secret("user@example.test\napp-pass\n", 0o400);
        let link = scratch.0.join("mail.secret");
        symlink(&target, &link).unwrap();
        assert_eq!(
            read_secret(&link).unwrap(),
            ("user@example.test".into(), "app-pass".into())
        );
        // The target's permissions decide, not the link's (a symlink has none of its own).
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(read_secret(&link).is_err());
        // A dangling link and a directory are refused.
        std::fs::remove_file(&target).unwrap();
        assert!(read_secret(&link).is_err());
        assert!(read_secret(&scratch.0).is_err());
    }

    #[test]
    fn a_symlink_is_followed_only_into_a_directory_its_owner_alone_can_write() {
        let scratch = Scratch::new();
        let target = scratch.secret("user@example.test\napp-pass\n", 0o400);
        let link = scratch.0.join("mail.secret");
        symlink(&target, &link).unwrap();
        assert!(read_secret(&link).is_ok());
        // A directory other users may write to lets them swap what the link points at:
        // the link is refused, the file behind it is still a valid secret on its own.
        std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(read_secret(&link).is_err());
        assert!(read_secret(&target).is_ok());
        std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(read_secret(&link).is_ok());
        std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert!(read_secret(&link).is_err());
    }
}
