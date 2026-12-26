//! The request/answer handshake on top of the framing.
//!
//! ```text
//! we:   02                      "may I?"
//! pump: 10                      "go ahead"
//! we:   01 00 cs <register> 10 03
//! pump: 10 02                   "got it, I have an answer"
//! we:   10                      "send it"
//! pump: 01 00 cs <register> <data> 10 03
//! we:   10                      "thanks"
//! ```

use std::time::Duration;

use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::{Instant, timeout_at};
use tracing::trace;

use crate::frame::{self, DLE, FrameError, NAK, STX, Telegram};

/// Anything we can talk to: a serial port, a TCP socket or the simulator.
pub trait Transport: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Transport for T {}

#[derive(Debug, Error)]
pub enum LinkError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("connection closed by the other side")]
    Closed,
    #[error("no answer from the heat pump while {0}")]
    Timeout(&'static str),
    #[error("heat pump refused (NAK) while {0}")]
    Nak(&'static str),
    #[error("unexpected bytes {got} while {step}")]
    Unexpected { step: &'static str, got: String },
    #[error(transparent)]
    Frame(#[from] FrameError),
}

impl LinkError {
    /// The connection itself is broken and has to be reopened.
    pub fn is_fatal(&self) -> bool {
        matches!(self, Self::Io(_) | Self::Closed)
    }
}

pub struct Link {
    io: Box<dyn Transport>,
    timeout: Duration,
    buf: Vec<u8>,
}

impl Link {
    pub fn new(io: Box<dyn Transport>, timeout: Duration) -> Self {
        Self {
            io,
            timeout,
            buf: Vec::with_capacity(256),
        }
    }

    /// Sends one telegram and returns the decoded answer.
    pub async fn request(&mut self, telegram: &[u8]) -> Result<Telegram, LinkError> {
        self.drain().await?;

        self.io.write_all(&[STX]).await?;
        self.io.flush().await?;
        let step = "waiting for permission to send";
        self.read_until(step, |buf| (!buf.is_empty()).then_some(1))
            .await?;
        match self.buf[0] {
            DLE => {}
            NAK => return Err(LinkError::Nak(step)),
            _ => return Err(self.unexpected(step)),
        }
        self.buf.clear();

        trace!(telegram = %frame::hex(telegram), "sending");
        self.io.write_all(telegram).await?;
        self.io.flush().await?;
        let step = "waiting for the acknowledgement";
        // Usually "10 02", sometimes "10", a pause, "02", sometimes only "02".
        let end = self
            .read_until(step, |buf| {
                buf.iter()
                    .position(|b| *b == STX || *b == NAK)
                    .map(|i| i + 1)
            })
            .await?;
        if self.buf[end - 1] == NAK {
            return Err(LinkError::Nak(step));
        }
        if self.buf[..end - 1].iter().any(|b| *b != DLE) {
            return Err(self.unexpected(step));
        }
        self.buf.drain(..end);

        self.io.write_all(&[DLE]).await?;
        self.io.flush().await?;
        let step = "waiting for the answer";
        let end = self.read_until(step, frame::find_end).await?;
        let raw: Vec<u8> = self.buf.drain(..end).collect();
        self.io.write_all(&[DLE]).await?;
        self.io.flush().await?;
        trace!(telegram = %frame::hex(&raw), "received");

        Ok(frame::decode_answer(&raw)?)
    }

    /// Reads until `done` reports how many bytes of the buffer form the awaited item.
    async fn read_until(
        &mut self,
        step: &'static str,
        done: impl Fn(&[u8]) -> Option<usize>,
    ) -> Result<usize, LinkError> {
        let deadline = Instant::now() + self.timeout;
        loop {
            if let Some(end) = done(&self.buf) {
                return Ok(end);
            }
            let mut chunk = [0u8; 256];
            match timeout_at(deadline, self.io.read(&mut chunk)).await {
                Err(_) => return Err(LinkError::Timeout(step)),
                Ok(Ok(0)) => return Err(LinkError::Closed),
                Ok(Ok(n)) => self.buf.extend_from_slice(&chunk[..n]),
                Ok(Err(e)) => return Err(e.into()),
            }
        }
    }

    /// Throws away whatever is left over from a previous, failed exchange.
    async fn drain(&mut self) -> Result<(), LinkError> {
        self.buf.clear();
        let mut chunk = [0u8; 256];
        // A line that never falls silent must not hold us here forever.
        let give_up = Instant::now() + Duration::from_millis(250);
        while Instant::now() < give_up {
            let deadline = Instant::now() + Duration::from_millis(5);
            match timeout_at(deadline, self.io.read(&mut chunk)).await {
                Err(_) => return Ok(()),
                Ok(Ok(0)) => return Err(LinkError::Closed),
                Ok(Ok(_)) => continue,
                Ok(Err(e)) => return Err(e.into()),
            }
        }
        Ok(())
    }

    fn unexpected(&mut self, step: &'static str) -> LinkError {
        let got = frame::hex(&self.buf);
        self.buf.clear();
        LinkError::Unexpected { step, got }
    }
}
