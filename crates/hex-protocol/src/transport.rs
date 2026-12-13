//! Local-socket transport: addressing, framing and (de)serialisation.

use bytes::Bytes;
use interprocess::local_socket::{
    Name,
    tokio::{Stream, prelude::*},
};
use serde::{Serialize, de::DeserializeOwned};
use std::io;
use tokio::io::{ReadHalf, WriteHalf};
use tokio_util::codec::{FramedRead, FramedWrite, LengthDelimitedCodec};

pub type Reader = FramedRead<ReadHalf<Stream>, LengthDelimitedCodec>;
pub type Writer = FramedWrite<WriteHalf<Stream>, LengthDelimitedCodec>;

/// Upper bound on a single frame (scrollback replays are the big ones).
pub const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error(transparent)]
    Encode(#[from] rmp_serde::encode::Error),
    #[error(transparent)]
    Decode(#[from] rmp_serde::decode::Error),
}

pub fn encode<T: Serialize>(msg: &T) -> Result<Bytes, CodecError> {
    Ok(Bytes::from(rmp_serde::to_vec_named(msg)?))
}

pub fn decode<T: DeserializeOwned>(buf: &[u8]) -> Result<T, CodecError> {
    Ok(rmp_serde::from_slice(buf)?)
}

pub fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .max_frame_length(MAX_FRAME)
        .new_codec()
}

/// The daemon's socket address. `HEX_SOCKET` overrides the default, which
/// depends on the profile (`hexd.sock`, `hexd-dev.sock`).
///
/// On unix this is a filesystem path (so it can later be bind-mounted into
/// Docker sandboxes); on Windows it is a named-pipe name.
pub fn socket_address() -> String {
    match std::env::var(crate::ENV_SOCKET) {
        Ok(s) if !s.is_empty() => s,
        _ => default_socket_address(),
    }
}

#[cfg(unix)]
fn default_socket_address() -> String {
    let base = dirs::runtime_dir().unwrap_or_else(|| {
        let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
        std::env::temp_dir().join(format!("hex-{user}"))
    });
    base.join("hex")
        .join(format!("{}.sock", crate::profile::named("hexd")))
        .to_string_lossy()
        .into_owned()
}

#[cfg(windows)]
fn default_socket_address() -> String {
    let user = std::env::var("USERNAME").unwrap_or_else(|_| "user".into());
    format!("{}-{user}", crate::profile::named("hexd"))
}

pub fn socket_name(addr: &str) -> io::Result<Name<'_>> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::{GenericFilePath, ToFsName};
        addr.to_fs_name::<GenericFilePath>()
    }
    #[cfg(windows)]
    {
        use interprocess::local_socket::{GenericNamespaced, ToNsName};
        addr.to_ns_name::<GenericNamespaced>()
    }
}

pub fn split(stream: Stream) -> (Reader, Writer) {
    let (r, w) = tokio::io::split(stream);
    (FramedRead::new(r, codec()), FramedWrite::new(w, codec()))
}

/// Connect to the daemon at [`socket_address`].
pub async fn connect() -> io::Result<(Reader, Writer)> {
    // The default address, not one somebody pointed `HEX_SOCKET` at (which
    // can be anywhere, a sandbox's mount included): its folder must be ours.
    #[cfg(unix)]
    if std::env::var_os(crate::ENV_SOCKET).is_none_or(|v| v.is_empty())
        && let Some(dir) = std::path::Path::new(&default_socket_address()).parent()
        && dir.exists()
    {
        check_socket_dir(dir)?;
    }
    connect_to(&socket_address()).await
}

pub async fn connect_to(addr: &str) -> io::Result<(Reader, Writer)> {
    let stream = Stream::connect(socket_name(addr)?).await?;
    // The socket or pipe is at a predictable address, so another user could
    // have made it first: send nothing to a program that isn't running as
    // this user.
    if !server_is_current_user(&stream)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the program at the other end of hexd's socket isn't running as you",
        ));
    }
    Ok(split(stream))
}

/// Whether hexd, at the other end of `stream`, runs as the user running this
/// client. A client that connected to someone else's socket would hand them
/// hook payloads and tool calls, and trust whatever they answered.
#[cfg(unix)]
fn server_is_current_user(stream: &Stream) -> io::Result<bool> {
    // SAFETY: geteuid has no preconditions.
    let ours = unsafe { libc::geteuid() };
    // None where the platform can't say; the folder check still applies.
    Ok(stream.peer_creds()?.euid().is_none_or(|uid| uid == ours))
}

#[cfg(windows)]
fn server_is_current_user(stream: &Stream) -> io::Result<bool> {
    peer_is_current_user(stream)
}

/// A real folder (not a link) that belongs to this user.
#[cfg(unix)]
fn own_real_folder(dir: &std::path::Path) -> io::Result<std::fs::Metadata> {
    use std::os::unix::fs::MetadataExt;
    let refuse = |why: &str| {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("not using {} for hex's socket: {why}", dir.display()),
        ))
    };
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return refuse("it isn't a real folder (a link?)");
    }
    // SAFETY: geteuid has no preconditions.
    if meta.uid() != unsafe { libc::geteuid() } {
        return refuse("it belongs to someone else");
    }
    Ok(meta)
}

/// Whether the folder holding the socket is a real folder of this user's that
/// nobody else can write to. With no `XDG_RUNTIME_DIR` the socket goes in
/// `/tmp/hex-<user>`, where another user can create the folder first, or make
/// it a link, and be the one hex talks to.
#[cfg(unix)]
pub fn check_socket_dir(dir: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = own_real_folder(dir)?;
    if meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "not using {} for hex's socket: other users can write to it",
                dir.display()
            ),
        ));
    }
    Ok(())
}

/// Make the socket's folder (if it isn't there) and owner-only: only once it
/// is known to be ours and not a link, so an existing folder or link made by
/// someone else is refused, not trusted and not changed. The mode is set
/// after that check, so a folder made under a group-writable umask is fine.
#[cfg(unix)]
pub fn claim_socket_dir(dir: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir)?;
    own_real_folder(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    check_socket_dir(dir)
}

/// Whether the process at the other end of `stream` runs as the user running
/// this one (see [`crate::winsec`]); hexd asks it of each client.
///
/// Checked on Windows, where the pipe could otherwise be reached by another
/// user logged in to the machine. Not on unix: the socket is in an owner-only
/// folder (0700), which keeps other users out ([`claim_socket_dir`]), and a
/// client in a Docker sandbox reaches the socket through a mount, where its
/// credentials mean something else.
#[cfg(windows)]
pub fn peer_is_current_user(stream: &Stream) -> io::Result<bool> {
    let pid = stream
        .peer_creds()?
        .pid()
        .ok_or_else(|| io::Error::other("couldn't tell which process is at the other end"))?;
    crate::winsec::process_is_current_user(pid)
}

#[cfg(unix)]
pub fn peer_is_current_user(_: &Stream) -> io::Result<bool> {
    Ok(true)
}

/// What the server does with the result of [`peer_is_current_user`] on a new
/// connection: refuse a peer that is someone else, let one through that
/// couldn't be looked up. On Windows the pipe is already owner-only (its
/// DACL), so this check is a second layer, and a client like `hex-hook` that
/// connects, writes one frame and exits can be gone before its process can be
/// opened; refusing it as unknown dropped its update. (The client's check of
/// the server stays strict: a server is long-lived and is the one that must
/// be trusted.)
pub fn accept_peer(result: &io::Result<bool>) -> bool {
    !matches!(result, Ok(false))
}

#[cfg(test)]
mod peer_tests {
    use super::*;

    #[test]
    fn only_a_known_other_user_is_refused() {
        assert!(accept_peer(&Ok(true)));
        assert!(!accept_peer(&Ok(false)));
        assert!(accept_peer(&Err(io::Error::other("it has already exited"))));
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    fn mode(p: &std::path::Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn a_new_folder_is_made_owner_only_even_under_a_group_writable_umask() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("hex");
        std::fs::create_dir(&dir).unwrap();
        // As a umask of 002 would have made it.
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o775)).unwrap();
        claim_socket_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        // And one that isn't there yet.
        let fresh = t.path().join("a/b/hex");
        claim_socket_dir(&fresh).unwrap();
        assert_eq!(mode(&fresh), 0o700);
        check_socket_dir(&fresh).unwrap();
    }

    #[test]
    fn a_link_or_a_file_is_not_a_socket_folder() {
        let t = tempfile::tempdir().unwrap();
        let real = t.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = t.path().join("link");
        symlink(&real, &link).unwrap();
        // A link to a folder that is ours is still someone's choice of
        // where hex's socket goes: refused, and its target left alone.
        let err = claim_socket_dir(&link).unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(check_socket_dir(&link).is_err());
        let file = t.path().join("file");
        std::fs::write(&file, "").unwrap();
        assert!(check_socket_dir(&file).is_err());
    }

    #[test]
    fn a_folder_other_users_can_write_to_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("hex");
        std::fs::create_dir(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        let err = check_socket_dir(&dir).unwrap_err();
        assert!(err.to_string().contains("other users can write"), "{err}");
    }

    #[test]
    fn someone_elses_folder_is_refused_and_not_changed() {
        // Root's folders: `/` and, in the `/tmp` fallback, the place another
        // user would make theirs. (Skipped as root, who owns them.)
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let before = mode(std::path::Path::new("/"));
        let err = claim_socket_dir(std::path::Path::new("/")).unwrap_err();
        assert!(err.to_string().contains("belongs to someone else"), "{err}");
        assert_eq!(mode(std::path::Path::new("/")), before);
    }
}
