// SPDX-License-Identifier: MPL-2.0
use std::future::Future;
use std::io;
#[cfg(test)]
use std::sync::Arc;
use std::time::Duration;

use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::TlsConnector;

use super::tls::Tls;
use super::{Error, MAX_MESSAGE, Result, Security, Server, Trust};

trait Stream: AsyncRead + AsyncWrite + Send + Sync + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Sync + Unpin> Stream for T {}

enum Transport {
    Plain(TcpStream),
    Tls(Box<dyn Stream>),
    Closed,
}

/// A connection read by lines and by counts. No wait on the server outlasts
/// the timeout, which starts over whenever something arrives.
pub struct Connection {
    transport: Transport,
    buffer: Vec<u8>,
    /// Read up to here; the rest of `buffer` is waiting.
    start: usize,
    host: String,
    port: u16,
    trust: Trust,
    timeout: Duration,
    #[cfg(test)]
    verifier: Option<Arc<dyn rustls::client::danger::ServerCertVerifier>>,
}

impl Connection {
    /// For STARTTLS this connects in cleartext; call `start_tls` when the
    /// protocol has negotiated it.
    pub async fn open(server: &Server, timeout: Duration) -> Result<Self> {
        let mut connection = Self::new(server, timeout);
        connection.connect(server.security).await?;
        Ok(connection)
    }

    fn new(server: &Server, timeout: Duration) -> Self {
        Connection {
            transport: Transport::Closed,
            buffer: Vec::new(),
            start: 0,
            host: server.host.clone(),
            port: server.port,
            trust: server.trust.clone(),
            timeout,
            #[cfg(test)]
            verifier: None,
        }
    }

    /// As `open`, with a verifier in place of the system's.
    #[cfg(test)]
    pub async fn open_with(
        server: &Server,
        timeout: Duration,
        verifier: Arc<dyn rustls::client::danger::ServerCertVerifier>,
    ) -> Result<Self> {
        let mut connection = Self::new(server, timeout);
        connection.verifier = Some(verifier);
        connection.connect(server.security).await?;
        Ok(connection)
    }

    async fn connect(&mut self, security: Security) -> Result<()> {
        tracing::debug!(host = self.host, port = self.port, security = security.as_str(), "connecting");
        let tcp = self.limited(TcpStream::connect((self.host.as_str(), self.port))).await?;
        // Commands are small and each waits for its answer.
        let _ = tcp.set_nodelay(true);
        self.transport = Transport::Plain(tcp);
        if security == Security::Tls {
            self.start_tls().await?;
        }
        Ok(())
    }

    /// Anything received before is dropped: it was not protected, and someone
    /// on the path may have put it there to be read as if it had been.
    pub async fn start_tls(&mut self) -> Result<()> {
        self.buffer.clear();
        self.start = 0;
        let Transport::Plain(tcp) = std::mem::replace(&mut self.transport, Transport::Closed) else {
            return Err(self.closed());
        };
        #[cfg(test)]
        let tls = match self.verifier.clone() {
            Some(v) => Tls::with_verifier(&self.trust, v),
            None => Tls::new(&self.trust),
        };
        #[cfg(not(test))]
        let tls = Tls::new(&self.trust);
        let tls = tls.map_err(|e| self.io(io::Error::other(e)))?;
        let name = ServerName::try_from(self.host.clone()).map_err(|e| self.io(io::Error::other(e)))?;
        match self.limited(TlsConnector::from(tls.config.clone()).connect(name, tcp)).await {
            Ok(stream) => {
                self.transport = Transport::Tls(Box::new(stream));
                Ok(())
            }
            Err(e) => Err(match tls.refused(&self.host, self.port) {
                Some(info) => Error::Certificate(Box::new(info)),
                None => e,
            }),
        }
    }

    pub fn is_encrypted(&self) -> bool {
        matches!(self.transport, Transport::Tls(_))
    }

    /// The line without its ending.
    pub async fn read_line(&mut self) -> Result<Vec<u8>> {
        self.wait_for_line().await?;
        let waiting = &self.buffer[self.start..];
        let end = memchr::memchr(b'\n', waiting).unwrap_or(waiting.len());
        let line = &waiting[..end];
        let line = line.strip_suffix(b"\r").unwrap_or(line).to_vec();
        self.start += end + 1;
        Ok(line)
    }

    /// Waits until `read_line` would not have to. Dropping the future loses
    /// nothing, so this can be raced against other things.
    pub async fn wait_for_line(&mut self) -> Result<()> {
        self.wait_for_line_within(self.timeout).await
    }

    /// The same, giving the server another time to say something.
    pub async fn wait_for_line_within(&mut self, limit: Duration) -> Result<()> {
        let mut searched = self.start;
        while memchr::memchr(b'\n', &self.buffer[searched..]).is_none() {
            // Compacting moves what is left to the front.
            let unread = self.buffer.len() - self.start;
            self.fill(limit).await?;
            searched = self.start + unread;
            if self.buffer.len() - self.start > MAX_MESSAGE {
                return Err(Error::TooLarge);
            }
        }
        Ok(())
    }

    pub async fn read(&mut self, count: usize) -> Result<Vec<u8>> {
        // The server names the count: believe it only as data arrives.
        if count > MAX_MESSAGE {
            return Err(Error::TooLarge);
        }
        while self.buffer.len() - self.start < count {
            self.fill(self.timeout).await?;
        }
        let out = self.buffer[self.start..self.start + count].to_vec();
        self.start += count;
        Ok(out)
    }

    async fn fill(&mut self, limit: Duration) -> Result<()> {
        self.buffer.drain(..self.start);
        self.start = 0;
        self.buffer.reserve(16 * 1024);
        let read = async {
            match &mut self.transport {
                Transport::Plain(s) => s.read_buf(&mut self.buffer).await,
                Transport::Tls(s) => s.read_buf(&mut self.buffer).await,
                Transport::Closed => Ok(0),
            }
        };
        match timeout(limit, read).await {
            Ok(Ok(0)) => Err(self.closed()),
            // Many servers skip TLS's goodbye.
            Ok(Err(e)) if e.kind() == io::ErrorKind::UnexpectedEof => Err(self.closed()),
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(self.io(e)),
            Err(_) => Err(Error::TimedOut { host: self.host.clone() }),
        }
    }

    pub async fn write(&mut self, data: &[u8]) -> Result<()> {
        // In pieces, so that the timeout is for each and not for the whole of
        // a large message.
        for piece in data.chunks(64 * 1024) {
            let write = async {
                match &mut self.transport {
                    Transport::Plain(s) => s.write_all(piece).await,
                    Transport::Tls(s) => s.write_all(piece).await,
                    Transport::Closed => Err(io::ErrorKind::NotConnected.into()),
                }
            };
            let written = timeout(self.timeout, write).await;
            self.outcome(written)?;
        }
        let flush = async {
            match &mut self.transport {
                Transport::Plain(s) => s.flush().await,
                Transport::Tls(s) => s.flush().await,
                Transport::Closed => Ok(()),
            }
        };
        let flushed = timeout(self.timeout, flush).await;
        self.outcome(flushed)
    }

    pub async fn write_line(&mut self, line: &str) -> Result<()> {
        self.write(format!("{line}\r\n").as_bytes()).await
    }

    /// Hangs up without waiting on the server.
    pub fn close(&mut self) {
        self.transport = Transport::Closed;
    }

    async fn limited<T>(&self, wait: impl Future<Output = io::Result<T>>) -> Result<T> {
        self.outcome(timeout(self.timeout, wait).await)
    }

    fn outcome<T>(&self, result: std::result::Result<io::Result<T>, tokio::time::error::Elapsed>) -> Result<T> {
        match result {
            Ok(result) => result.map_err(|e| self.io(e)),
            Err(_) => Err(Error::TimedOut { host: self.host.clone() }),
        }
    }

    fn io(&self, source: io::Error) -> Error {
        Error::Io { host: self.host.clone(), source }
    }

    fn closed(&self) -> Error {
        Error::Closed { host: self.host.clone() }
    }
}
