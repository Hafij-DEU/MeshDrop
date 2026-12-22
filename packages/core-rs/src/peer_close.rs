//! Telling when the caller of a long response has gone away.
//!
//! hyper reads nothing from a connection while it streams a response, so a live stream whose app
//! side is quiet (sound sent over UDP, a paused camera) never learns that the caller hung up. Node's
//! HTTP server reads all the time and closes the response at once. [`WatchedIo`] wraps a
//! connection's IO, and its [`PeerClose`] reads ahead on demand: the bytes it reads wait, in order,
//! for hyper's next read, and an end of stream or an error marks the peer as gone.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

/// Bytes read ahead are capped: a caller that keeps sending is plainly still there.
const MAX_AHEAD: usize = 64 * 1024;

struct Inner<T> {
    io: T,
    ahead: Vec<u8>,
    gone: bool,
}

/// A connection's IO, shared with its [`PeerClose`] probe.
pub struct WatchedIo<T> {
    inner: Arc<Mutex<Inner<T>>>,
}

/// Resolves once the peer of a [`WatchedIo`] closed or reset the connection.
#[derive(Clone)]
pub struct PeerClose {
    poll: Arc<dyn Fn(&mut Context<'_>) -> Poll<()> + Send + Sync>,
}

impl<T: AsyncRead + Unpin + Send + 'static> WatchedIo<T> {
    pub fn new(io: T) -> (Self, PeerClose) {
        let inner = Arc::new(Mutex::new(Inner { io, ahead: Vec::new(), gone: false }));
        let probe = inner.clone();
        let poll = Arc::new(move |cx: &mut Context<'_>| {
            let mut g = probe.lock().unwrap();
            loop {
                if g.gone {
                    return Poll::Ready(());
                }
                if g.ahead.len() >= MAX_AHEAD {
                    return Poll::Pending;
                }
                let mut buf = [0u8; 4096];
                let mut rb = ReadBuf::new(&mut buf);
                match Pin::new(&mut g.io).poll_read(cx, &mut rb) {
                    Poll::Ready(Ok(())) if rb.filled().is_empty() => g.gone = true,
                    Poll::Ready(Ok(())) => {
                        let n = rb.filled().len();
                        g.ahead.extend_from_slice(&buf[..n]);
                        // hyper reads on this same task: poll it again so it takes the bytes
                        cx.waker().wake_by_ref();
                    }
                    Poll::Ready(Err(_)) => g.gone = true,
                    Poll::Pending => return Poll::Pending,
                }
            }
        });
        (Self { inner }, PeerClose { poll })
    }
}

impl PeerClose {
    /// Waits until the peer is gone. Polls the connection only while awaited.
    pub async fn closed(&self) {
        std::future::poll_fn(|cx| (self.poll)(cx)).await
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for WatchedIo<T> {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let mut g = self.inner.lock().unwrap();
        if !g.ahead.is_empty() {
            let n = g.ahead.len().min(buf.remaining());
            buf.put_slice(&g.ahead[..n]);
            g.ahead.drain(..n);
            return Poll::Ready(Ok(()));
        }
        if g.gone {
            return Poll::Ready(Ok(())); // end of stream
        }
        let before = buf.filled().len();
        let r = Pin::new(&mut g.io).poll_read(cx, buf);
        // hyper may be the one that reads the end: the probe must learn it too (same task)
        let ended = match &r {
            Poll::Ready(Err(_)) => true,
            Poll::Ready(Ok(())) => buf.filled().len() == before && buf.remaining() > 0,
            Poll::Pending => false,
        };
        if ended {
            g.gone = true;
            cx.waker().wake_by_ref();
        }
        r
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for WatchedIo<T> {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner.lock().unwrap().io).poll_write(cx, data)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner.lock().unwrap().io).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner.lock().unwrap().io).poll_shutdown(cx)
    }
    fn poll_write_vectored(self: Pin<&mut Self>, cx: &mut Context<'_>, bufs: &[io::IoSlice<'_>]) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner.lock().unwrap().io).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.lock().unwrap().io.is_write_vectored()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn bytes_read_ahead_reach_the_reader_in_order_and_a_close_is_seen() {
        let (mut client, server) = tokio::io::duplex(1024);
        let (mut io, close) = WatchedIo::new(server);
        client.write_all(b"hello ").await.unwrap();
        // the probe reads ahead without seeing an end
        let waited = tokio::time::timeout(std::time::Duration::from_millis(50), close.closed()).await;
        assert!(waited.is_err());
        client.write_all(b"world").await.unwrap();
        drop(client);
        close.closed().await;
        let mut got = Vec::new();
        io.read_to_end(&mut got).await.unwrap();
        assert_eq!(got, b"hello world");
    }
}
