//! Writes a text as JSON, as `serde_json` does and several times faster: an answer is one long text of
//! source code, whose line ends, tabs and quotes are escaped.

/// What stands after the `\` for a byte that JSON wants escaped (`u` for its number), or 0.
const ESCAPES: [u8; 256] = {
    let mut escapes = [0; 256];
    let mut control = 0;
    while control < 0x20 {
        escapes[control] = b'u';
        control += 1;
    }
    escapes[0x08] = b'b';
    escapes[b'\t' as usize] = b't';
    escapes[b'\n' as usize] = b'n';
    escapes[0x0C] = b'f';
    escapes[b'\r' as usize] = b'r';
    escapes[b'"' as usize] = b'"';
    escapes[b'\\' as usize] = b'\\';
    escapes
};

fn write_byte(out: &mut Vec<u8>, byte: u8) {
    match ESCAPES[usize::from(byte)] {
        0 => out.push(byte),
        b'u' => {
            let digit = |value: u8| b"0123456789abcdef"[usize::from(value)];
            out.extend_from_slice(&[b'\\', b'u', b'0', b'0', digit(byte >> 4), digit(byte & 15)]);
        }
        escape => out.extend_from_slice(&[b'\\', escape]),
    }
}

/// Adds `text` in quotes.
pub fn write_text(out: &mut Vec<u8>, text: &str) {
    out.push(b'"');
    let bytes = text.as_bytes();
    let done = write_wide(out, bytes);
    for byte in &bytes[done..] {
        write_byte(out, *byte);
    }
    out.push(b'"');
}

/// Adds the bytes, as many as go 16 at a time, and returns how many that were.
#[cfg(target_arch = "x86_64")]
fn write_wide(out: &mut Vec<u8>, bytes: &[u8]) -> usize {
    use std::arch::x86_64::*;

    const WIDTH: usize = 16;
    let mut at = 0;
    while let Some(chunk) = bytes.get(at..at + WIDTH) {
        out.reserve(WIDTH);
        // SAFETY: every x86-64 processor has SSE2. It reads the 16 bytes of `chunk` and writes them to
        // the end of `out`, which has room for them, and the new length covers only bytes written.
        let plain = unsafe {
            let here = _mm_loadu_si128(chunk.as_ptr().cast());
            _mm_storeu_si128(out.as_mut_ptr().add(out.len()).cast(), here);
            let quote = _mm_cmpeq_epi8(here, _mm_set1_epi8(b'"' as i8));
            let slash = _mm_cmpeq_epi8(here, _mm_set1_epi8(b'\\' as i8));
            let control = _mm_cmpeq_epi8(_mm_min_epu8(here, _mm_set1_epi8(0x1F)), here);
            let escaped = _mm_or_si128(_mm_or_si128(quote, slash), control);
            let plain = (_mm_movemask_epi8(escaped) as u32 | 1 << WIDTH).trailing_zeros() as usize;
            out.set_len(out.len() + plain);
            plain
        };
        at += plain;
        if plain < WIDTH {
            // They come in rows: a line end, then the tabs of the next line.
            while let Some(byte) = bytes
                .get(at)
                .filter(|byte| ESCAPES[usize::from(**byte)] != 0)
            {
                write_byte(out, *byte);
                at += 1;
            }
        }
    }
    at
}

#[cfg(not(target_arch = "x86_64"))]
fn write_wide(_: &mut Vec<u8>, _: &[u8]) -> usize {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_is_written_as_serde_json_writes_it() {
        let every: String = (0..=0x7Fu8)
            .map(char::from)
            .chain("é€😀\u{7f}\u{80}".chars())
            .collect();
        let line = "\tlocal name = \"a\\\\b\" -- ção\r\n\t\t";
        let mut texts = vec![
            String::new(),
            every.clone(),
            every.repeat(3),
            line.repeat(40),
        ];
        // Each length, so that each byte stands at each place of a wide step and past the last one.
        for from in 0..40 {
            let shifted = "x".repeat(from) + &every;
            texts.extend(
                (from..shifted.len()).filter_map(|to| Some(shifted.get(..to)?.to_string())),
            );
        }
        for text in texts {
            let mut out = b"before".to_vec();
            write_text(&mut out, &text);
            let expected = format!("before{}", serde_json::to_string(&text).expect("JSON"));
            assert_eq!(String::from_utf8(out).expect("text"), expected);
        }
    }
}
