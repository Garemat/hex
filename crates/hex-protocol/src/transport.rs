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
    connect_to(&socket_address()).await
}

pub async fn connect_to(addr: &str) -> io::Result<(Reader, Writer)> {
    let stream = Stream::connect(socket_name(addr)?).await?;
    Ok(split(stream))
}
