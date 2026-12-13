//! The encoding of a text file: UTF-8 (with or without a byte order mark) or UTF-16 (little
//! or big endian — what Windows PowerShell's `>` and Notepad's "Unicode" write). A file is
//! read in its encoding and written back in it; bytes that are none of these are binary.

use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
}

impl Encoding {
    /// For the status bar.
    pub fn label(self, bom: bool) -> &'static str {
        match (self, bom) {
            (Encoding::Utf8, false) => "UTF-8",
            (Encoding::Utf8, true) => "UTF-8 BOM",
            (Encoding::Utf16Le, _) => "UTF-16 LE",
            (Encoding::Utf16Be, _) => "UTF-16 BE",
        }
    }
}

/// A file's text and how it was stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decoded {
    /// Without the byte order mark.
    pub text: String,
    pub encoding: Encoding,
    pub bom: bool,
}

/// How many bytes are looked at to tell text from binary.
const SAMPLE: usize = 8000;

/// The text of `bytes`, or `None` when they are binary.
pub fn decode(bytes: &[u8]) -> Option<Decoded> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some(Decoded { text: String::from_utf8_lossy(rest).into_owned(), encoding: Encoding::Utf8, bom: true });
    }
    // UTF-32 starts like UTF-16 little endian: not taken for it.
    if bytes.starts_with(&[0xFF, 0xFE]) && !bytes.starts_with(&[0xFF, 0xFE, 0, 0]) {
        return Some(Decoded { text: utf16(&bytes[2..], Encoding::Utf16Le), encoding: Encoding::Utf16Le, bom: true });
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some(Decoded { text: utf16(&bytes[2..], Encoding::Utf16Be), encoding: Encoding::Utf16Be, bom: true });
    }
    let sample = &bytes[..bytes.len().min(SAMPLE)];
    if !sample.contains(&0) {
        return Some(Decoded { text: String::from_utf8_lossy(bytes).into_owned(), encoding: Encoding::Utf8, bom: false });
    }
    // UTF-16 without a mark: one byte of each pair zero for Latin text, the other almost never.
    let pairs = sample.len() / 2;
    if pairs < 2 {
        return None;
    }
    let zero_at = |odd: bool| sample.chunks_exact(2).filter(|p| p[odd as usize] == 0).count();
    let (even, odd) = (zero_at(false), zero_at(true));
    let encoding = if odd * 10 >= pairs * 6 && even * 20 <= pairs {
        Encoding::Utf16Le
    } else if even * 10 >= pairs * 6 && odd * 20 <= pairs {
        Encoding::Utf16Be
    } else {
        return None;
    };
    let text = utf16(bytes, encoding);
    let check: String = text.chars().take(SAMPLE / 2).collect();
    let controls = check.chars().filter(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r' | '\u{c}' | '\u{1b}')).count();
    (controls == 0).then_some(Decoded { text, encoding, bom: false })
}

fn utf16(bytes: &[u8], encoding: Encoding) -> String {
    let units = bytes.chunks_exact(2).map(|p| if encoding == Encoding::Utf16Be { u16::from_be_bytes([p[0], p[1]]) } else { u16::from_le_bytes([p[0], p[1]]) });
    char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect()
}

/// The bytes of `text` (without a mark) in an encoding.
pub fn encode(text: &str, encoding: Encoding, bom: bool) -> Vec<u8> {
    match encoding {
        Encoding::Utf8 => {
            let mut bytes = Vec::with_capacity(text.len() + 3);
            if bom {
                bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            bytes.extend_from_slice(text.as_bytes());
            bytes
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let big = encoding == Encoding::Utf16Be;
            let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
            if bom {
                bytes.extend_from_slice(if big { &[0xFE, 0xFF] } else { &[0xFF, 0xFE] });
            }
            for unit in text.encode_utf16() {
                bytes.extend_from_slice(&if big { unit.to_be_bytes() } else { unit.to_le_bytes() });
            }
            bytes
        }
    }
}

/// A text file as `read_to_string` gives it (its byte order mark kept as U+FEFF), whatever
/// its encoding.
pub fn read_string(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    let decoded = decode(&bytes).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, "not a text file"))?;
    Ok(if decoded.bom { format!("\u{feff}{}", decoded.text) } else { decoded.text })
}

/// Writes text as `std::fs::write` would (a leading U+FEFF is the byte order mark), in the
/// encoding the file already has: a UTF-16 file stays UTF-16.
pub fn write_string(path: &Path, text: impl AsRef<str>) -> std::io::Result<()> {
    let text = text.as_ref();
    let head = std::fs::File::open(path).ok().and_then(|file| {
        use std::io::Read;
        let mut sample = Vec::new();
        file.take(SAMPLE as u64).read_to_end(&mut sample).ok()?;
        decode(&sample)
    });
    match head.map(|d| d.encoding).unwrap_or_default() {
        Encoding::Utf8 => std::fs::write(path, text),
        encoding => {
            let bom = text.starts_with('\u{feff}');
            std::fs::write(path, encode(text.strip_prefix('\u{feff}').unwrap_or(text), encoding, bom))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_files_are_text() {
        let text = "--------- beginning of crash\r\n12-04 16:50:02.157 E AndroidRuntime: FATAL EXCEPTION: main — é\r\n";
        for (encoding, bom) in [(Encoding::Utf16Le, true), (Encoding::Utf16Be, true), (Encoding::Utf16Le, false), (Encoding::Utf16Be, false), (Encoding::Utf8, true), (Encoding::Utf8, false)] {
            let bytes = encode(text, encoding, bom);
            let decoded = decode(&bytes).unwrap_or_else(|| panic!("{encoding:?} {bom}"));
            assert_eq!(decoded, Decoded { text: text.to_string(), encoding, bom }, "{encoding:?} {bom}");
        }
        assert_eq!(&encode("A", Encoding::Utf16Le, true), &[0xFF, 0xFE, 0x41, 0]);
        assert_eq!(Encoding::Utf16Le.label(true), "UTF-16 LE");
    }

    #[test]
    fn binary_files_are_not_text() {
        let png = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 0x0D, b'I', b'H', b'D', b'R', 0, 0, 1, 0, 0, 0, 1, 0, 8, 6, 0, 0, 0];
        assert!(decode(&png).is_none());
        let utf32 = [0xFF, 0xFE, 0, 0, b'A', 0, 0, 0];
        assert!(decode(&utf32).is_none(), "UTF-32 is not taken for UTF-16");
        // Zeros at odd places but control characters once decoded: binary.
        let mut words = Vec::new();
        for unit in [0x0001u16, 0x0002, 0x0003, 0x0004, 0x0005, 0x0006] {
            words.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(decode(&words).is_none());
    }

    #[test]
    fn a_utf16_file_is_written_back_in_utf16() {
        let path = std::env::temp_dir().join(format!("nextide-textenc-{}.txt", std::process::id()));
        std::fs::write(&path, encode("class A {}\r\n", Encoding::Utf16Le, true)).unwrap();
        let raw = read_string(&path).unwrap();
        assert_eq!(raw, "\u{feff}class A {}\r\n");
        write_string(&path, &raw.replace('A', "B")).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), encode("class B {}\r\n", Encoding::Utf16Le, true));
        let _ = std::fs::remove_file(&path);
    }
}
