//! Pure safe Rust cryptographic & encoding primitives needed by RFC 6455
//! WebSocket handshakes, binary payload framing, and bearer token checks:
//! - FIPS 180-4 SHA-1 (exclusively for RFC 6455 `Sec-WebSocket-Accept`)
//! - RFC 4648 Base64 encode/decode
//! - Constant-time byte comparison for auth tokens

use thiserror::Error;

/// Error returned when decoding invalid Base64 input.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum Base64Error {
    #[error("invalid base64 length")]
    InvalidLength,
    #[error("invalid base64 character at byte {0}")]
    InvalidByte(usize),
    #[error("invalid base64 padding")]
    InvalidPadding,
}

/// Compute a 20-byte SHA-1 digest (FIPS 180-4).
///
/// Used exclusively for the RFC 6455 WebSocket `Sec-WebSocket-Accept` handshake.
#[must_use]
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xEFCD_AB89;
    let mut h2: u32 = 0x98BA_DCFE;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xC3D2_E1F0;

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut schedule = [0u32; 80];
        for (idx, word) in chunk.chunks_exact(4).enumerate() {
            schedule[idx] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for idx in 16..80 {
            schedule[idx] =
                (schedule[idx - 3] ^ schedule[idx - 8] ^ schedule[idx - 14] ^ schedule[idx - 16])
                    .rotate_left(1);
        }

        let (mut va, mut vb, mut vc, mut vd, mut ve) = (h0, h1, h2, h3, h4);
        for (idx, &word) in schedule.iter().enumerate() {
            let (func, constant) = match idx {
                0..=19 => ((vb & vc) | ((!vb) & vd), 0x5A82_7999_u32),
                20..=39 => (vb ^ vc ^ vd, 0x6ED9_EBA1_u32),
                40..=59 => ((vb & vc) | (vb & vd) | (vc & vd), 0x8F1B_BCDC_u32),
                _ => (vb ^ vc ^ vd, 0xCA62_C1D6_u32),
            };
            let temp = va
                .rotate_left(5)
                .wrapping_add(func)
                .wrapping_add(ve)
                .wrapping_add(constant)
                .wrapping_add(word);
            ve = vd;
            vd = vc;
            vc = vb.rotate_left(30);
            vb = va;
            va = temp;
        }

        h0 = h0.wrapping_add(va);
        h1 = h1.wrapping_add(vb);
        h2 = h2.wrapping_add(vc);
        h3 = h3.wrapping_add(vd);
        h4 = h4.wrapping_add(ve);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Encode bytes using standard RFC 4648 Base64 with `=` padding.
#[must_use]
pub fn base64_encode(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;

        out.push(B64_TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(B64_TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(B64_TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(B64_TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

const fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decode standard RFC 4648 Base64 with `=` padding.
pub fn base64_decode(input: &str) -> Result<Vec<u8>, Base64Error> {
    let bytes = input.as_bytes();
    if bytes.is_empty() {
        return Ok(Vec::new());
    }
    if !bytes.len().is_multiple_of(4) {
        return Err(Base64Error::InvalidLength);
    }

    let mut out = Vec::with_capacity((bytes.len() / 4) * 3);
    let total_chunks = bytes.len() / 4;
    for (chunk_idx, chunk) in bytes.chunks_exact(4).enumerate() {
        let is_last = chunk_idx + 1 == total_chunks;
        let base_offset = chunk_idx * 4;

        let v0 = b64_val(chunk[0]).ok_or(Base64Error::InvalidByte(base_offset))?;
        let v1 = b64_val(chunk[1]).ok_or(Base64Error::InvalidByte(base_offset + 1))?;

        let pad2 = chunk[2] == b'=';
        let pad3 = chunk[3] == b'=';
        if (pad2 || pad3) && !is_last {
            return Err(Base64Error::InvalidPadding);
        }
        if pad2 && !pad3 {
            return Err(Base64Error::InvalidPadding);
        }

        let v2 = if pad2 {
            0
        } else {
            b64_val(chunk[2]).ok_or(Base64Error::InvalidByte(base_offset + 2))?
        };
        let v3 = if pad3 {
            0
        } else {
            b64_val(chunk[3]).ok_or(Base64Error::InvalidByte(base_offset + 3))?
        };

        out.push((v0 << 2) | (v1 >> 4));
        if !pad2 {
            out.push((v1 << 4) | (v2 >> 2));
        }
        if !pad3 {
            out.push((v2 << 6) | v3);
        }
    }
    Ok(out)
}

/// Constant-time equality comparison for authentication tokens.
///
/// Avoids short-circuiting on byte differences; returns `false` if lengths differ.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = usize::from(a.len() != b.len());
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    std::hint::black_box(diff) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(bytes: &[u8]) -> String {
        use std::fmt::Write;
        let mut s = String::with_capacity(bytes.len() * 2);
        for b in bytes {
            let _ = write!(s, "{b:02x}");
        }
        s
    }

    #[test]
    fn sha1_standard_vectors() {
        assert_eq!(hex(&sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(
            hex(&sha1(b"abc")),
            "a9993e364706816aba3e25717850c26c9cd0d89d"
        );
        assert_eq!(
            hex(&sha1(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );
    }

    #[test]
    fn base64_rfc4648_vectors() {
        let cases = [
            (&b""[..], ""),
            (b"f", "Zg=="),
            (b"fo", "Zm8="),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg=="),
            (b"fooba", "Zm9vYmE="),
            (b"foobar", "Zm9vYmFy"),
        ];
        for (raw, encoded) in cases {
            assert_eq!(base64_encode(raw), encoded);
            assert_eq!(base64_decode(encoded).expect("decode"), raw);
        }
    }

    #[test]
    fn base64_rejects_malformed_inputs() {
        assert_eq!(base64_decode("abc"), Err(Base64Error::InvalidLength));
        assert_eq!(base64_decode("ab=c"), Err(Base64Error::InvalidPadding));
        assert_eq!(base64_decode("Zm==Zm9v"), Err(Base64Error::InvalidPadding));
        assert_eq!(base64_decode("Zm$v"), Err(Base64Error::InvalidByte(2)));
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq(b"secret-token", b"secret-token"));
        assert!(!constant_time_eq(b"secret-token", b"secret-tokeN"));
        assert!(!constant_time_eq(b"secret", b"secret-token"));
        assert!(constant_time_eq(b"", b""));
    }
}
