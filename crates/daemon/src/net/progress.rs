//! Whether a client takes what is sent to it. Measured on the TCP stream, below TLS and WebSocket, so
//! that it counts every byte, also of the replies that the WebSocket library sends by itself.

use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{sleep, sleep_until, Instant};

/// Since when data has been waiting without one byte leaving. `None` while nothing has to wait.
#[derive(Clone, Default)]
pub(super) struct Blocked(Arc<Mutex<Option<Instant>>>);

impl Blocked {
    /// Returns when nothing has left for `limit` although something is waiting. What the client sends
    /// in that time does not count.
    pub async fn stalled(&self, limit: Duration) {
        loop {
            let Some(since) = self.since() else {
                sleep(limit / 4).await;
                continue;
            };
            sleep_until(since + limit).await;
            if self.since() == Some(since) {
                return;
            }
        }
    }

    fn since(&self) -> Option<Instant> {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn note(&self, written: &Poll<io::Result<usize>>) {
        let mut since = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if written.is_pending() {
            since.get_or_insert_with(Instant::now);
        } else {
            *since = None;
        }
    }
}

/// A TCP stream that keeps [`Blocked`] up to date.
pub(super) struct Metered {
    tcp: TcpStream,
    blocked: Blocked,
}

impl Metered {
    pub fn new(tcp: TcpStream) -> Self {
        Self {
            tcp,
            blocked: Blocked::default(),
        }
    }

    pub fn blocked(&self) -> Blocked {
        self.blocked.clone()
    }
}

impl AsyncRead for Metered {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_read(cx, buf)
    }
}

impl AsyncWrite for Metered {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.tcp).poll_write(cx, buf);
        self.blocked.note(&written);
        written
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let written = Pin::new(&mut self.tcp).poll_write_vectored(cx, bufs);
        self.blocked.note(&written);
        written
    }

    fn is_write_vectored(&self) -> bool {
        self.tcp.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.tcp).poll_shutdown(cx)
    }
}
