// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal `no_std` D-Bus session-bus client over a Unix socket (SASL EXTERNAL + fixed buffers).

use core::ffi::{CStr, c_int, c_void};

use crate::x;

/// D-Bus message type: a method call.
pub const METHOD_CALL: u8 = 1;
/// D-Bus message type: a method return.
pub const METHOD_RETURN: u8 = 2;
/// D-Bus message type: an error reply.
pub const ERROR: u8 = 3;
/// D-Bus message type: a signal.
pub const SIGNAL: u8 = 4;

/// The message flag asking the receiver not to send a reply.
pub const FLAG_NO_REPLY_EXPECTED: u8 = 0x01;

// Header field codes from the D-Bus specification.
const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SENDER: u8 = 7;
const FIELD_SIGNATURE: u8 = 8;

const RX_CAP: usize = 4096;
/// Large enough for a `GetAll` carrying the three icon sizes, the tooltip
/// and every property, with no allocation at the reply site.
const TX_CAP: usize = 16384;
const ERROR_CAP: usize = 112;

/// A fixed-capacity error message.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Error {
    bytes: [u8; ERROR_CAP],
    len: usize,
}

impl Error {
    /// Copy `text` into a new error, truncating on a character boundary.
    pub fn new(text: &str) -> Error {
        let mut error = Error {
            bytes: [0; ERROR_CAP],
            len: 0,
        };
        error.append(text);
        error
    }

    /// Copy `prefix` before this error's text, adding `: ` between them.
    #[allow(dead_code)]
    pub fn prefixed(&self, prefix: &str) -> Error {
        let mut error = Error::new(prefix);
        if self.len > 0 {
            error.append(": ");
            error.append(self.as_str());
        }
        error
    }

    /// The message, always valid UTF-8.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("D-Bus error")
    }

    fn append(&mut self, text: &str) {
        let available = ERROR_CAP - self.len;
        let mut take = text.len().min(available);
        while take > 0 && !text.is_char_boundary(take) {
            take -= 1;
        }
        if take > 0 {
            self.bytes[self.len..self.len + take].copy_from_slice(&text.as_bytes()[..take]);
            self.len += take;
        }
    }
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl core::fmt::Debug for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_tuple("Error").field(&self.as_str()).finish()
    }
}

/// A little-endian D-Bus encoder writing into a caller's fixed buffer.
///
/// Alignment is measured from byte zero of the message; the encoder writes
/// whole messages from offset zero, so `len` is that offset at every step.
/// Once the buffer fills, the encoder marks itself overflowed and every
/// later write becomes a no-op; [`Encoder::finish`] reports it.
pub struct Encoder<'a> {
    buf: &'a mut [u8],
    len: usize,
    overflow: bool,
}

#[allow(dead_code)]
impl<'a> Encoder<'a> {
    /// A fresh encoder over `buf`.
    pub fn new(buf: &'a mut [u8]) -> Encoder<'a> {
        Encoder {
            buf,
            len: 0,
            overflow: false,
        }
    }

    /// The number of bytes written so far.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether nothing has been written yet.
    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The committed length, or an error if the buffer was too small.
    pub fn finish(self) -> Result<usize, Error> {
        if self.overflow {
            Err(Error::new("the D-Bus message did not fit its buffer"))
        } else {
            Ok(self.len)
        }
    }

    fn put(&mut self, data: &[u8]) {
        if self.overflow {
            return;
        }
        let Some(end) = self.len.checked_add(data.len()) else {
            self.overflow = true;
            return;
        };
        if end > self.buf.len() {
            self.overflow = true;
            return;
        }
        self.buf[self.len..end].copy_from_slice(data);
        self.len = end;
    }

    fn zeroes(&mut self, count: usize) {
        const ZERO: [u8; 8] = [0; 8];
        let mut left = count;
        while left > 0 {
            let chunk = left.min(ZERO.len());
            self.put(&ZERO[..chunk]);
            left -= chunk;
        }
    }

    /// Insert zero padding until the offset is a multiple of `n`.
    pub fn align(&mut self, n: usize) {
        if self.overflow || n <= 1 {
            return;
        }
        let remainder = self.len % n;
        if remainder != 0 {
            self.zeroes(n - remainder);
        }
    }

    /// Write a `BYTE`.
    pub fn u8(&mut self, value: u8) {
        self.put(&[value]);
    }

    /// Write a `BOOLEAN` (a `UINT32`, zero or one).
    pub fn bool(&mut self, value: bool) {
        self.u32(u32::from(value));
    }

    /// Write an `INT16`.
    pub fn i16(&mut self, value: i16) {
        self.align(2);
        self.put(&value.to_le_bytes());
    }

    /// Write a `UINT16`.
    pub fn u16(&mut self, value: u16) {
        self.align(2);
        self.put(&value.to_le_bytes());
    }

    /// Write an `INT32`.
    pub fn i32(&mut self, value: i32) {
        self.u32(value as u32);
    }

    /// Write a `UINT32`.
    pub fn u32(&mut self, value: u32) {
        self.align(4);
        self.put(&value.to_le_bytes());
    }

    /// Write an `INT64`.
    pub fn i64(&mut self, value: i64) {
        self.align(8);
        self.put(&value.to_le_bytes());
    }

    /// Write a `UINT64`.
    pub fn u64(&mut self, value: u64) {
        self.align(8);
        self.put(&value.to_le_bytes());
    }

    /// Write a `DOUBLE`.
    pub fn f64(&mut self, value: f64) {
        self.align(8);
        self.put(&value.to_le_bytes());
    }

    /// Write a `STRING`.
    pub fn string(&mut self, value: &str) {
        self.align(4);
        self.put(&(value.len() as u32).to_le_bytes());
        self.put(value.as_bytes());
        self.u8(0);
    }

    /// Write an `OBJECT_PATH` (a string on the wire).
    pub fn object_path(&mut self, value: &str) {
        self.string(value);
    }

    /// Write a `SIGNATURE` (a byte length, the bytes, and a NUL).
    pub fn signature(&mut self, value: &str) {
        let bytes = value.as_bytes();
        let len = bytes.len().min(255);
        self.u8(len as u8);
        self.put(&bytes[..len]);
        self.u8(0);
    }

    /// Write raw bytes with no alignment, for an already-shaped array body.
    pub fn blob(&mut self, data: &[u8]) {
        self.put(data);
    }

    /// Write an array whose length is patched once `body` has run.
    ///
    /// `elem_align` is the alignment of one element; the padding after the
    /// length prefix is not counted in the array's byte length.
    pub fn array(&mut self, elem_align: usize, body: impl FnOnce(&mut Encoder)) {
        self.align(4);
        let len_at = self.len;
        self.put(&0u32.to_le_bytes());
        self.align(elem_align);
        let start = self.len;
        body(self);
        let len = self.len.saturating_sub(start) as u32;
        self.patch_u32(len_at, len);
    }

    /// Write a STRUCT, aligned to eight.
    pub fn structure(&mut self, body: impl FnOnce(&mut Encoder)) {
        self.align(8);
        body(self);
    }

    /// Write a VARIANT: its signature then its aligned value.
    pub fn variant(&mut self, sig: &str, body: impl FnOnce(&mut Encoder)) {
        self.signature(sig);
        body(self);
    }

    fn patch_u32(&mut self, at: usize, value: u32) {
        if self.overflow || at + 4 > self.len {
            return;
        }
        self.buf[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
}

/// The alignment, in bytes, of a complete D-Bus type.
fn alignment_of(ty: &str) -> usize {
    match ty.as_bytes().first().copied().unwrap_or(0) {
        b'y' | b'g' | b'v' => 1,
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 1,
    }
}

/// The end of the first complete type in a signature starting at `start`.
fn type_end(bytes: &[u8], start: usize) -> Result<usize, Error> {
    let Some(&first) = bytes.get(start) else {
        return Err(Error::new("empty D-Bus signature"));
    };
    match first {
        b'y' | b'b' | b'n' | b'q' | b'i' | b'u' | b'x' | b't' | b'd' | b's' | b'o' | b'g'
        | b'h' | b'v' => Ok(start + 1),
        b'a' => type_end(bytes, start + 1),
        b'(' | b'{' => {
            let close = if first == b'(' { b')' } else { b'}' };
            let mut i = start + 1;
            loop {
                let Some(&byte) = bytes.get(i) else {
                    return Err(Error::new("unterminated D-Bus container type"));
                };
                if byte == close {
                    return Ok(i + 1);
                }
                i = type_end(bytes, i)?;
            }
        }
        _ => Err(Error::new("unsupported D-Bus type in signature")),
    }
}

/// Split the first complete type off a signature.
fn first_type(signature: &[u8]) -> Result<(&str, &[u8]), Error> {
    let end = type_end(signature, 0)?;
    let text = core::str::from_utf8(&signature[..end])
        .map_err(|_| Error::new("D-Bus signature is not text"))?;
    Ok((text, &signature[end..]))
}

/// Whether `signature` names exactly one complete D-Bus type.
fn is_one_type(signature: &str) -> bool {
    matches!(first_type(signature.as_bytes()), Ok((_, rest)) if rest.is_empty())
}

/// A cursor decoding D-Bus values out of a byte slice without allocating.
#[derive(Clone)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

#[allow(dead_code)]
impl<'a> Reader<'a> {
    /// Start at the beginning of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Reader<'a> {
        Reader { bytes, pos: 0 }
    }

    /// The current offset in the slice.
    #[allow(dead_code)]
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Bytes not consumed yet.
    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    /// Skip to a multiple of `n` bytes from the slice's start.
    pub fn align(&mut self, n: usize) -> Result<(), Error> {
        if n > 1 {
            let remainder = self.pos % n;
            if remainder != 0 {
                let next = self
                    .pos
                    .checked_add(n - remainder)
                    .ok_or_else(|| Error::new("D-Bus alignment overflow"))?;
                if next > self.bytes.len() {
                    return Err(Error::new("truncated D-Bus padding"));
                }
                self.pos = next;
            }
        }
        Ok(())
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::new("D-Bus value length overflow"))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| Error::new("truncated D-Bus value"))?;
        self.pos = end;
        Ok(slice)
    }

    fn fixed<const N: usize>(&mut self) -> Result<[u8; N], Error> {
        let slice = self.take(N)?;
        let mut out = [0u8; N];
        out.copy_from_slice(slice);
        Ok(out)
    }

    /// Read a `BYTE`.
    pub fn u8(&mut self) -> Result<u8, Error> {
        Ok(self.take(1)?[0])
    }

    /// Read a `BOOLEAN` (a `UINT32`).
    pub fn bool(&mut self) -> Result<bool, Error> {
        Ok(self.u32()? != 0)
    }

    /// Read an `INT16`.
    pub fn i16(&mut self) -> Result<i16, Error> {
        self.align(2)?;
        Ok(i16::from_le_bytes(self.fixed::<2>()?))
    }

    /// Read a `UINT16`.
    pub fn u16(&mut self) -> Result<u16, Error> {
        self.align(2)?;
        Ok(u16::from_le_bytes(self.fixed::<2>()?))
    }

    /// Read an `INT32`.
    pub fn i32(&mut self) -> Result<i32, Error> {
        Ok(self.u32()? as i32)
    }

    /// Read a `UINT32`.
    pub fn u32(&mut self) -> Result<u32, Error> {
        self.align(4)?;
        Ok(u32::from_le_bytes(self.fixed::<4>()?))
    }

    /// Read an `INT64`.
    pub fn i64(&mut self) -> Result<i64, Error> {
        self.align(8)?;
        Ok(i64::from_le_bytes(self.fixed::<8>()?))
    }

    /// Read a `UINT64`.
    pub fn u64(&mut self) -> Result<u64, Error> {
        self.align(8)?;
        Ok(u64::from_le_bytes(self.fixed::<8>()?))
    }

    /// Read a `DOUBLE`.
    pub fn f64(&mut self) -> Result<f64, Error> {
        self.align(8)?;
        Ok(f64::from_le_bytes(self.fixed::<8>()?))
    }

    /// Read a `STRING`.
    pub fn string(&mut self) -> Result<&'a str, Error> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        if self.u8()? != 0 {
            return Err(Error::new("D-Bus string is not NUL-terminated"));
        }
        core::str::from_utf8(bytes).map_err(|_| Error::new("D-Bus string is not UTF-8"))
    }

    /// Read an `OBJECT_PATH`.
    pub fn object_path(&mut self) -> Result<&'a str, Error> {
        self.string()
    }

    /// Read a `SIGNATURE`.
    pub fn signature(&mut self) -> Result<&'a str, Error> {
        let len = self.u8()? as usize;
        let bytes = self.take(len)?;
        if self.u8()? != 0 {
            return Err(Error::new("D-Bus signature is not NUL-terminated"));
        }
        core::str::from_utf8(bytes).map_err(|_| Error::new("D-Bus signature is not text"))
    }

    /// Read an array header and return its raw element bytes.
    ///
    /// `elem_align` is the element type's alignment; the padding after the
    /// length prefix is consumed but is not part of the returned slice.
    pub fn array_body(&mut self, elem_align: usize) -> Result<&'a [u8], Error> {
        let len = self.u32()? as usize;
        self.align(elem_align)?;
        self.take(len)
    }

    /// Read an `ai` into `out`, refusing more elements than it can hold.
    pub fn ints(&mut self, out: &mut [i32]) -> Result<usize, Error> {
        let body = self.array_body(4)?;
        if !body.len().is_multiple_of(4) {
            return Err(Error::new("D-Bus int array is not a multiple of four"));
        }
        let count = body.len() / 4;
        if count > out.len() {
            return Err(Error::new("D-Bus int array is too long"));
        }
        for (slot, chunk) in out.iter_mut().zip(body.as_chunks::<4>().0) {
            *slot = i32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        Ok(count)
    }

    /// Read an `as` into borrowed strings, refusing more names than fit.
    pub fn strings(&mut self, out: &mut [&'a str]) -> Result<usize, Error> {
        let body = self.array_body(4)?;
        let mut inner = Reader::new(body);
        let mut count = 0usize;
        while inner.remaining() > 0 {
            if count >= out.len() {
                return Err(Error::new("D-Bus string array is too long"));
            }
            out[count] = inner.string()?;
            count += 1;
        }
        Ok(count)
    }

    /// Read and discard a variant (`v`).
    pub fn skip_variant(&mut self) -> Result<(), Error> {
        let signature = self.signature()?;
        if !is_one_type(signature) {
            return Err(Error::new("D-Bus variant signature is not one type"));
        }
        self.skip_value(signature)
    }

    /// Read and discard one value of a complete D-Bus type.
    pub fn skip_value(&mut self, ty: &str) -> Result<(), Error> {
        let Some(&first) = ty.as_bytes().first() else {
            return Err(Error::new("empty D-Bus type"));
        };
        self.align(alignment_of(ty))?;
        match first {
            b'y' => {
                self.take(1)?;
            }
            b'b' | b'i' | b'u' | b'h' => {
                self.take(4)?;
            }
            b'n' | b'q' => {
                self.take(2)?;
            }
            b'x' | b't' | b'd' => {
                self.take(8)?;
            }
            b's' | b'o' => {
                let _ = self.string()?;
            }
            b'g' => {
                let _ = self.signature()?;
            }
            b'v' => self.skip_variant()?,
            b'a' => {
                let len = self.u32()? as usize;
                let elem = &ty[1..];
                if elem.is_empty() {
                    return Err(Error::new("D-Bus array has no element type"));
                }
                self.align(alignment_of(elem))?;
                self.take(len)?;
            }
            b'(' | b'{' => {
                let close = if first == b'(' { b')' } else { b'}' };
                if ty.as_bytes().last() != Some(&close) {
                    return Err(Error::new("unterminated D-Bus container"));
                }
                let mut rest = &ty.as_bytes()[1..ty.len() - 1];
                while !rest.is_empty() {
                    let (field, next) = first_type(rest)?;
                    self.skip_value(field)?;
                    rest = next;
                }
            }
            _ => return Err(Error::new("unsupported D-Bus type byte")),
        }
        Ok(())
    }
}

/// A parsed D-Bus message borrowing its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Message<'a> {
    /// One of [`METHOD_CALL`], [`METHOD_RETURN`], [`ERROR`] or [`SIGNAL`].
    pub kind: u8,
    /// The message flags byte.
    pub flags: u8,
    /// The sender's serial number.
    pub serial: u32,
    pub path: Option<&'a str>,
    pub interface: Option<&'a str>,
    pub member: Option<&'a str>,
    pub error_name: Option<&'a str>,
    pub reply_serial: Option<u32>,
    pub destination: Option<&'a str>,
    pub sender: Option<&'a str>,
    pub signature: Option<&'a str>,
    /// The raw body bytes, starting at the body's eight-aligned offset.
    pub body: &'a [u8],
}

impl<'a> Message<'a> {
    /// Whether the sender expects a reply or an error to this call.
    pub fn expects_reply(&self) -> bool {
        self.flags & FLAG_NO_REPLY_EXPECTED == 0
    }

    /// A reader over the message body.
    pub fn reader(&self) -> Reader<'a> {
        Reader::new(self.body)
    }

    /// An error message as one line, for logs and tray diagnostics.
    pub fn error_text(&self) -> Error {
        let name = self
            .error_name
            .unwrap_or("org.freedesktop.DBus.Error.Failed");
        match self.reader().string() {
            Ok(detail) if !detail.is_empty() => {
                let mut error = Error::new(name);
                error.append(": ");
                error.append(detail);
                error
            }
            _ => Error::new(name),
        }
    }
}

/// Align an offset up to a multiple of `n`.
fn align_up(value: usize, n: usize) -> usize {
    if n <= 1 || value.is_multiple_of(n) {
        value
    } else {
        value + (n - value % n)
    }
}

/// Parse one complete message from the front of `buf`.
///
/// `Ok(None)` means the buffer is a prefix of a message and more bytes are
/// needed; `Err` means the bytes are not a valid D-Bus message.
pub fn parse_message(buf: &[u8]) -> Result<Option<(Message<'_>, usize)>, Error> {
    if buf.len() < 16 {
        return Ok(None);
    }
    if buf[0] != b'l' {
        return Err(Error::new(
            "only little-endian D-Bus messages are supported",
        ));
    }
    let kind = buf[1];
    let flags = buf[2];
    let version = buf[3];
    if version != 1 {
        return Err(Error::new("unsupported D-Bus protocol version"));
    }
    let body_len = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]) as usize;
    let serial = u32::from_le_bytes([buf[8], buf[9], buf[10], buf[11]]);
    let fields_len = u32::from_le_bytes([buf[12], buf[13], buf[14], buf[15]]) as usize;
    let header_end = 16usize
        .checked_add(fields_len)
        .ok_or_else(|| Error::new("D-Bus header length overflow"))?;
    let body_start = align_up(header_end, 8);
    let total = body_start
        .checked_add(body_len)
        .ok_or_else(|| Error::new("D-Bus message length overflow"))?;
    if buf.len() < total {
        return Ok(None);
    }

    let mut message = Message {
        kind,
        flags,
        serial,
        path: None,
        interface: None,
        member: None,
        error_name: None,
        reply_serial: None,
        destination: None,
        sender: None,
        signature: None,
        body: &buf[body_start..total],
    };

    let mut reader = Reader::new(&buf[..total]);
    reader.pos = 16;
    while reader.pos < header_end {
        reader.align(8)?;
        if reader.pos >= header_end {
            break;
        }
        let code = reader.u8()?;
        let sig = reader.signature()?;
        match (code, sig) {
            (FIELD_PATH, "o") => message.path = Some(reader.object_path()?),
            (FIELD_INTERFACE, "s") => message.interface = Some(reader.string()?),
            (FIELD_MEMBER, "s") => message.member = Some(reader.string()?),
            (FIELD_ERROR_NAME, "s") => message.error_name = Some(reader.string()?),
            (FIELD_REPLY_SERIAL, "u") => message.reply_serial = Some(reader.u32()?),
            (FIELD_DESTINATION, "s") => message.destination = Some(reader.string()?),
            (FIELD_SENDER, "s") => message.sender = Some(reader.string()?),
            (FIELD_SIGNATURE, "g") => message.signature = Some(reader.signature()?),
            // Unknown fields are skipped as the specification asks.
            _ => reader.skip_value(sig)?,
        }
        if reader.pos > header_end {
            return Err(Error::new("D-Bus header field overran the header"));
        }
    }
    if reader.pos != header_end {
        return Err(Error::new("D-Bus header fields did not fill the header"));
    }
    Ok(Some((message, total)))
}

#[derive(Clone, Copy)]
enum FieldValue<'a> {
    Str(&'a str),
    ObjectPath(&'a str),
    U32(u32),
    Signature(&'a str),
}

#[derive(Clone, Copy)]
struct Field<'a> {
    code: u8,
    value: FieldValue<'a>,
}

fn encode_field(encoder: &mut Encoder, code: u8, value: FieldValue<'_>) {
    encoder.align(8);
    encoder.u8(code);
    match value {
        FieldValue::Str(text) => {
            encoder.signature("s");
            encoder.string(text);
        }
        FieldValue::ObjectPath(text) => {
            encoder.signature("o");
            encoder.object_path(text);
        }
        FieldValue::U32(number) => {
            encoder.signature("u");
            encoder.u32(number);
        }
        FieldValue::Signature(text) => {
            encoder.signature("g");
            encoder.signature(text);
        }
    }
}

fn encode_message(
    buf: &mut [u8],
    kind: u8,
    flags: u8,
    serial: u32,
    fields: &[Field<'_>],
    body_sig: &str,
    body: impl FnOnce(&mut Encoder),
) -> Result<usize, Error> {
    let mut encoder = Encoder::new(buf);
    encoder.u8(b'l');
    encoder.u8(kind);
    encoder.u8(flags);
    encoder.u8(1);
    encoder.u32(0); // body length, patched below
    encoder.u32(serial);
    let fields_len_at = encoder.len();
    encoder.u32(0); // header fields array length, patched below
    let fields_start = encoder.len();
    for field in fields {
        encode_field(&mut encoder, field.code, field.value);
    }
    if !body_sig.is_empty() {
        encode_field(
            &mut encoder,
            FIELD_SIGNATURE,
            FieldValue::Signature(body_sig),
        );
    }
    let fields_len = encoder.len().saturating_sub(fields_start) as u32;
    encoder.patch_u32(fields_len_at, fields_len);
    encoder.align(8);
    let body_start = encoder.len();
    body(&mut encoder);
    let body_len = encoder.len().saturating_sub(body_start) as u32;
    encoder.patch_u32(4, body_len);
    encoder.finish()
}

#[allow(clippy::too_many_arguments)]
fn encode_method_call(
    buf: &mut [u8],
    serial: u32,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    body_sig: &str,
    body: impl FnOnce(&mut Encoder),
) -> Result<usize, Error> {
    let fields = [
        Field {
            code: FIELD_PATH,
            value: FieldValue::ObjectPath(path),
        },
        Field {
            code: FIELD_INTERFACE,
            value: FieldValue::Str(interface),
        },
        Field {
            code: FIELD_MEMBER,
            value: FieldValue::Str(member),
        },
        Field {
            code: FIELD_DESTINATION,
            value: FieldValue::Str(destination),
        },
    ];
    encode_message(buf, METHOD_CALL, 0, serial, &fields, body_sig, body)
}

/// The session bus's name for this connection, copied into a fixed buffer.
#[derive(Clone, Copy)]
pub struct BusName {
    bytes: [u8; 64],
    len: usize,
}

impl BusName {
    /// The unique name, always valid UTF-8.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }
}

/// A Unix address the session bus may listen on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BusAddress {
    abstract_name: bool,
    bytes: [u8; 108],
    len: usize,
}

impl BusAddress {
    const EMPTY: BusAddress = BusAddress {
        abstract_name: false,
        bytes: [0; 108],
        len: 0,
    };

    fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

fn with_env<T>(name: &CStr, f: impl FnOnce(Option<&str>) -> T) -> T {
    let pointer = unsafe { x::getenv(name.as_ptr()) };
    if pointer.is_null() {
        return f(None);
    }
    let len = unsafe { x::strlen(pointer) };
    if len == 0 {
        return f(None);
    }
    let bytes = unsafe { core::slice::from_raw_parts(pointer.cast::<u8>(), len) };
    f(core::str::from_utf8(bytes).ok())
}

fn environment_copy(name: &CStr, out: &mut [u8]) -> Option<usize> {
    with_env(name, |value| {
        let bytes = value?.as_bytes();
        if bytes.len() > out.len() || bytes.contains(&0) {
            return None;
        }
        out[..bytes.len()].copy_from_slice(bytes);
        Some(bytes.len())
    })
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decode `%XX` escapes in a D-Bus address value into a fixed buffer.
fn percent_decode_into(value: &str, out: &mut [u8]) -> Option<usize> {
    let bytes = value.as_bytes();
    let mut len = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let byte = if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(high), Some(low)) = (hex_value(bytes[i + 1]), hex_value(bytes[i + 2])) {
                i += 3;
                (high << 4) | low
            } else {
                i += 1;
                bytes[i - 1]
            }
        } else {
            i += 1;
            bytes[i - 1]
        };
        if byte == 0 || len >= out.len() {
            return None;
        }
        out[len] = byte;
        len += 1;
    }
    Some(len)
}

fn runtime_bus_address() -> Option<BusAddress> {
    with_env(c"XDG_RUNTIME_DIR", |value| {
        let bytes = value?.as_bytes();
        if bytes.contains(&0) {
            return None;
        }
        let slash = !bytes.ends_with(b"/");
        let total = bytes.len() + usize::from(slash) + 3;
        if total > 108 {
            return None;
        }
        let mut address = BusAddress::EMPTY;
        address.bytes[..bytes.len()].copy_from_slice(bytes);
        let mut len = bytes.len();
        if slash {
            address.bytes[len] = b'/';
            len += 1;
        }
        address.bytes[len..len + 3].copy_from_slice(b"bus");
        address.len = len + 3;
        Some(address)
    })
}

/// The Unix addresses in a `DBUS_SESSION_BUS_ADDRESS` value, in order.
fn parse_bus_addresses(value: &str, out: &mut [BusAddress]) -> usize {
    let mut count = 0usize;
    for entry in value.split(';') {
        let Some((transport, params)) = entry.split_once(':') else {
            continue;
        };
        if transport != "unix" {
            continue;
        }
        for param in params.split(',') {
            let Some((key, val)) = param.split_once('=') else {
                continue;
            };
            let mut address = BusAddress::EMPTY;
            match key {
                "path" | "abstract" => {
                    address.abstract_name = key == "abstract";
                    let Some(len) = percent_decode_into(val, &mut address.bytes) else {
                        continue;
                    };
                    address.len = len;
                }
                "runtime" if val == "yes" => match runtime_bus_address() {
                    Some(runtime) => address = runtime,
                    None => continue,
                },
                _ => continue,
            }
            if address.len == 0 {
                continue;
            }
            if count < out.len() {
                out[count] = address;
                count += 1;
            }
        }
    }
    count
}

fn push_unique(addresses: &mut [BusAddress; 8], count: &mut usize, address: BusAddress) {
    if *count >= addresses.len() {
        return;
    }
    if addresses[..*count].contains(&address) {
        return;
    }
    addresses[*count] = address;
    *count += 1;
}

#[cfg(target_os = "linux")]
fn default_bus_address() -> Option<BusAddress> {
    let mut digits = [0u8; 20];
    let mut digits_len = 0usize;
    let mut value = unsafe { x::getuid() };
    loop {
        digits[digits_len] = b'0' + (value % 10) as u8;
        digits_len += 1;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let prefix = b"/run/user/";
    let suffix = b"/bus";
    let total = prefix.len() + digits_len + suffix.len();
    if total > 108 {
        return None;
    }
    let mut address = BusAddress::EMPTY;
    let mut at = 0usize;
    address.bytes[at..at + prefix.len()].copy_from_slice(prefix);
    at += prefix.len();
    for index in (0..digits_len).rev() {
        address.bytes[at] = digits[index];
        at += 1;
    }
    address.bytes[at..at + suffix.len()].copy_from_slice(suffix);
    address.len = total;
    Some(address)
}

#[cfg(target_os = "freebsd")]
fn default_bus_address() -> Option<BusAddress> {
    None
}

/// The session-bus addresses to try: the environment's first, then the
/// standard runtime location.
fn session_addresses() -> ([BusAddress; 8], usize) {
    let mut addresses = [BusAddress::EMPTY; 8];
    let mut count = 0usize;
    let mut env_buf = [0u8; 512];
    if let Some(len) = environment_copy(c"DBUS_SESSION_BUS_ADDRESS", &mut env_buf)
        && let Ok(text) = core::str::from_utf8(&env_buf[..len])
    {
        let mut parsed = [BusAddress::EMPTY; 6];
        let parsed_count = parse_bus_addresses(text, &mut parsed);
        for address in &parsed[..parsed_count] {
            push_unique(&mut addresses, &mut count, *address);
        }
    }
    if let Some(address) = runtime_bus_address() {
        push_unique(&mut addresses, &mut count, address);
    }
    if let Some(address) = default_bus_address() {
        push_unique(&mut addresses, &mut count, address);
    }
    (addresses, count)
}

#[cfg(target_os = "linux")]
fn sockaddr_for(address: &BusAddress) -> Result<(x::SockaddrUn, u32), Error> {
    let mut addr = x::SockaddrUn {
        family: x::AF_UNIX as u16,
        path: [0u8; 108],
    };
    if address.len == 0 {
        return Err(Error::new("the D-Bus socket address is empty"));
    }
    if address.abstract_name {
        if address.len + 1 > addr.path.len() {
            return Err(Error::new("the abstract D-Bus name is too long"));
        }
        addr.path[0] = 0;
        addr.path[1..1 + address.len].copy_from_slice(address.bytes());
        Ok((addr, (2 + 1 + address.len) as u32))
    } else {
        if address.len + 1 > addr.path.len() {
            return Err(Error::new("the D-Bus socket path is too long"));
        }
        addr.path[..address.len].copy_from_slice(address.bytes());
        addr.path[address.len] = 0;
        Ok((addr, (2 + address.len + 1) as u32))
    }
}

#[cfg(target_os = "freebsd")]
fn sockaddr_for(address: &BusAddress) -> Result<(x::SockaddrUn, u32), Error> {
    if address.abstract_name {
        return Err(Error::new("FreeBSD has no abstract Unix sockets"));
    }
    if address.len == 0 {
        return Err(Error::new("the D-Bus socket address is empty"));
    }
    if address.len + 1 > 104 {
        return Err(Error::new("the D-Bus socket path is too long"));
    }
    let mut addr = x::SockaddrUn {
        len: (2 + address.len + 1) as u8,
        family: x::AF_UNIX as u8,
        path: [0u8; 104],
    };
    addr.path[..address.len].copy_from_slice(address.bytes());
    addr.path[address.len] = 0;
    Ok((addr, (2 + address.len + 1) as u32))
}

fn connect_address(address: &BusAddress) -> Result<c_int, Error> {
    let fd = unsafe { x::socket(x::AF_UNIX, x::SOCK_STREAM | x::SOCK_CLOEXEC, 0) };
    if fd < 0 {
        return Err(Error::new("the D-Bus socket could not be opened"));
    }
    let (addr, len) = match sockaddr_for(address) {
        Ok(pair) => pair,
        Err(reason) => {
            unsafe {
                x::close(fd);
            }
            return Err(reason);
        }
    };
    if unsafe { x::connect(fd, &addr, len) } != 0 {
        unsafe {
            x::close(fd);
        }
        return Err(Error::new("could not connect to the D-Bus socket"));
    }
    Ok(fd)
}

fn write_all_fd(fd: c_int, bytes: &[u8]) -> Result<(), Error> {
    let mut sent = 0usize;
    while sent < bytes.len() {
        let remaining = &bytes[sent..];
        let written = unsafe { x::write(fd, remaining.as_ptr().cast::<c_void>(), remaining.len()) };
        if written <= 0 {
            return Err(Error::new("the D-Bus socket could not be written"));
        }
        sent += written as usize;
    }
    Ok(())
}

fn read_line_fd(fd: c_int, out: &mut [u8]) -> Result<usize, Error> {
    let mut len = 0usize;
    loop {
        let mut byte = 0u8;
        let read = unsafe { x::read(fd, (&mut byte as *mut u8).cast::<c_void>(), 1) };
        if read <= 0 {
            return Err(Error::new("the D-Bus handshake closed the connection"));
        }
        if len >= out.len() {
            return Err(Error::new("the D-Bus handshake reply was too long"));
        }
        out[len] = byte;
        len += 1;
        if len >= 2 && out[len - 2] == b'\r' && out[len - 1] == b'\n' {
            return Ok(len - 2);
        }
    }
}

/// Authenticate with `AUTH EXTERNAL <hex uid>` and start binary messages.
fn authenticate(fd: c_int) -> Result<(), Error> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut decimal = [0u8; 20];
    let mut decimal_len = 0usize;
    let mut uid = unsafe { x::getuid() };
    loop {
        decimal[decimal_len] = b'0' + (uid % 10) as u8;
        decimal_len += 1;
        uid /= 10;
        if uid == 0 {
            break;
        }
    }
    let mut request = [0u8; 80];
    let prefix = b"\0AUTH EXTERNAL ";
    request[..prefix.len()].copy_from_slice(prefix);
    let mut at = prefix.len();
    for index in (0..decimal_len).rev() {
        let byte = decimal[index];
        request[at] = HEX[(byte >> 4) as usize];
        request[at + 1] = HEX[(byte & 0x0f) as usize];
        at += 2;
    }
    request[at] = b'\r';
    request[at + 1] = b'\n';
    write_all_fd(fd, &request[..at + 2])?;
    let mut reply = [0u8; 128];
    let len = read_line_fd(fd, &mut reply)?;
    let accepted =
        len >= 2 && reply[0] == b'O' && reply[1] == b'K' && (len == 2 || reply[2] == b' ');
    if !accepted {
        return Err(Error::new("the D-Bus bus refused authentication"));
    }
    write_all_fd(fd, b"BEGIN\r\n")
}

/// A live connection to the session bus with fixed receive and send buffers.
pub struct Connection {
    fd: c_int,
    rx: [u8; RX_CAP],
    rx_len: usize,
    pending: [u8; RX_CAP],
    pending_len: usize,
    tx: [u8; TX_CAP],
    serial: u32,
    dead: bool,
}

impl Connection {
    /// Open the session bus from the environment, handshake, and return the
    /// connection ready for [`Connection::hello`].
    pub fn connect_session() -> Result<Connection, Error> {
        let (addresses, count) = session_addresses();
        if count == 0 {
            return Err(Error::new("no D-Bus session bus address is available"));
        }
        let mut last_error = Error::new("the D-Bus session bus could not be reached");
        for address in &addresses[..count] {
            match connect_address(address) {
                Ok(fd) => match authenticate(fd) {
                    Ok(()) => {
                        return Ok(Connection {
                            fd,
                            rx: [0; RX_CAP],
                            rx_len: 0,
                            pending: [0; RX_CAP],
                            pending_len: 0,
                            tx: [0; TX_CAP],
                            serial: 0,
                            dead: false,
                        });
                    }
                    Err(reason) => {
                        unsafe {
                            x::close(fd);
                        }
                        last_error = reason;
                    }
                },
                Err(reason) => last_error = reason,
            }
        }
        Err(last_error)
    }

    /// The socket descriptor, or `-1` when the connection is closed.
    pub fn fd(&self) -> c_int {
        if self.dead { -1 } else { self.fd }
    }

    /// Whether the connection has closed and cannot be polled again.
    pub fn is_dead(&self) -> bool {
        self.dead
    }

    /// Mark the connection unusable without closing the descriptor yet.
    pub fn mark_dead(&mut self) {
        self.dead = true;
    }

    fn next_serial(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1);
        if self.serial == 0 {
            self.serial = 1;
        }
        self.serial
    }

    fn send_encoded(&mut self, len: usize) -> Result<(), Error> {
        if self.dead {
            return Err(Error::new("the D-Bus connection is closed"));
        }
        if let Err(reason) = write_all_fd(self.fd, &self.tx[..len]) {
            self.dead = true;
            return Err(reason);
        }
        Ok(())
    }

    fn drain_rx(&mut self, used: usize) {
        let remaining = self.rx_len.saturating_sub(used);
        if remaining > 0 {
            self.rx.copy_within(used..self.rx_len, 0);
        }
        self.rx_len = remaining;
    }

    /// Call `org.freedesktop.DBus.Hello` and return the unique bus name.
    pub fn hello(&mut self) -> Result<BusName, Error> {
        let serial = self.next_serial();
        let len = encode_method_call(
            &mut self.tx,
            serial,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            |_| {},
        )?;
        self.send_encoded(len)?;
        let mut scratch = [0u8; 512];
        let reply_len = self.wait_for_reply(serial, &mut scratch)?;
        let Some((message, _)) = parse_message(&scratch[..reply_len])? else {
            return Err(Error::new("the bus sent an incomplete Hello reply"));
        };
        let name = message.reader().string()?;
        let bytes = name.as_bytes();
        if bytes.len() > 64 {
            return Err(Error::new("the bus unique name is too long"));
        }
        let mut unique = BusName {
            bytes: [0; 64],
            len: bytes.len(),
        };
        unique.bytes[..bytes.len()].copy_from_slice(bytes);
        Ok(unique)
    }

    /// Register this connection's StatusNotifierItem with the watcher.
    pub fn register_status_notifier_item(
        &mut self,
        watcher: &str,
        watcher_path: &str,
        watcher_interface: &str,
        service: &str,
    ) -> Result<(), Error> {
        let serial = self.next_serial();
        let len = encode_method_call(
            &mut self.tx,
            serial,
            watcher,
            watcher_path,
            watcher_interface,
            "RegisterStatusNotifierItem",
            "s",
            |encoder| encoder.string(service),
        )?;
        self.send_encoded(len)?;
        let mut scratch = [0u8; 256];
        let _ = self.wait_for_reply(serial, &mut scratch)?;
        Ok(())
    }

    fn wait_for_reply(&mut self, serial: u32, out: &mut [u8]) -> Result<usize, Error> {
        loop {
            if self.rx_len > 0 {
                let parsed = parse_message(&self.rx[..self.rx_len]);
                match parsed {
                    Ok(Some((message, used))) => {
                        let kind = message.kind;
                        let reply_serial = message.reply_serial;
                        if (kind == METHOD_RETURN || kind == ERROR) && reply_serial == Some(serial)
                        {
                            if used > out.len() {
                                return Err(Error::new("the D-Bus reply did not fit its buffer"));
                            }
                            out[..used].copy_from_slice(&self.rx[..used]);
                            self.drain_rx(used);
                            if kind == ERROR {
                                let Some((message, _)) = parse_message(&out[..used])? else {
                                    return Err(Error::new("the D-Bus error was incomplete"));
                                };
                                return Err(message.error_text());
                            }
                            return Ok(used);
                        }
                        if kind == METHOD_CALL
                            && self.pending_len.saturating_add(used) <= self.pending.len()
                        {
                            self.pending[self.pending_len..self.pending_len + used]
                                .copy_from_slice(&self.rx[..used]);
                            self.pending_len += used;
                        }
                        self.drain_rx(used);
                        continue;
                    }
                    Ok(None) => {}
                    Err(reason) => {
                        self.dead = true;
                        return Err(reason);
                    }
                }
            }
            if self.rx_len >= self.rx.len() {
                self.dead = true;
                return Err(Error::new(
                    "the D-Bus message is larger than the receive buffer",
                ));
            }
            let read = unsafe {
                x::read(
                    self.fd,
                    self.rx[self.rx_len..].as_mut_ptr().cast::<c_void>(),
                    self.rx.len() - self.rx_len,
                )
            };
            if read <= 0 {
                self.dead = true;
                return Err(Error::new("the D-Bus connection closed while waiting"));
            }
            self.rx_len += read as usize;
        }
    }

    /// Send a method return to an incoming call.
    pub fn send_reply(
        &mut self,
        call: &Message<'_>,
        body_sig: &str,
        body: impl FnOnce(&mut Encoder),
    ) -> Result<(), Error> {
        if !call.expects_reply() {
            return Ok(());
        }
        let Some(destination) = call.sender else {
            return Err(Error::new("incoming call has no sender to reply to"));
        };
        let serial = self.next_serial();
        let fields = [
            Field {
                code: FIELD_REPLY_SERIAL,
                value: FieldValue::U32(call.serial),
            },
            Field {
                code: FIELD_DESTINATION,
                value: FieldValue::Str(destination),
            },
        ];
        let len = encode_message(
            &mut self.tx,
            METHOD_RETURN,
            0,
            serial,
            &fields,
            body_sig,
            body,
        )?;
        self.send_encoded(len)
    }

    /// Send an error reply to an incoming call.
    pub fn send_error(
        &mut self,
        call: &Message<'_>,
        error_name: &str,
        text: &str,
    ) -> Result<(), Error> {
        if !call.expects_reply() {
            return Ok(());
        }
        let Some(destination) = call.sender else {
            return Err(Error::new("incoming call has no sender to reply to"));
        };
        let serial = self.next_serial();
        let fields = [
            Field {
                code: FIELD_ERROR_NAME,
                value: FieldValue::Str(error_name),
            },
            Field {
                code: FIELD_REPLY_SERIAL,
                value: FieldValue::U32(call.serial),
            },
            Field {
                code: FIELD_DESTINATION,
                value: FieldValue::Str(destination),
            },
        ];
        let len = encode_message(&mut self.tx, ERROR, 0, serial, &fields, "s", |encoder| {
            encoder.string(text)
        })?;
        self.send_encoded(len)
    }

    /// Emit a signal on an object path.
    pub fn send_signal(
        &mut self,
        path: &str,
        interface: &str,
        member: &str,
        body_sig: &str,
        body: impl FnOnce(&mut Encoder),
    ) -> Result<(), Error> {
        let serial = self.next_serial();
        let fields = [
            Field {
                code: FIELD_PATH,
                value: FieldValue::ObjectPath(path),
            },
            Field {
                code: FIELD_INTERFACE,
                value: FieldValue::Str(interface),
            },
            Field {
                code: FIELD_MEMBER,
                value: FieldValue::Str(member),
            },
        ];
        let len = encode_message(
            &mut self.tx,
            SIGNAL,
            FLAG_NO_REPLY_EXPECTED,
            serial,
            &fields,
            body_sig,
            body,
        )?;
        self.send_encoded(len)
    }

    /// Read one chunk from the socket into the receive buffer.
    pub fn read_chunk(&mut self) -> Result<(), Error> {
        if self.dead {
            return Err(Error::new("the D-Bus connection is closed"));
        }
        if self.rx_len >= self.rx.len() {
            self.dead = true;
            return Err(Error::new("the D-Bus receive buffer is full"));
        }
        let read = unsafe {
            x::read(
                self.fd,
                self.rx[self.rx_len..].as_mut_ptr().cast::<c_void>(),
                self.rx.len() - self.rx_len,
            )
        };
        if read <= 0 {
            self.dead = true;
            return Err(Error::new("the D-Bus connection closed"));
        }
        self.rx_len += read as usize;
        Ok(())
    }

    /// Take the next complete message into `out` without interpreting it.
    pub fn take_message_into(&mut self, out: &mut [u8]) -> Result<Option<usize>, Error> {
        if self.pending_len > 0 {
            match parse_message(&self.pending[..self.pending_len]) {
                Ok(Some((_, used))) => {
                    let rem = self.pending_len.saturating_sub(used);
                    if used > out.len() {
                        if rem > 0 {
                            self.pending.copy_within(used..self.pending_len, 0);
                        }
                        self.pending_len = rem;
                        return Err(Error::new("an incoming D-Bus message was too large"));
                    }
                    out[..used].copy_from_slice(&self.pending[..used]);
                    if rem > 0 {
                        self.pending.copy_within(used..self.pending_len, 0);
                    }
                    self.pending_len = rem;
                    return Ok(Some(used));
                }
                _ => {
                    self.pending_len = 0;
                }
            }
        }
        if self.rx_len == 0 {
            return Ok(None);
        }
        let parsed = parse_message(&self.rx[..self.rx_len]);
        match parsed {
            Ok(Some((_, used))) => {
                if used > out.len() {
                    self.drain_rx(used);
                    return Err(Error::new("an incoming D-Bus message was too large"));
                }
                out[..used].copy_from_slice(&self.rx[..used]);
                self.drain_rx(used);
                Ok(Some(used))
            }
            Ok(None) => Ok(None),
            Err(reason) => {
                self.dead = true;
                Err(reason)
            }
        }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if self.fd >= 0 {
            unsafe {
                x::close(self.fd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_entries_are_parsed_and_percent_decoded() {
        let mut parsed = [BusAddress::EMPTY; 6];
        let count = parse_bus_addresses(
            "unix:path=/run/user/1000/bus;tcp:host=127.0.0.1,port=1234;unix:abstract=/tmp/dbus-abc,guid=deadbeef",
            &mut parsed,
        );
        assert_eq!(count, 2);
        assert!(!parsed[0].abstract_name);
        assert_eq!(parsed[0].bytes(), b"/run/user/1000/bus");
        assert!(parsed[1].abstract_name);
        assert_eq!(parsed[1].bytes(), b"/tmp/dbus-abc");

        let count = parse_bus_addresses("unix:path=/tmp/a%20b%2Fc", &mut parsed);
        assert_eq!(count, 1);
        assert_eq!(parsed[0].bytes(), b"/tmp/a b/c");

        let count = parse_bus_addresses("unix:path=/tmp/a%2", &mut parsed);
        assert_eq!(count, 1);
        assert_eq!(parsed[0].bytes(), b"/tmp/a%2");
    }

    #[test]
    fn a_method_call_round_trips() {
        let mut buf = [0u8; 256];
        let len = encode_method_call(
            &mut buf,
            7,
            "org.example.Dest",
            "/StatusNotifierItem",
            "org.example.Iface",
            "DoThing",
            "sa{sv}",
            |e| {
                e.string("hello");
                e.array(8, |e| {
                    e.structure(|e| {
                        e.string("label");
                        e.variant("s", |e| e.string("Search"));
                    });
                });
            },
        )
        .unwrap();
        let (message, used) = parse_message(&buf[..len]).unwrap().unwrap();
        assert_eq!(used, len);
        assert_eq!(message.kind, METHOD_CALL);
        assert_eq!(message.serial, 7);
        assert_eq!(message.path, Some("/StatusNotifierItem"));
        assert_eq!(message.interface, Some("org.example.Iface"));
        assert_eq!(message.member, Some("DoThing"));
        assert_eq!(message.destination, Some("org.example.Dest"));
        assert_eq!(message.signature, Some("sa{sv}"));

        let mut reader = message.reader();
        assert_eq!(reader.string().unwrap(), "hello");
        let entries = reader.array_body(8).unwrap();
        let mut inner = Reader::new(entries);
        inner.align(8).unwrap();
        assert_eq!(inner.string().unwrap(), "label");
        assert_eq!(inner.signature().unwrap(), "s");
        assert_eq!(inner.string().unwrap(), "Search");
    }

    #[test]
    fn returns_errors_and_signals_round_trip() {
        let mut buf = [0u8; 256];
        let call_len = encode_method_call(
            &mut buf,
            1,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
            "RegisterStatusNotifierItem",
            "s",
            |e| e.string(":1.42"),
        )
        .unwrap();
        let (call, _) = parse_message(&buf[..call_len]).unwrap().unwrap();

        let fields = [
            Field {
                code: FIELD_REPLY_SERIAL,
                value: FieldValue::U32(call.serial),
            },
            Field {
                code: FIELD_DESTINATION,
                value: FieldValue::Str(":1.7"),
            },
        ];
        let len =
            encode_message(&mut buf, METHOD_RETURN, 0, 2, &fields, "u", |e| e.u32(9)).unwrap();
        let (message, _) = parse_message(&buf[..len]).unwrap().unwrap();
        assert_eq!(message.kind, METHOD_RETURN);
        assert_eq!(message.reply_serial, Some(1));
        assert_eq!(message.destination, Some(":1.7"));
        assert_eq!(message.reader().u32().unwrap(), 9);

        let fields = [
            Field {
                code: FIELD_ERROR_NAME,
                value: FieldValue::Str("org.example.Boom"),
            },
            Field {
                code: FIELD_REPLY_SERIAL,
                value: FieldValue::U32(1),
            },
            Field {
                code: FIELD_DESTINATION,
                value: FieldValue::Str(":1.7"),
            },
        ];
        let len =
            encode_message(&mut buf, ERROR, 0, 3, &fields, "s", |e| e.string("nope")).unwrap();
        let (message, _) = parse_message(&buf[..len]).unwrap().unwrap();
        assert_eq!(message.kind, ERROR);
        assert_eq!(message.error_name, Some("org.example.Boom"));
        assert_eq!(message.error_text().as_str(), "org.example.Boom: nope");

        let len = encode_message(
            &mut buf,
            SIGNAL,
            FLAG_NO_REPLY_EXPECTED,
            5,
            &[
                Field {
                    code: FIELD_PATH,
                    value: FieldValue::ObjectPath("/StatusNotifierItem"),
                },
                Field {
                    code: FIELD_INTERFACE,
                    value: FieldValue::Str("org.kde.StatusNotifierItem"),
                },
                Field {
                    code: FIELD_MEMBER,
                    value: FieldValue::Str("NewToolTip"),
                },
            ],
            "",
            |_| {},
        )
        .unwrap();
        let (message, _) = parse_message(&buf[..len]).unwrap().unwrap();
        assert_eq!(message.kind, SIGNAL);
        assert_eq!(message.path, Some("/StatusNotifierItem"));
        assert_eq!(message.member, Some("NewToolTip"));
        assert_eq!(message.signature, None);
        assert!(message.body.is_empty());
    }

    #[test]
    fn every_scalar_and_container_decodes_from_its_encoding() {
        let mut buf = [0u8; 512];
        let len = {
            let mut e = Encoder::new(&mut buf);
            e.u8(0xab);
            e.bool(true);
            e.i16(-2);
            e.u16(65000);
            e.i32(-123456);
            e.u32(4_000_000_000);
            e.i64(-5_000_000_000);
            e.u64(9_000_000_000);
            e.f64(1.5);
            e.string("text");
            e.object_path("/MenuBar");
            e.signature("a{sv}");
            e.array(8, |e| {
                e.structure(|e| {
                    e.i32(22);
                    e.i32(22);
                    e.array(1, |e| e.blob(&[1, 2, 3]));
                });
            });
            e.variant("s", |e| e.string("inside"));
            e.finish().unwrap()
        };
        let mut r = Reader::new(&buf[..len]);
        assert_eq!(r.u8().unwrap(), 0xab);
        assert!(r.bool().unwrap());
        assert_eq!(r.i16().unwrap(), -2);
        assert_eq!(r.u16().unwrap(), 65000);
        assert_eq!(r.i32().unwrap(), -123456);
        assert_eq!(r.u32().unwrap(), 4_000_000_000);
        assert_eq!(r.i64().unwrap(), -5_000_000_000);
        assert_eq!(r.u64().unwrap(), 9_000_000_000);
        assert_eq!(r.f64().unwrap(), 1.5);
        assert_eq!(r.string().unwrap(), "text");
        assert_eq!(r.object_path().unwrap(), "/MenuBar");
        assert_eq!(r.signature().unwrap(), "a{sv}");
        let array = r.array_body(8).unwrap();
        let mut inner = Reader::new(array);
        inner.align(8).unwrap();
        assert_eq!(inner.i32().unwrap(), 22);
        assert_eq!(inner.i32().unwrap(), 22);
        assert_eq!(inner.array_body(1).unwrap(), &[1, 2, 3]);
        assert_eq!(r.signature().unwrap(), "s");
        assert_eq!(r.string().unwrap(), "inside");
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn a_truncated_message_asks_for_more_bytes() {
        let mut buf = [0u8; 256];
        let len = encode_method_call(
            &mut buf,
            1,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "Hello",
            "",
            |_| {},
        )
        .unwrap();
        for cut in 0..len {
            assert!(parse_message(&buf[..cut]).unwrap().is_none());
        }
        assert_eq!(parse_message(&buf[..len]).unwrap().unwrap().1, len);
    }

    #[test]
    fn skip_value_walks_a_full_variant() {
        let mut buf = [0u8; 256];
        let len = {
            let mut e = Encoder::new(&mut buf);
            e.variant("(ia{sv})", |e| {
                e.structure(|e| {
                    e.i32(4);
                    e.array(8, |e| {
                        e.structure(|e| {
                            e.string("enabled");
                            e.variant("b", |e| e.bool(true));
                        });
                    });
                });
            });
            e.string("after");
            e.finish().unwrap()
        };
        let mut r = Reader::new(&buf[..len]);
        r.skip_variant().unwrap();
        assert_eq!(r.string().unwrap(), "after");
    }
}
