//! 最小 base64（标准字母表，容忍换行、空格与缺失的 `=`）。
//!
//! 只为一件事存在：Easy Deploy 的导出件是**原始二进制**（AES 密文，只是扩展名叫 .json），
//! 面板用 `<input type="file">` 读到的是字节，必须能原样送进 wasm。
//! 为 40 行代码引一个第三方 crate 不划算，这里自带一份并配往返测试。

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

pub fn encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        s.push(ALPHABET[(n >> 18) as usize & 63] as char);
        s.push(ALPHABET[(n >> 12) as usize & 63] as char);
        s.push(if chunk.len() > 1 { ALPHABET[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if chunk.len() > 2 { ALPHABET[n as usize & 63] as char } else { '=' });
    }
    s
}

pub fn decode(text: &str) -> Result<Vec<u8>, String> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for (i, byte) in text.bytes().enumerate() {
        let v = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return Err(format!("不是合法的 base64（第 {} 个字符）", i + 1)),
        };
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
            buf &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_every_length_class() {
        let data: Vec<u8> = (0..=255u8).cycle().take(1000).collect();
        for len in [0, 1, 2, 3, 4, 5, 127, 999, 1000] {
            let src = &data[..len];
            let text = encode(src);
            assert_eq!(decode(&text).unwrap(), src, "len={len}");
        }
    }

    #[test]
    fn matches_known_vectors_and_tolerates_wrapping() {
        assert_eq!(encode(b"Man"), "TWFu");
        assert_eq!(encode(b"Ma"), "TWE=");
        assert_eq!(encode(b"M"), "TQ==");
        assert_eq!(decode("TWFu").unwrap(), b"Man");
        assert_eq!(decode("TWE").unwrap(), b"Ma", "缺 = 也要能解");
        assert_eq!(decode("TWFu\nTWE=").unwrap(), b"ManMa");
        assert!(decode("TW$u").is_err());
    }
}
