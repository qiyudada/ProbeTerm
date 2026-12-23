//! In-process ZMODEM sender (single file, CRC-16 binary headers), replacing the
//! old delegation to lrzsz `sz -b`.
//!
//! Flow: `rz\r` + ZRQINIT → ZRINIT; ZFILE (binary) + file-info subpacket →
//! ZRPOS; ZDATA + data subpackets (ZCRCG streaming, ZCRCW when the receiver
//! advertises a buffer size) → ZEOF → ZRINIT; ZFIN ↔ ZFIN; `OO`. A ZRPOS during
//! the data phase rewinds to the requested offset.

use std::time::{Duration, Instant};

use probex_domain::{ErrorCode, ProbeXError, Result};

use super::{crc16_ccitt, crc16_update, io_error, transfer_error, TransferIo, TransferOptions};

pub const ZPAD: u8 = b'*';
pub const ZDLE: u8 = 0x18;
pub const ZBIN: u8 = b'A';
pub const ZHEX: u8 = b'B';
pub const ZBIN32: u8 = b'C';

pub const ZRQINIT: u8 = 0;
pub const ZRINIT: u8 = 1;
pub const ZSINIT: u8 = 2;
pub const ZACK: u8 = 3;
pub const ZFILE: u8 = 4;
pub const ZSKIP: u8 = 5;
pub const ZNAK: u8 = 6;
pub const ZABORT: u8 = 7;
pub const ZFIN: u8 = 8;
pub const ZRPOS: u8 = 9;
pub const ZDATA: u8 = 10;
pub const ZEOF: u8 = 11;
pub const ZFERR: u8 = 12;
pub const ZCHALLENGE: u8 = 14;
pub const ZCAN: u8 = 16;

pub const ZCRCE: u8 = b'h';
pub const ZCRCG: u8 = b'i';
pub const ZCRCQ: u8 = b'j';
pub const ZCRCW: u8 = b'k';

/// ZFILE ZF0: binary transfer.
const ZCBIN: u8 = 1;
const SUBPACKET: usize = 1024;

/// A decoded ZMODEM header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub kind: u8,
    /// ZP0..ZP3 (== ZF3..ZF0).
    pub data: [u8; 4],
}

impl Header {
    pub fn pos(kind: u8, pos: u32) -> Self {
        Self {
            kind,
            data: pos.to_le_bytes(),
        }
    }
    pub fn flags(kind: u8, zf0: u8) -> Self {
        Self {
            kind,
            data: [0, 0, 0, zf0],
        }
    }
    pub fn position(&self) -> u32 {
        u32::from_le_bytes(self.data)
    }
    pub fn zf0(&self) -> u8 {
        self.data[3]
    }
}

fn needs_escape(byte: u8, previous: u8) -> bool {
    matches!(byte, ZDLE | 0x10 | 0x90 | 0x11 | 0x91 | 0x13 | 0x93)
        || ((byte & 0x7f) == b'\r' && (previous & 0x7f) == b'@')
}

/// ZDLE-escapes `data` onto `out` (`previous` tracks the `@CR` rule).
pub fn escape_into(out: &mut Vec<u8>, data: &[u8], previous: &mut u8) {
    for &byte in data {
        if needs_escape(byte, *previous) {
            out.push(ZDLE);
            out.push(byte ^ 0x40);
        } else {
            out.push(byte);
        }
        *previous = byte;
    }
}

/// `** ZDLE B` hex header with CRC-16, CR LF and (except ZACK/ZFIN) XON.
pub fn hex_header(header: Header) -> Vec<u8> {
    let mut raw = vec![header.kind];
    raw.extend_from_slice(&header.data);
    let crc = crc16_ccitt(&raw);
    raw.extend_from_slice(&crc.to_be_bytes());
    let mut out = vec![ZPAD, ZPAD, ZDLE, ZHEX];
    for byte in raw {
        out.extend_from_slice(format!("{byte:02x}").as_bytes());
    }
    out.extend_from_slice(b"\r\x8a");
    if header.kind != ZFIN && header.kind != ZACK {
        out.push(0x11);
    }
    out
}

/// `* ZDLE A` binary header with CRC-16.
pub fn bin_header(header: Header) -> Vec<u8> {
    let mut raw = vec![header.kind];
    raw.extend_from_slice(&header.data);
    let crc = crc16_ccitt(&raw);
    raw.extend_from_slice(&crc.to_be_bytes());
    let mut out = vec![ZPAD, ZDLE, ZBIN];
    let mut previous = 0;
    escape_into(&mut out, &raw, &mut previous);
    out
}

/// A data subpacket: escaped payload, `ZDLE end`, escaped CRC-16.
pub fn data_subpacket(payload: &[u8], end: u8) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 16);
    let mut previous = 0;
    escape_into(&mut out, payload, &mut previous);
    out.push(ZDLE);
    out.push(end);
    let crc = crc16_update(crc16_update(0, payload), &[end]);
    escape_into(&mut out, &crc.to_be_bytes(), &mut previous);
    if end == ZCRCW {
        out.push(0x11);
    }
    out
}

/// ZFILE info: `name\0size mtime(octal) mode(octal) 0 files_left bytes_left\0`.
pub fn file_info(name: &str, size: u64, mtime: u64) -> Vec<u8> {
    let mut info = name.as_bytes().to_vec();
    info.push(0);
    info.extend_from_slice(format!("{size} {mtime:o} 100644 0 1 {size}").as_bytes());
    info.push(0);
    info
}

/// Incremental parser for headers sent by the receiver.
#[derive(Debug, Default)]
pub struct HeaderReader {
    buf: Vec<u8>,
    can_run: usize,
}

impl HeaderReader {
    /// Feeds bytes; returns the first complete header, if any. Five consecutive
    /// CANs (a receiver abort) yield `ZCAN`.
    pub fn push(&mut self, bytes: &[u8]) -> Option<Header> {
        for &byte in bytes {
            if byte == ZDLE {
                self.can_run += 1;
                if self.can_run >= 5 {
                    self.buf.clear();
                    self.can_run = 0;
                    return Some(Header::pos(ZCAN, 0));
                }
            } else {
                self.can_run = 0;
            }
            self.buf.push(byte);
        }
        self.parse()
    }

    fn parse(&mut self) -> Option<Header> {
        loop {
            let start = self.buf.iter().position(|b| *b == ZPAD)?;
            self.buf.drain(..start);
            let mut i = 0;
            while i < self.buf.len() && self.buf[i] == ZPAD {
                i += 1;
            }
            if i + 2 > self.buf.len() {
                return None;
            }
            if self.buf[i] != ZDLE {
                self.buf.drain(..i);
                continue;
            }
            let format = self.buf[i + 1];
            let body_start = i + 2;
            let parsed = match format {
                ZHEX => self.parse_hex(body_start),
                ZBIN => self.parse_bin(body_start, 2),
                ZBIN32 => self.parse_bin(body_start, 4),
                _ => Err(()),
            };
            match parsed {
                Ok(Some((header, consumed))) => {
                    self.buf.drain(..consumed);
                    return Some(header);
                }
                Ok(None) => return None,
                Err(()) => {
                    self.buf.drain(..i.max(1));
                }
            }
        }
    }

    fn parse_hex(&self, at: usize) -> std::result::Result<Option<(Header, usize)>, ()> {
        if self.buf.len() < at + 14 {
            return Ok(None);
        }
        let text = std::str::from_utf8(&self.buf[at..at + 14]).map_err(|_| ())?;
        let mut raw = [0u8; 7];
        for (index, slot) in raw.iter_mut().enumerate() {
            *slot = u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).map_err(|_| ())?;
        }
        if crc16_ccitt(&raw[..5]) != u16::from_be_bytes([raw[5], raw[6]]) {
            return Err(());
        }
        Ok(Some((
            Header {
                kind: raw[0],
                data: [raw[1], raw[2], raw[3], raw[4]],
            },
            at + 14,
        )))
    }

    fn parse_bin(
        &self,
        at: usize,
        crc_len: usize,
    ) -> std::result::Result<Option<(Header, usize)>, ()> {
        let mut raw = Vec::with_capacity(5 + crc_len);
        let mut index = at;
        while raw.len() < 5 + crc_len {
            let Some(&byte) = self.buf.get(index) else {
                return Ok(None);
            };
            if byte == ZDLE {
                let Some(&next) = self.buf.get(index + 1) else {
                    return Ok(None);
                };
                raw.push(next ^ 0x40);
                index += 2;
            } else {
                raw.push(byte);
                index += 1;
            }
        }
        if crc_len == 2 && crc16_ccitt(&raw[..5]) != u16::from_be_bytes([raw[5], raw[6]]) {
            return Err(());
        }
        Ok(Some((
            Header {
                kind: raw[0],
                data: [raw[1], raw[2], raw[3], raw[4]],
            },
            index,
        )))
    }
}

struct Link<'a> {
    io: &'a mut dyn TransferIo,
    reader: HeaderReader,
    options: &'a TransferOptions,
}

impl Link<'_> {
    fn send(&mut self, bytes: &[u8]) -> Result<()> {
        self.io.write_all_bytes(bytes).map_err(io_error)?;
        self.io.flush_bytes().map_err(io_error)
    }

    fn poll(&mut self, timeout: Duration) -> Result<Option<Header>> {
        let deadline = Instant::now() + timeout;
        let mut buf = [0u8; 256];
        loop {
            self.options.cancel.check()?;
            let wait = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(200));
            let n = self.io.read_timeout(&mut buf, wait).map_err(io_error)?;
            if let Some(header) = self.reader.push(&buf[..n]) {
                if header.kind == ZCAN || header.kind == ZABORT || header.kind == ZFERR {
                    return Err(ProbeXError::new(
                        ErrorCode::Cancelled,
                        "Transfer cancelled by receiver",
                    ));
                }
                return Ok(Some(header));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
        }
    }

    fn abort(&mut self) {
        let mut cancel = vec![ZDLE; 8];
        cancel.extend_from_slice(&[0x08; 8]);
        let _ = self.send(&cancel);
    }
}

/// Sends one file over ZMODEM; returns the payload size.
pub fn send(
    io: &mut dyn TransferIo,
    name: &str,
    mtime: u64,
    data: &[u8],
    options: &TransferOptions,
) -> Result<u64> {
    let mut link = Link {
        io,
        reader: HeaderReader::default(),
        options,
    };
    let result = run(&mut link, name, mtime, data);
    if let Err(err) = &result {
        if err.code != ErrorCode::Cancelled || options.cancel.is_cancelled() {
            link.abort();
        }
    }
    result
}

fn run(link: &mut Link<'_>, name: &str, mtime: u64, data: &[u8]) -> Result<u64> {
    let options = link.options;
    let total = data.len() as u64;
    if total > u32::MAX as u64 {
        return Err(ProbeXError::bad_request("ZMODEM: file larger than 4 GiB"));
    }
    let step = options.ack_timeout;

    // Handshake: ZRQINIT until the receiver answers ZRINIT.
    let deadline = Instant::now() + options.handshake_timeout;
    let mut first = true;
    let rx_buffer = loop {
        let mut hello = if first { b"rz\r".to_vec() } else { Vec::new() };
        first = false;
        hello.extend(hex_header(Header::pos(ZRQINIT, 0)));
        link.send(&hello)?;
        match link.poll(step.min(Duration::from_secs(2)))? {
            Some(h) if h.kind == ZRINIT => break u16::from_le_bytes([h.data[0], h.data[1]]),
            Some(h) if h.kind == ZCHALLENGE => link.send(&hex_header(Header {
                kind: ZACK,
                data: h.data,
            }))?,
            _ => {}
        }
        if Instant::now() >= deadline {
            return Err(ProbeXError::new(
                ErrorCode::Timeout,
                "Timed out waiting for receiver handshake",
            ));
        }
    };

    // ZFILE → ZRPOS.
    let info = file_info(name, total, mtime);
    let mut start = None;
    for _ in 0..options.retry_limit.max(1) {
        let mut frame = bin_header(Header::flags(ZFILE, ZCBIN));
        frame.extend(data_subpacket(&info, ZCRCW));
        link.send(&frame)?;
        match link.poll(step)? {
            Some(h) if h.kind == ZRPOS => {
                start = Some(h.position());
                break;
            }
            Some(h) if h.kind == ZSKIP => {
                return Err(transfer_error("ZMODEM receiver skipped the file"));
            }
            _ => {}
        }
    }
    let Some(mut pos) = start else {
        return Err(transfer_error("ZMODEM receiver did not accept the file"));
    };

    // Data phase, restarting at every ZRPOS.
    let window = if rx_buffer == 0 {
        usize::MAX
    } else {
        (rx_buffer as usize / SUBPACKET).max(1)
    };
    let mut retries = 0;
    'data: loop {
        if pos as u64 > total {
            pos = total as u32;
        }
        let mut frame = bin_header(Header::pos(ZDATA, pos));
        let mut in_window = 0usize;
        loop {
            options.cancel.check()?;
            let offset = pos as usize;
            let end_offset = (offset + SUBPACKET).min(data.len());
            let last = end_offset == data.len();
            in_window += 1;
            let end = if last {
                ZCRCE
            } else if in_window >= window {
                ZCRCW
            } else {
                ZCRCG
            };
            frame.extend(data_subpacket(&data[offset..end_offset], end));
            link.send(&frame)?;
            frame.clear();
            pos = end_offset as u32;
            options.emit(pos as u64, total, "zmodem");
            if last {
                break;
            }
            if end == ZCRCW {
                in_window = 0;
                match link.poll(step)? {
                    Some(h) if h.kind == ZACK => {
                        frame = bin_header(Header::pos(ZDATA, pos));
                        continue;
                    }
                    Some(h) if h.kind == ZRPOS => {
                        pos = h.position();
                        retries += 1;
                        if retries > options.retry_limit {
                            return Err(transfer_error("ZMODEM: too many retransmissions"));
                        }
                        continue 'data;
                    }
                    _ => return Err(transfer_error("ZMODEM receiver did not ACK data")),
                }
            }
            // Streaming: react to an out-of-band ZRPOS without waiting.
            if let Some(h) = link.poll(Duration::ZERO)? {
                if h.kind == ZRPOS {
                    pos = h.position();
                    retries += 1;
                    if retries > options.retry_limit {
                        return Err(transfer_error("ZMODEM: too many retransmissions"));
                    }
                    continue 'data;
                }
            }
        }

        // ZEOF → ZRINIT (or ZRPOS to resend).
        for _ in 0..options.retry_limit.max(1) {
            link.send(&bin_header(Header::pos(ZEOF, total as u32)))?;
            match link.poll(step)? {
                Some(h) if h.kind == ZRINIT => break 'data,
                Some(h) if h.kind == ZRPOS => {
                    pos = h.position();
                    retries += 1;
                    if retries > options.retry_limit {
                        return Err(transfer_error("ZMODEM: too many retransmissions"));
                    }
                    continue 'data;
                }
                _ => {}
            }
        }
        return Err(transfer_error(
            "ZMODEM receiver did not confirm end of file",
        ));
    }

    // Session end.
    for _ in 0..options.retry_limit.max(1) {
        link.send(&hex_header(Header::pos(ZFIN, 0)))?;
        if let Some(h) = link.poll(step)? {
            if h.kind == ZFIN {
                link.send(b"OO")?;
                return Ok(total);
            }
        }
    }
    Err(transfer_error("ZMODEM receiver did not finish the session"))
}

#[cfg(test)]
mod tests {
    use super::super::tests::FakeIo;
    use super::super::TransferProtocol;
    use super::*;

    fn opts() -> TransferOptions {
        TransferOptions {
            protocol: TransferProtocol::Zmodem,
            handshake_timeout: Duration::from_millis(300),
            ack_timeout: Duration::from_millis(100),
            ..Default::default()
        }
    }

    #[test]
    fn hex_header_round_trips() {
        let header = Header::pos(ZRPOS, 0x0102_0304);
        let bytes = hex_header(header);
        assert!(bytes.starts_with(b"**\x18B09"));
        let mut reader = HeaderReader::default();
        assert_eq!(reader.push(&bytes), Some(header));
    }

    #[test]
    fn bin_header_escapes_and_round_trips() {
        let header = Header::pos(ZDATA, 0x1811_1310);
        let bytes = bin_header(header);
        assert!(!bytes[3..].contains(&0x11));
        let mut reader = HeaderReader::default();
        for byte in &bytes[..bytes.len() - 1] {
            assert_eq!(reader.push(&[*byte]), None);
        }
        assert_eq!(reader.push(&bytes[bytes.len() - 1..]), Some(header));
    }

    #[test]
    fn subpacket_escapes_control_bytes() {
        let packet = data_subpacket(&[0x18, 0x11, b'@', b'\r', b'a'], ZCRCE);
        assert_eq!(
            &packet[..7],
            &[ZDLE, 0x58, ZDLE, 0x51, b'@', ZDLE, b'\r' ^ 0x40]
        );
        assert_eq!(&packet[7..10], &[b'a', ZDLE, ZCRCE]);
    }

    #[test]
    fn receiver_abort_is_detected() {
        let mut reader = HeaderReader::default();
        assert_eq!(reader.push(&[ZDLE; 5]).map(|h| h.kind), Some(ZCAN));
    }

    #[test]
    fn scripted_receiver_completes_transfer() {
        let zrinit = hex_header(Header::flags(ZRINIT, 0x23));
        let zrpos = hex_header(Header::pos(ZRPOS, 0));
        let zfin = hex_header(Header::pos(ZFIN, 0));
        let mut io = FakeIo::new(&[&zrinit, &zrpos, &[], &[], &zrinit, &zfin]);
        let payload = vec![0x18u8; 2500];
        let sent = send(&mut io, "f.bin", 0, &payload, &opts()).unwrap();
        assert_eq!(sent, 2500);
        let all: Vec<u8> = io.writes.concat();
        assert!(all.starts_with(b"rz\r**\x18B00"));
        assert!(all.ends_with(b"OO"));
        let zfile = bin_header(Header::flags(ZFILE, ZCBIN));
        assert!(all.windows(zfile.len()).any(|w| w == zfile.as_slice()));
    }

    #[test]
    fn missing_receiver_times_out() {
        let mut io = FakeIo::default();
        let err = send(&mut io, "f", 0, b"x", &opts()).unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
    }
}
