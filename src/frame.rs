//! Telegram framing of the Stiebel Eltron / Tecalor service interface.
//!
//! A telegram looks like this on the wire:
//!
//! ```text
//! 01 <status> <checksum> <payload...> 10 03
//! ```
//!
//! * `status` is `00` for a read and `80` for a write. In answers the heat pump
//!   reports errors here (`01`..`04`).
//! * `checksum` is the 8-bit sum of the header and the payload.
//! * Inside checksum and payload every `10` is doubled and every `2B` is followed by `18`.

use thiserror::Error;

pub const STX: u8 = 0x02;
pub const ETX: u8 = 0x03;
pub const DLE: u8 = 0x10;
pub const NAK: u8 = 0x15;
const SOH: u8 = 0x01;
const ESC_2B: u8 = 0x2B;
const ESC_2B_FILL: u8 = 0x18;

pub const STATUS_GET: u8 = 0x00;
pub const STATUS_SET: u8 = 0x80;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FrameError {
    #[error("telegram too short: {0}")]
    TooShort(String),
    #[error("checksum mismatch: expected {expected:02X}, got {got:02X}")]
    Checksum { expected: u8, got: u8 },
    #[error("heat pump reports a timing issue (status 01)")]
    Timing,
    #[error("heat pump reports a checksum error in our request (status 02)")]
    RequestChecksum,
    #[error("heat pump does not know this command (status 03)")]
    UnknownCommand,
    #[error("heat pump does not know this register (status 04)")]
    UnknownRegister,
    #[error("unexpected telegram status {0:02X}")]
    UnknownStatus(u8),
}

impl FrameError {
    /// The heat pump understood us but does not have this register.
    pub fn is_unsupported(&self) -> bool {
        matches!(self, Self::UnknownCommand | Self::UnknownRegister)
    }
}

/// 8-bit sum over header and payload.
pub fn checksum(status: u8, payload: &[u8]) -> u8 {
    payload
        .iter()
        .fold(SOH.wrapping_add(status), |sum, b| sum.wrapping_add(*b))
}

/// Builds a complete telegram for `payload` (register address, plus data when writing).
pub fn encode(status: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 8);
    out.push(SOH);
    out.push(status);
    let mut push_escaped = |b: u8| {
        out.push(b);
        match b {
            DLE => out.push(DLE),
            ESC_2B => out.push(ESC_2B_FILL),
            _ => {}
        }
    };
    push_escaped(checksum(status, payload));
    for b in payload {
        push_escaped(*b);
    }
    out.push(DLE);
    out.push(ETX);
    out
}

/// Returns the length of the first complete telegram in `buf` (up to and including `10 03`).
pub fn find_end(buf: &[u8]) -> Option<usize> {
    let mut i = 0;
    while i + 1 < buf.len() {
        if buf[i] == DLE {
            match buf[i + 1] {
                ETX => return Some(i + 2),
                DLE => i += 2,
                _ => i += 1,
            }
        } else {
            i += 1;
        }
    }
    None
}

fn unescape(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len());
    let mut i = 0;
    while i < body.len() {
        let b = body[i];
        out.push(b);
        let next = body.get(i + 1).copied();
        if (b == DLE && next == Some(DLE)) || (b == ESC_2B && next == Some(ESC_2B_FILL)) {
            i += 1;
        }
        i += 1;
    }
    out
}

/// A decoded telegram.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Telegram {
    pub status: u8,
    /// Checksum byte followed by the payload. The register layouts count their
    /// positions from the checksum, so it is kept in front.
    pub message: Vec<u8>,
}

impl Telegram {
    pub fn payload(&self) -> &[u8] {
        &self.message[1..]
    }
}

/// Decodes a raw telegram (`01 .. 10 03`) without judging its status.
pub fn decode_raw(raw: &[u8]) -> Result<Telegram, FrameError> {
    let body = raw.strip_suffix(&[DLE, ETX]).unwrap_or(raw);
    let body = unescape(body);
    if body.len() < 3 || body[0] != SOH {
        return Err(FrameError::TooShort(hex(raw)));
    }
    Ok(Telegram {
        status: body[1],
        message: body[2..].to_vec(),
    })
}

/// Decodes an answer of the heat pump and turns error statuses into errors.
pub fn decode_answer(raw: &[u8]) -> Result<Telegram, FrameError> {
    let telegram = decode_raw(raw)?;
    match telegram.status {
        STATUS_GET => {
            let expected = checksum(STATUS_GET, telegram.payload());
            let got = telegram.message[0];
            if expected != got {
                return Err(FrameError::Checksum { expected, got });
            }
            Ok(telegram)
        }
        STATUS_SET => Ok(telegram),
        0x01 => Err(FrameError::Timing),
        0x02 => Err(FrameError::RequestChecksum),
        0x03 => Err(FrameError::UnknownCommand),
        0x04 => Err(FrameError::UnknownRegister),
        other => Err(FrameError::UnknownStatus(other)),
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

pub fn parse_hex(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    if text.is_empty() || !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_the_classic_global_status_request() {
        // Known from Robert Penz' protocol notes: reading register FB.
        assert_eq!(
            encode(STATUS_GET, &[0xFB]),
            [0x01, 0x00, 0xFC, 0xFB, 0x10, 0x03]
        );
    }

    #[test]
    fn escapes_dle_and_2b() {
        // Payload 0A 05 (sum 0x10 with the header) forces an escaped checksum.
        let frame = encode(STATUS_GET, &[0x0A, 0x05, 0x2B]);
        assert_eq!(
            frame,
            [0x01, 0x00, 0x3B, 0x0A, 0x05, 0x2B, 0x18, 0x10, 0x03]
        );
        let frame = encode(STATUS_GET, &[0x0A, 0x05]);
        assert_eq!(frame, [0x01, 0x00, 0x10, 0x10, 0x0A, 0x05, 0x10, 0x03]);
        assert_eq!(find_end(&frame), Some(frame.len()));
        let decoded = decode_answer(&frame).unwrap();
        assert_eq!(decoded.message, [0x10, 0x0A, 0x05]);
    }

    #[test]
    fn find_end_ignores_escaped_dle_before_etx_byte() {
        // Data byte 10 followed by data byte 03 is sent as 10 10 03 and is not the end.
        let frame = encode(STATUS_GET, &[0xFB, 0x10, 0x03, 0x07]);
        assert_eq!(find_end(&frame), Some(frame.len()));
        assert_eq!(find_end(&frame[..frame.len() - 1]), None);
    }

    #[test]
    fn decodes_fhem_sample_answer() {
        // Sample from the FHEM module: room temperature day HC1 = 23.0 degrees.
        let raw = parse_hex("0100F70B000500E61003").unwrap();
        let telegram = decode_answer(&raw).unwrap();
        assert_eq!(hex(&telegram.message), "F70B000500E6");
    }

    #[test]
    fn rejects_bad_checksum_and_error_status() {
        let raw = parse_hex("0100F60B000500E61003").unwrap();
        assert_eq!(
            decode_answer(&raw),
            Err(FrameError::Checksum {
                expected: 0xF7,
                got: 0xF6
            })
        );
        let raw = parse_hex("010304FB1003").unwrap();
        assert_eq!(decode_answer(&raw), Err(FrameError::UnknownCommand));
    }
}
