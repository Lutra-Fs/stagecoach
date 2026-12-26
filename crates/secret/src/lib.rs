//! Private two-line credentials shared by native mail and calendar clients.
use std::{
    io::{Error, ErrorKind, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
pub fn read_secret(path: &Path) -> Result<(String, String), Error> {
    let bad = || Error::new(ErrorKind::InvalidData, "invalid private secret file");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| bad())?;
    let meta = file.metadata().map_err(|_| bad())?;
    if !meta.is_file() || meta.mode() & 0o7777 != 0o600 || meta.len() > 8192 {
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
