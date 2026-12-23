//! Serial file-transfer framing (port of `src/serial_transfer.py`): raw,
//! XMODEM, YMODEM and an in-process ZMODEM sender (the Python version shelled
//! out to lrzsz `sz`; this one needs no external tool).
//!
//! The protocols run over [`TransferIo`], a minimal blocking byte-stream trait
//! the serial engine implements (or wraps any `Read + Write` with
//! [`ReadWriteIo`]).

pub mod zmodem;

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use probex_domain::{ErrorCode, ProbeXError, Result};

use super::common::CancelFlag;

pub const SOH: u8 = 0x01;
pub const STX: u8 = 0x02;
pub const EOT: u8 = 0x04;
pub const ACK: u8 = 0x06;
pub const NAK: u8 = 0x15;
pub const CAN: u8 = 0x18;
pub const CRC_REQUEST: u8 = b'C';
pub const SUB: u8 = 0x1A;

/// Blocking byte stream a transfer runs over.
pub trait TransferIo {
    /// Reads up to `buf.len()` bytes, waiting at most about `timeout`.
    /// `Ok(0)` means nothing arrived in time.
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
    /// Writes every byte of `data`.
    fn write_all_bytes(&mut self, data: &[u8]) -> io::Result<()>;
    /// Flushes buffered output to the wire.
    fn flush_bytes(&mut self) -> io::Result<()>;
}

/// Adapts any `Read + Write` whose reads time out on their own (a serial port
/// with a read timeout, a socket with `set_read_timeout`, ...). `TimedOut`,
/// `WouldBlock` and `Interrupted` count as "nothing arrived".
#[derive(Debug)]
pub struct ReadWriteIo<T>(pub T);

impl<T: Read + Write> TransferIo for ReadWriteIo<T> {
    fn read_timeout(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        let deadline = Instant::now() + timeout;
        loop {
            match self.0.read(buf) {
                Ok(0) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(n) => return Ok(n),
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::TimedOut
                            | io::ErrorKind::WouldBlock
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    if Instant::now() >= deadline {
                        return Ok(0);
                    }
                }
                Err(err) => return Err(err),
            }
        }
    }

    fn write_all_bytes(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)
    }

    fn flush_bytes(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// Transfer protocol names accepted by `transfer-file --protocol`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferProtocol {
    Raw,
    Xmodem,
    Ymodem,
    Zmodem,
}

impl TransferProtocol {
    pub fn parse(value: &str) -> Result<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "raw" => Ok(Self::Raw),
            "xmodem" => Ok(Self::Xmodem),
            "ymodem" => Ok(Self::Ymodem),
            "zmodem" => Ok(Self::Zmodem),
            other => Err(ProbeXError::bad_request(format!(
                "Unsupported transfer protocol: {other}"
            ))),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Xmodem => "xmodem",
            Self::Ymodem => "ymodem",
            Self::Zmodem => "zmodem",
        }
    }
}

/// `(sent, total, stage)` progress callback.
pub type TransferProgressFn = Arc<dyn Fn(u64, u64, &str) + Send + Sync>;

/// Options of `send_file` (defaults match the Python keyword defaults).
#[derive(Clone)]
pub struct TransferOptions {
    pub protocol: TransferProtocol,
    pub chunk_size: usize,
    pub inter_chunk_delay: Duration,
    pub packet_size: usize,
    pub handshake_timeout: Duration,
    pub retry_limit: u32,
    /// How long to wait for each ACK (10 s in the Python version).
    pub ack_timeout: Duration,
    pub progress: Option<TransferProgressFn>,
    pub cancel: CancelFlag,
}

impl Default for TransferOptions {
    fn default() -> Self {
        Self {
            protocol: TransferProtocol::Raw,
            chunk_size: 1024,
            inter_chunk_delay: Duration::ZERO,
            packet_size: 1024,
            handshake_timeout: Duration::from_secs(60),
            retry_limit: 10,
            ack_timeout: Duration::from_secs(10),
            progress: None,
            cancel: CancelFlag::default(),
        }
    }
}

impl std::fmt::Debug for TransferOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransferOptions")
            .field("protocol", &self.protocol)
            .field("chunk_size", &self.chunk_size)
            .field("packet_size", &self.packet_size)
            .field("retry_limit", &self.retry_limit)
            .finish_non_exhaustive()
    }
}

impl TransferOptions {
    pub(crate) fn emit(&self, sent: u64, total: u64, stage: &str) {
        if let Some(progress) = &self.progress {
            progress(sent, total, stage);
        }
    }
}

/// Outcome of a completed transfer.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferResult {
    pub protocol: TransferProtocol,
    pub path: PathBuf,
    pub bytes_sent: u64,
    pub total_bytes: u64,
    pub elapsed: Duration,
}

pub(crate) fn transfer_error(message: impl Into<String>) -> ProbeXError {
    ProbeXError::new(ErrorCode::DeviceError, message)
}

pub(crate) fn cancelled_by_receiver() -> ProbeXError {
    ProbeXError::new(ErrorCode::Cancelled, "Transfer cancelled by receiver")
}

pub(crate) fn io_error(err: io::Error) -> ProbeXError {
    ProbeXError::new(ErrorCode::DeviceError, format!("Serial I/O failed: {err}"))
}

/// Sends a file with the chosen protocol.
pub fn send_file(
    io: &mut dyn TransferIo,
    path: &Path,
    options: &TransferOptions,
) -> Result<TransferResult> {
    let source = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    if !source.is_file() {
        return Err(ProbeXError::not_found(format!(
            "File not found: {}",
            source.display()
        )));
    }
    let data = std::fs::read(&source)?;
    let name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let mtime = std::fs::metadata(&source)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut result = send_bytes(io, &name, mtime, &data, options)?;
    result.path = source;
    Ok(result)
}

/// Sends an in-memory payload (`name`/`mtime` feed the Y/ZMODEM headers).
pub fn send_bytes(
    io: &mut dyn TransferIo,
    name: &str,
    mtime: u64,
    data: &[u8],
    options: &TransferOptions,
) -> Result<TransferResult> {
    let started = Instant::now();
    let sent = match options.protocol {
        TransferProtocol::Raw => send_raw(io, data, options)?,
        TransferProtocol::Xmodem => send_xmodem(io, data, options)?,
        TransferProtocol::Ymodem => send_ymodem(io, name, data, options)?,
        TransferProtocol::Zmodem => zmodem::send(io, name, mtime, data, options)?,
    };
    Ok(TransferResult {
        protocol: options.protocol,
        path: PathBuf::from(name),
        bytes_sent: sent,
        total_bytes: data.len() as u64,
        elapsed: started.elapsed(),
    })
}

fn send_raw(io: &mut dyn TransferIo, data: &[u8], options: &TransferOptions) -> Result<u64> {
    let total = data.len() as u64;
    let mut sent = 0u64;
    for chunk in data.chunks(options.chunk_size.max(1)) {
        options.cancel.check()?;
        io.write_all_bytes(chunk).map_err(io_error)?;
        io.flush_bytes().map_err(io_error)?;
        sent += chunk.len() as u64;
        options.emit(sent, total, "raw");
        if !options.inter_chunk_delay.is_zero() {
            std::thread::sleep(options.inter_chunk_delay);
        }
    }
    Ok(sent)
}

fn normalize_packet_size(packet_size: usize) -> Result<usize> {
    if packet_size != 128 && packet_size != 1024 {
        return Err(ProbeXError::bad_request(
            "X/YMODEM packet size must be 128 or 1024 bytes",
        ));
    }
    Ok(packet_size)
}

fn send_xmodem(io: &mut dyn TransferIo, data: &[u8], options: &TransferOptions) -> Result<u64> {
    let packet_size = normalize_packet_size(options.packet_size)?;
    let total = data.len() as u64;
    let use_crc = wait_for_receiver(io, options.handshake_timeout, &options.cancel)?;
    send_blocks(io, data, packet_size, use_crc, "xmodem", options)?;
    finish_modem_transfer(io, options)?;
    Ok(total)
}

fn send_ymodem(
    io: &mut dyn TransferIo,
    name: &str,
    data: &[u8],
    options: &TransferOptions,
) -> Result<u64> {
    let packet_size = normalize_packet_size(options.packet_size)?;
    let total = data.len() as u64;
    wait_for_receiver(io, options.handshake_timeout, &options.cancel)?;
    let header = ymodem_header(name, total)?;
    send_packet_with_retry(io, &build_packet(0, &header, true), options)?;
    expect_byte(
        io,
        CRC_REQUEST,
        options.handshake_timeout,
        "YMODEM receiver did not request file data",
        &options.cancel,
    )?;
    send_blocks(io, data, packet_size, true, "ymodem", options)?;
    finish_modem_transfer(io, options)?;
    wait_for_receiver(io, options.handshake_timeout, &options.cancel)?;
    send_packet_with_retry(io, &build_packet(0, &[0u8; 128], true), options)?;
    Ok(total)
}

/// Block 0 of YMODEM: `name\0size`, NUL-padded to 128 bytes.
pub fn ymodem_header(name: &str, total: u64) -> Result<Vec<u8>> {
    let ascii: String = name
        .chars()
        .map(|c| if c.is_ascii() { c } else { '?' })
        .collect();
    let mut header = format!("{ascii}\0{total}").into_bytes();
    if header.len() > 128 {
        return Err(ProbeXError::bad_request(
            "YMODEM filename header is too long",
        ));
    }
    header.resize(128, 0);
    Ok(header)
}

fn send_blocks(
    io: &mut dyn TransferIo,
    data: &[u8],
    packet_size: usize,
    use_crc: bool,
    label: &str,
    options: &TransferOptions,
) -> Result<()> {
    let total = data.len() as u64;
    let mut block_number: u8 = 1;
    let mut sent = 0u64;
    for chunk in data.chunks(packet_size) {
        options.cancel.check()?;
        let mut payload = chunk.to_vec();
        payload.resize(packet_size, SUB);
        send_packet_with_retry(io, &build_packet(block_number, &payload, use_crc), options)?;
        sent += chunk.len() as u64;
        options.emit(
            sent.min(total),
            total,
            &format!("{label} block {block_number}"),
        );
        block_number = block_number.wrapping_add(1);
    }
    Ok(())
}

/// `_build_packet`: STX for 1024-byte payloads, SOH otherwise; CRC16 or checksum.
pub fn build_packet(block_number: u8, payload: &[u8], use_crc: bool) -> Vec<u8> {
    let header = if payload.len() == 1024 { STX } else { SOH };
    let mut packet = Vec::with_capacity(payload.len() + 5);
    packet.extend_from_slice(&[header, block_number, 0xFF - block_number]);
    packet.extend_from_slice(payload);
    if use_crc {
        packet.extend_from_slice(&crc16_ccitt(payload).to_be_bytes());
    } else {
        let sum = payload.iter().fold(0u8, |acc, b| acc.wrapping_add(*b));
        packet.push(sum);
    }
    packet
}

/// CRC-16/XMODEM (poly 0x1021, init 0).
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    crc16_update(0, data)
}

pub(crate) fn crc16_update(mut crc: u16, data: &[u8]) -> u16 {
    for &byte in data {
        crc ^= (byte as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn read_control_byte(
    io: &mut dyn TransferIo,
    timeout: Duration,
    cancel: &CancelFlag,
) -> Result<Option<u8>> {
    let deadline = Instant::now() + timeout.max(Duration::from_millis(100));
    let mut buf = [0u8; 1];
    while Instant::now() < deadline {
        cancel.check()?;
        let wait = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(500));
        if io.read_timeout(&mut buf, wait).map_err(io_error)? == 1 {
            return Ok(Some(buf[0]));
        }
    }
    Ok(None)
}

/// Waits for `C` (CRC mode, `true`) or NAK (checksum mode, `false`).
fn wait_for_receiver(
    io: &mut dyn TransferIo,
    timeout: Duration,
    cancel: &CancelFlag,
) -> Result<bool> {
    let deadline = Instant::now() + timeout.max(Duration::from_millis(100));
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match read_control_byte(io, remaining.min(Duration::from_secs(1)), cancel)? {
            Some(CRC_REQUEST) => return Ok(true),
            Some(NAK) => return Ok(false),
            Some(CAN) => return Err(cancelled_by_receiver()),
            _ => {}
        }
    }
    Err(ProbeXError::new(
        ErrorCode::Timeout,
        "Timed out waiting for receiver handshake",
    ))
}

fn send_packet_with_retry(
    io: &mut dyn TransferIo,
    packet: &[u8],
    options: &TransferOptions,
) -> Result<()> {
    for _ in 0..options.retry_limit.max(1) {
        options.cancel.check()?;
        io.write_all_bytes(packet).map_err(io_error)?;
        io.flush_bytes().map_err(io_error)?;
        match read_control_byte(io, options.ack_timeout, &options.cancel)? {
            Some(ACK) => return Ok(()),
            Some(CAN) => return Err(cancelled_by_receiver()),
            _ => continue,
        }
    }
    Err(transfer_error("Receiver did not ACK packet"))
}

fn finish_modem_transfer(io: &mut dyn TransferIo, options: &TransferOptions) -> Result<()> {
    for _ in 0..options.retry_limit.max(1) {
        io.write_all_bytes(&[EOT]).map_err(io_error)?;
        io.flush_bytes().map_err(io_error)?;
        match read_control_byte(io, options.ack_timeout, &options.cancel)? {
            Some(ACK) => return Ok(()),
            Some(CAN) => return Err(cancelled_by_receiver()),
            _ => continue,
        }
    }
    Err(transfer_error("Receiver did not ACK end-of-transfer"))
}

fn expect_byte(
    io: &mut dyn TransferIo,
    expected: u8,
    timeout: Duration,
    message: &str,
    cancel: &CancelFlag,
) -> Result<()> {
    let deadline = Instant::now() + timeout.max(Duration::from_millis(100));
    while Instant::now() < deadline {
        match read_control_byte(io, Duration::from_millis(500), cancel)? {
            Some(value) if value == expected => return Ok(()),
            Some(CAN) => return Err(cancelled_by_receiver()),
            _ => {}
        }
    }
    Err(ProbeXError::new(ErrorCode::Timeout, message))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// `FakeTransferEngine` from test_serial_transfer.py.
    #[derive(Default)]
    pub(crate) struct FakeIo {
        pub reads: VecDeque<Vec<u8>>,
        pub writes: Vec<Vec<u8>>,
        pub flush_count: usize,
    }

    impl FakeIo {
        pub fn new(reads: &[&[u8]]) -> Self {
            Self {
                reads: reads.iter().map(|r| r.to_vec()).collect(),
                ..Default::default()
            }
        }
    }

    impl TransferIo for FakeIo {
        fn read_timeout(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
            let Some(mut data) = self.reads.pop_front() else {
                return Ok(0);
            };
            let n = data.len().min(buf.len());
            buf[..n].copy_from_slice(&data[..n]);
            if n < data.len() {
                self.reads.push_front(data.split_off(n));
            }
            Ok(n)
        }
        fn write_all_bytes(&mut self, data: &[u8]) -> io::Result<()> {
            self.writes.push(data.to_vec());
            Ok(())
        }
        fn flush_bytes(&mut self) -> io::Result<()> {
            self.flush_count += 1;
            Ok(())
        }
    }

    fn opts(protocol: TransferProtocol) -> TransferOptions {
        TransferOptions {
            protocol,
            handshake_timeout: Duration::from_millis(200),
            ack_timeout: Duration::from_millis(100),
            ..Default::default()
        }
    }

    #[test]
    fn raw_transfer_streams_file_chunks() {
        let mut io = FakeIo::default();
        let options = TransferOptions {
            chunk_size: 2,
            ..opts(TransferProtocol::Raw)
        };
        let result = send_bytes(&mut io, "payload.bin", 0, b"abcdef", &options).unwrap();
        assert_eq!(result.bytes_sent, 6);
        assert_eq!(
            io.writes,
            vec![b"ab".to_vec(), b"cd".to_vec(), b"ef".to_vec()]
        );
        assert_eq!(io.flush_count, 3);
    }

    #[test]
    fn xmodem_transfer_uses_crc_packets() {
        let mut io = FakeIo::new(&[b"C", b"\x06", b"\x06"]);
        let result = send_bytes(&mut io, "p", 0, b"abc", &opts(TransferProtocol::Xmodem)).unwrap();
        let packet = &io.writes[0];
        assert_eq!(result.bytes_sent, 3);
        assert_eq!(packet[0], 0x02);
        assert_eq!(&packet[1..3], b"\x01\xfe");
        assert_eq!(&packet[3..6], b"abc");
        assert!(packet[6..packet.len() - 2].iter().all(|b| *b == 0x1a));
        assert_eq!(packet[6..packet.len() - 2].len(), 1024 - 3);
        let crc = u16::from_be_bytes([packet[packet.len() - 2], packet[packet.len() - 1]]);
        assert_eq!(crc, crc16_ccitt(&packet[3..packet.len() - 2]));
        assert_eq!(io.writes.last().unwrap(), &vec![EOT]);
    }

    #[test]
    fn xmodem_transfer_supports_128_byte_packets() {
        let mut io = FakeIo::new(&[b"C", b"\x06", b"\x06"]);
        let options = TransferOptions {
            packet_size: 128,
            ..opts(TransferProtocol::Xmodem)
        };
        send_bytes(&mut io, "p", 0, b"abc", &options).unwrap();
        let packet = &io.writes[0];
        assert_eq!(packet[0], 0x01);
        assert_eq!(packet.len() - 5, 128);
    }

    #[test]
    fn xmodem_checksum_mode_and_retry_on_nak() {
        let mut io = FakeIo::new(&[&[NAK], &[NAK], &[ACK], &[ACK]]);
        let options = TransferOptions {
            packet_size: 128,
            ..opts(TransferProtocol::Xmodem)
        };
        send_bytes(&mut io, "p", 0, b"hi", &options).unwrap();
        assert_eq!(io.writes[0].len(), 3 + 128 + 1);
        assert_eq!(io.writes[0], io.writes[1]);
        let sum = (b'h' as u32 + b'i' as u32 + 126 * SUB as u32) as u8;
        assert_eq!(*io.writes[0].last().unwrap(), sum);
    }

    #[test]
    fn receiver_cancel_and_timeouts_are_reported() {
        let mut io = FakeIo::new(&[&[CAN]]);
        let err = send_bytes(&mut io, "p", 0, b"x", &opts(TransferProtocol::Xmodem)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        let mut io = FakeIo::default();
        let err = send_bytes(&mut io, "p", 0, b"x", &opts(TransferProtocol::Xmodem)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout);
        assert_eq!(err.message, "Timed out waiting for receiver handshake");
    }

    #[test]
    fn ymodem_sends_header_data_and_terminator() {
        let mut io = FakeIo::new(&[b"C", &[ACK], b"C", &[ACK], &[ACK], b"C", &[ACK]]);
        send_bytes(&mut io, "f.bin", 0, b"abc", &opts(TransferProtocol::Ymodem)).unwrap();
        let header = &io.writes[0];
        assert_eq!(header[0], SOH);
        assert_eq!(&header[1..3], &[0, 0xFF]);
        assert!(header[3..].starts_with(b"f.bin\x003\x00"));
        assert_eq!(io.writes[1][0], STX);
        assert_eq!(io.writes[2], vec![EOT]);
        let last = io.writes.last().unwrap();
        assert_eq!(last[0], SOH);
        assert!(last[3..131].iter().all(|b| *b == 0));
    }

    #[test]
    fn unsupported_protocol_and_packet_size_fail() {
        assert!(TransferProtocol::parse("kermit").is_err());
        let mut io = FakeIo::new(&[b"C"]);
        let options = TransferOptions {
            packet_size: 512,
            ..opts(TransferProtocol::Xmodem)
        };
        assert!(send_bytes(&mut io, "p", 0, b"x", &options).is_err());
    }

    #[test]
    fn crc16_known_vector() {
        assert_eq!(crc16_ccitt(b"123456789"), 0x31C3);
    }

    #[test]
    fn cancel_flag_stops_raw_transfer() {
        let mut io = FakeIo::default();
        let options = opts(TransferProtocol::Raw);
        options.cancel.cancel();
        let err = send_bytes(&mut io, "p", 0, b"abc", &options).unwrap_err();
        assert_eq!(err.code, ErrorCode::Cancelled);
        assert!(io.writes.is_empty());
    }
}
