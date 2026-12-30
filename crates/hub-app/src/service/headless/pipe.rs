//! Keep a listening instance while any connected instance is in use.
use super::{InstanceLock, Path, PathBuf, Result};
use std::{
    io,
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::windows::named_pipe::NamedPipeServer,
    sync::Mutex,
};
pub(super) enum Stream {
    In(NamedPipeServer),
    Out(hub_local::Client),
}
impl Stream {
    pub async fn connect(path: &Path) -> io::Result<Self> {
        hub_local::open_client(path).await.map(Self::Out)
    }
    pub fn peer(&self) -> io::Result<(u32, PathBuf)> {
        match self {
            Self::In(s) => hub_local::server_peer(s),
            Self::Out(s) => hub_local::client_peer(s),
        }
    }
}
macro_rules! forward {
 ($stream:ident,$method:ident,$($arg:expr),*)=>{match $stream.get_mut(){
 Stream::In(s)=>Pin::new(s).$method($($arg),*),Stream::Out(s)=>Pin::new(s).$method($($arg),*)
 }}
}
impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        forward!(self, poll_read, cx, buf)
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        forward!(self, poll_write, cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        forward!(self, poll_flush, cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        forward!(self, poll_shutdown, cx)
    }
}
pub(super) struct Endpoint {
    pub listener: Listener,
}
pub(super) struct Listener {
    path: PathBuf,
    next: Mutex<NamedPipeServer>,
    name: String,
}
impl Endpoint {
    pub fn bind(path: PathBuf, _owner: &InstanceLock) -> std::future::Ready<Result<Self>> {
        std::future::ready(Self::listen(path))
    }

    fn listen(path: PathBuf) -> Result<Self> {
        hub_local::private_directory(
            path.parent().ok_or(io::Error::from(io::ErrorKind::InvalidInput))?,
        )?;
        let name = hub_local::pipe_name(&path)?;
        let next = Mutex::new(hub_local::server(&path, true)?);
        Ok(Self { listener: Listener { path, next, name } })
    }
}
impl Listener {
    pub async fn accept(&self) -> io::Result<(Stream, ())> {
        let mut guard = self.next.lock().await;
        loop {
            let result = guard.connect().await;
            if self.name != hub_local::pipe_name(&self.path)? {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            let old = std::mem::replace(&mut *guard, hub_local::server(&self.path, false)?);
            match result {
                Ok(()) => return Ok((Stream::In(old), ())),
                Err(e) if e.raw_os_error() == Some(232) => {}
                Err(e) => return Err(e),
            }
        }
    }
}
