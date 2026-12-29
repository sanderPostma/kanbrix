//! PostgreSQL v3 frontend/backend wire-protocol encoder and decoder.

use bytes::{Buf, BufMut, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const PG_OID_BOOL: i32 = 16;
pub const PG_OID_BYTEA: i32 = 17;
pub const PG_OID_INT8: i32 = 20;
pub const PG_OID_INT2: i32 = 21;
pub const PG_OID_INT4: i32 = 23;
pub const PG_OID_TEXT: i32 = 25;
pub const PG_OID_FLOAT4: i32 = 700;
pub const PG_OID_FLOAT8: i32 = 701;
pub const PG_OID_DATE: i32 = 1082;
pub const PG_OID_TIMESTAMP: i32 = 1114;
pub const PG_OID_TIMESTAMPTZ: i32 = 1184;
pub const PG_OID_UUID: i32 = 2950;
pub const PG_OID_JSONB: i32 = 3802;

#[derive(Debug, Clone)]
pub struct ColumnMeta {
    pub name: String,
    pub type_oid: i32,
}

#[derive(Debug)]
pub enum FrontendMessage {
    SimpleQuery(String),
    Parse {
        statement: String,
        query: String,
        param_types: Vec<i32>,
    },
    Bind {
        portal: String,
        statement: String,
        param_formats: Vec<i16>,
        params: Vec<Option<Vec<u8>>>,
    },
    Describe {
        kind: u8,
        name: String,
    },
    Execute {
        portal: String,
        #[allow(dead_code)]
        max_rows: i32,
    },
    Close {
        kind: u8,
        name: String,
    },
    Sync,
    Flush,
    Terminate,
}

/// Completes the PostgreSQL v3 startup handshake (declining SSLRequest cleanly so local
/// loopback connections proceed over plain TCP, then sending AuthenticationOk and
/// server ParameterStatus frames).
pub async fn handle_startup<S>(stream: &mut S) -> std::io::Result<bool>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let len = match stream.read_i32().await {
            Ok(v) => v,
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(e) => return Err(e),
        };
        if !(8..=10_000).contains(&len) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "invalid startup packet length",
            ));
        }
        let code = stream.read_i32().await?;
        let remaining = (len - 8) as usize;
        let mut payload = vec![0u8; remaining];
        if remaining > 0 {
            stream.read_exact(&mut payload).await?;
        }
        // SSLRequest (80877103): reply 'N' (no SSL on loopback bridge) and read StartupMessage.
        if code == 80_877_103 {
            stream.write_all(b"N").await?;
            stream.flush().await?;
            continue;
        }
        // Protocol 3.0 (196608)
        if code == 196_608 {
            let mut out = BytesMut::with_capacity(256);
            write_auth_ok(&mut out);
            write_parameter_status(&mut out, "server_version", "16.4 (kanbrix-mariadb-bridge)");
            write_parameter_status(&mut out, "server_encoding", "UTF8");
            write_parameter_status(&mut out, "client_encoding", "UTF8");
            write_parameter_status(&mut out, "standard_conforming_strings", "on");
            write_parameter_status(&mut out, "TimeZone", "UTC");
            write_parameter_status(&mut out, "DateStyle", "ISO, MDY");
            write_backend_key_data(&mut out, 1, 1);
            write_ready_for_query(&mut out, b'I');
            stream.write_all(&out).await?;
            stream.flush().await?;
            return Ok(true);
        }
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unsupported startup code: {code}"),
        ));
    }
}

pub async fn read_frontend_message<S>(stream: &mut S) -> std::io::Result<Option<FrontendMessage>>
where
    S: AsyncRead + Unpin,
{
    let mut tag = [0u8; 1];
    match stream.read_exact(&mut tag).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    let len = stream.read_i32().await?;
    if !(4..=64 * 1024 * 1024).contains(&len) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid or oversized message length",
        ));
    }
    let body_len = (len - 4) as usize;
    let mut body = vec![0u8; body_len];
    if body_len > 0 {
        stream.read_exact(&mut body).await?;
    }
    let mut buf = &body[..];
    let msg = match tag[0] {
        b'Q' => FrontendMessage::SimpleQuery(read_cstr(&mut buf)),
        b'P' => {
            let statement = read_cstr(&mut buf);
            let query = read_cstr(&mut buf);
            let count = if buf.remaining() >= 2 {
                buf.get_i16().max(0) as usize
            } else {
                0
            };
            let mut param_types = Vec::with_capacity(count);
            for _ in 0..count {
                if buf.remaining() >= 4 {
                    param_types.push(buf.get_i32());
                }
            }
            FrontendMessage::Parse {
                statement,
                query,
                param_types,
            }
        }
        b'B' => {
            let portal = read_cstr(&mut buf);
            let statement = read_cstr(&mut buf);
            let fmt_count = if buf.remaining() >= 2 {
                buf.get_i16().max(0) as usize
            } else {
                0
            };
            let mut param_formats = Vec::with_capacity(fmt_count);
            for _ in 0..fmt_count {
                if buf.remaining() >= 2 {
                    param_formats.push(buf.get_i16());
                }
            }
            let param_count = if buf.remaining() >= 2 {
                buf.get_i16().max(0) as usize
            } else {
                0
            };
            let mut params = Vec::with_capacity(param_count);
            for _ in 0..param_count {
                if buf.remaining() < 4 {
                    break;
                }
                let plen = buf.get_i32();
                if plen < 0 {
                    params.push(None);
                } else {
                    let n = (plen as usize).min(buf.remaining());
                    let data = buf[..n].to_vec();
                    buf.advance(n);
                    params.push(Some(data));
                }
            }
            // Skip optional result-column format codes (responses use text format 0).
            if buf.remaining() >= 2 {
                let res_fmt_count = buf.get_i16().max(0) as usize;
                let skip = (res_fmt_count.saturating_mul(2)).min(buf.remaining());
                buf.advance(skip);
            }
            FrontendMessage::Bind {
                portal,
                statement,
                param_formats,
                params,
            }
        }
        b'D' => {
            let kind = if buf.remaining() >= 1 {
                buf.get_u8()
            } else {
                b'S'
            };
            let name = read_cstr(&mut buf);
            FrontendMessage::Describe { kind, name }
        }
        b'E' => {
            let portal = read_cstr(&mut buf);
            let max_rows = if buf.remaining() >= 4 {
                buf.get_i32()
            } else {
                0
            };
            FrontendMessage::Execute { portal, max_rows }
        }
        b'C' => {
            let kind = if buf.remaining() >= 1 {
                buf.get_u8()
            } else {
                b'S'
            };
            let name = read_cstr(&mut buf);
            FrontendMessage::Close { kind, name }
        }
        b'S' => FrontendMessage::Sync,
        b'H' => FrontendMessage::Flush,
        b'X' => FrontendMessage::Terminate,
        _ => FrontendMessage::Flush,
    };
    Ok(Some(msg))
}

fn read_cstr(buf: &mut &[u8]) -> String {
    if let Some(pos) = buf.iter().position(|&b| b == 0) {
        let s = String::from_utf8_lossy(&buf[..pos]).into_owned();
        buf.advance(pos + 1);
        s
    } else {
        let s = String::from_utf8_lossy(buf).into_owned();
        buf.advance(buf.len());
        s
    }
}

pub fn write_auth_ok(out: &mut BytesMut) {
    out.put_u8(b'R');
    out.put_i32(8);
    out.put_i32(0);
}

pub fn write_parameter_status(out: &mut BytesMut, key: &str, value: &str) {
    let len = 4 + key.len() + 1 + value.len() + 1;
    out.put_u8(b'S');
    out.put_i32(len as i32);
    out.put_slice(key.as_bytes());
    out.put_u8(0);
    out.put_slice(value.as_bytes());
    out.put_u8(0);
}

pub fn write_backend_key_data(out: &mut BytesMut, pid: i32, secret: i32) {
    out.put_u8(b'K');
    out.put_i32(12);
    out.put_i32(pid);
    out.put_i32(secret);
}

pub fn write_ready_for_query(out: &mut BytesMut, tx_status: u8) {
    out.put_u8(b'Z');
    out.put_i32(5);
    out.put_u8(tx_status);
}

pub fn write_parse_complete(out: &mut BytesMut) {
    out.put_u8(b'1');
    out.put_i32(4);
}

pub fn write_bind_complete(out: &mut BytesMut) {
    out.put_u8(b'2');
    out.put_i32(4);
}

pub fn write_close_complete(out: &mut BytesMut) {
    out.put_u8(b'3');
    out.put_i32(4);
}

pub fn write_no_data(out: &mut BytesMut) {
    out.put_u8(b'n');
    out.put_i32(4);
}

pub fn write_parameter_description(out: &mut BytesMut, oids: &[i32]) {
    let len = 4 + 2 + oids.len() * 4;
    out.put_u8(b't');
    out.put_i32(len as i32);
    out.put_i16(oids.len() as i16);
    for &oid in oids {
        out.put_i32(oid);
    }
}

pub fn write_row_description(out: &mut BytesMut, columns: &[ColumnMeta]) {
    let mut payload = BytesMut::new();
    payload.put_i16(columns.len() as i16);
    for col in columns {
        payload.put_slice(col.name.as_bytes());
        payload.put_u8(0);
        payload.put_i32(0); // table oid
        payload.put_i16(0); // attr num
        payload.put_i32(col.type_oid);
        payload.put_i16(-1); // typlen
        payload.put_i32(-1); // typmod
        payload.put_i16(0); // text format
    }
    out.put_u8(b'T');
    out.put_i32((4 + payload.len()) as i32);
    out.put_slice(&payload);
}

pub fn write_data_row(out: &mut BytesMut, values: &[Option<String>]) {
    let mut payload = BytesMut::new();
    payload.put_i16(values.len() as i16);
    for val in values {
        match val {
            Some(s) => {
                payload.put_i32(s.len() as i32);
                payload.put_slice(s.as_bytes());
            }
            None => payload.put_i32(-1),
        }
    }
    out.put_u8(b'D');
    out.put_i32((4 + payload.len()) as i32);
    out.put_slice(&payload);
}

pub fn write_command_complete(out: &mut BytesMut, tag: &str) {
    let len = 4 + tag.len() + 1;
    out.put_u8(b'C');
    out.put_i32(len as i32);
    out.put_slice(tag.as_bytes());
    out.put_u8(0);
}

pub fn write_error_response(out: &mut BytesMut, sqlstate: &str, message: &str) {
    let mut payload = BytesMut::new();
    payload.put_u8(b'S');
    payload.put_slice(b"ERROR\0");
    payload.put_u8(b'C');
    payload.put_slice(sqlstate.as_bytes());
    payload.put_u8(0);
    payload.put_u8(b'M');
    payload.put_slice(message.as_bytes());
    payload.put_u8(0);
    payload.put_u8(0);

    out.put_u8(b'E');
    out.put_i32((4 + payload.len()) as i32);
    out.put_slice(&payload);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_row_description_and_data_row() {
        let mut buf = BytesMut::new();
        write_row_description(
            &mut buf,
            &[ColumnMeta {
                name: "ok".into(),
                type_oid: PG_OID_INT4,
            }],
        );
        assert_eq!(buf[0], b'T');

        let mut row = BytesMut::new();
        write_data_row(&mut row, &[Some("1".into()), None]);
        assert_eq!(row[0], b'D');
    }
}
