//! The text of an RTF file (WordPad, Word): paragraphs, line breaks and tabs, Unicode (`\uN`) and
//! code-page characters (`\'hh`, with `\ansicpg`, so GBK files written by Chinese WordPad read
//! right). Font, colour and style tables, pictures and other hidden destinations are skipped.
//! Editing RTF keeps its formatting only in WordPad or Word, so changes go through `file.show`
//! or `document.open`; this module only reads.

/// Destinations whose content is not document text.
const SKIP: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "datastore",
    "xmlnstbl",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "generator",
    "filetbl",
    "revtbl",
    "header",
    "footer",
    "headerl",
    "headerr",
    "footerl",
    "footerr",
    "fldinst",
    "bkmkstart",
    "bkmkend",
    "mmathPr",
    "pgdsctbl",
];

struct Group {
    skip: bool,
    /// `\ucN`: characters to drop after a `\u`.
    uc: usize,
    /// Code page of the font in use (`\fN` whose `\fcharset` names one), over `\ansicpg`.
    cp: Option<&'static encoding_rs::Encoding>,
}

/// Plain text of an RTF document; an error when it is not RTF.
pub fn to_text(bytes: &[u8]) -> Result<String, String> {
    if !bytes.starts_with(b"{\\rtf") {
        return Err("the file is not RTF (it does not start with {\\rtf)".into());
    }
    let mut out = String::new();
    let fonts = font_charsets(bytes);
    let mut stack = vec![Group {
        skip: false,
        uc: 1,
        cp: None,
    }];
    let mut codepage: &'static encoding_rs::Encoding = encoding_rs::WINDOWS_1252;
    // Bytes of `\'hh` escapes waiting to be decoded together (a GBK character is two of them).
    let mut pending: Vec<u8> = Vec::new();
    let mut skip_chars = 0usize;
    let mut i = 0;
    let flush = |pending: &mut Vec<u8>, out: &mut String, cp: &'static encoding_rs::Encoding| {
        if !pending.is_empty() {
            out.push_str(&cp.decode_without_bom_handling(pending).0);
            pending.clear();
        }
    };
    while i < bytes.len() {
        let skip = stack.last().is_some_and(|g| g.skip);
        let cp_now = stack.last().and_then(|g| g.cp).unwrap_or(codepage);
        match bytes[i] {
            b'{' => {
                flush(&mut pending, &mut out, cp_now);
                let (skip, uc, cp) = stack.last().map_or((false, 1, None), |g| (g.skip, g.uc, g.cp));
                stack.push(Group { skip, uc, cp });
                i += 1;
                // `{\*\dest …}`: an optional destination, never text.
                if bytes[i..].starts_with(b"\\*") {
                    if let Some(g) = stack.last_mut() {
                        g.skip = true;
                    }
                    i += 2;
                }
            }
            b'}' => {
                flush(&mut pending, &mut out, cp_now);
                stack.pop();
                if stack.is_empty() {
                    break;
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                let Some(&c) = bytes.get(i) else { break };
                if c == b'\'' {
                    let hex = bytes.get(i + 1..i + 3).and_then(|h| std::str::from_utf8(h).ok());
                    i += 3;
                    if let Some(b) = hex.and_then(|h| u8::from_str_radix(h, 16).ok())
                        && !skip
                    {
                        if skip_chars > 0 {
                            skip_chars -= 1;
                        } else {
                            pending.push(b);
                        }
                    }
                    continue;
                }
                flush(&mut pending, &mut out, cp_now);
                if !c.is_ascii_alphabetic() {
                    // Control symbols: \\ \{ \} and \~ (non-breaking space), \- \_ (hyphens).
                    if !skip {
                        match c {
                            b'\\' | b'{' | b'}' => out.push(c as char),
                            b'~' => out.push('\u{a0}'),
                            b'_' => out.push('-'),
                            b'\n' | b'\r' => out.push('\n'),
                            _ => {}
                        }
                    }
                    i += 1;
                    continue;
                }
                let start = i;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                let word = std::str::from_utf8(&bytes[start..i]).unwrap_or("");
                let num_start = i;
                if i < bytes.len() && (bytes[i] == b'-' || bytes[i].is_ascii_digit()) {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                let param: Option<i32> = std::str::from_utf8(&bytes[num_start..i])
                    .ok()
                    .and_then(|s| s.parse().ok());
                if bytes.get(i) == Some(&b' ') {
                    i += 1;
                }
                if SKIP.contains(&word) {
                    if let Some(g) = stack.last_mut() {
                        g.skip = true;
                    }
                    continue;
                }
                match word {
                    "ansicpg" => {
                        if let Some(cp) = param.and_then(|p| codepage_of(p as u16)) {
                            codepage = cp;
                        }
                    }
                    "f" if !skip => {
                        let cp = param.and_then(|n| fonts.get(&n)).copied();
                        if let Some(g) = stack.last_mut() {
                            g.cp = cp;
                        }
                    }
                    "uc" => {
                        if let Some(g) = stack.last_mut() {
                            g.uc = param.unwrap_or(1).max(0) as usize;
                        }
                    }
                    "u" if !skip => {
                        let v = param.unwrap_or(0);
                        let v = if v < 0 { v + 65536 } else { v } as u32;
                        if let Some(ch) = char::from_u32(v) {
                            out.push(ch);
                        }
                        skip_chars = stack.last().map_or(1, |g| g.uc);
                    }
                    "par" | "line" | "sect" | "page" if !skip => out.push('\n'),
                    "tab" | "cell" if !skip => out.push('\t'),
                    "row" if !skip => out.push('\n'),
                    "emdash" if !skip => out.push('—'),
                    "endash" if !skip => out.push('–'),
                    "lquote" if !skip => out.push('‘'),
                    "rquote" if !skip => out.push('’'),
                    "ldblquote" if !skip => out.push('“'),
                    "rdblquote" if !skip => out.push('”'),
                    "bullet" if !skip => out.push('•'),
                    _ => {}
                }
            }
            b'\r' | b'\n' => i += 1,
            b => {
                flush(&mut pending, &mut out, cp_now);
                if !skip {
                    if skip_chars > 0 {
                        skip_chars -= 1;
                    } else {
                        out.push(b as char);
                    }
                }
                i += 1;
            }
        }
    }
    flush(&mut pending, &mut out, codepage);
    Ok(out.trim_end().to_owned())
}

/// `\fcharset` of every font in the font table, as the code page its `\'hh` bytes are in (Word
/// writes Chinese as GBK bytes under a font with `\fcharset134`, and `\ansicpg0`).
fn font_charsets(bytes: &[u8]) -> std::collections::HashMap<i32, &'static encoding_rs::Encoding> {
    let mut map = std::collections::HashMap::new();
    let Some(start) = bytes.windows(8).position(|w| w == b"\\fonttbl") else {
        return map;
    };
    // The table ends where its group closes.
    let mut depth = 1i32;
    let mut end = start;
    while end < bytes.len() && depth > 0 {
        match bytes[end] {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        end += 1;
    }
    let table = &bytes[start..end];
    let number = |at: usize| -> Option<i32> {
        let digits: Vec<u8> = table[at..]
            .iter()
            .copied()
            .take_while(u8::is_ascii_digit)
            .collect();
        std::str::from_utf8(&digits).ok()?.parse().ok()
    };
    let mut font: Option<i32> = None;
    for i in 0..table.len().saturating_sub(2) {
        if table[i] != b'\\' || table[i + 1] != b'f' {
            continue;
        }
        if table[i + 2].is_ascii_digit() {
            font = number(i + 2);
        } else if table[i..].starts_with(b"\\fcharset") {
            let cp = number(i + 9).and_then(charset_codepage).and_then(codepage_of);
            if let (Some(f), Some(cp)) = (font, cp) {
                map.insert(f, cp);
            }
        }
    }
    map
}

/// The Windows code page of an RTF `\fcharset`.
fn charset_codepage(charset: i32) -> Option<u16> {
    Some(match charset {
        0 => 1252,
        128 => 932,
        129 => 949,
        134 => 936,
        136 => 950,
        204 => 1251,
        238 => 1250,
        _ => return None,
    })
}

fn codepage_of(cp: u16) -> Option<&'static encoding_rs::Encoding> {
    Some(match cp {
        936 => encoding_rs::GBK,
        950 => encoding_rs::BIG5,
        932 => encoding_rs::SHIFT_JIS,
        949 => encoding_rs::EUC_KR,
        1250 => encoding_rs::WINDOWS_1250,
        1251 => encoding_rs::WINDOWS_1251,
        1252 => encoding_rs::WINDOWS_1252,
        65001 => encoding_rs::UTF_8,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wordpad_text_comes_out_with_paragraphs_and_chinese() {
        // As Chinese WordPad writes it: GBK bytes as \'hh, a font table, \uN with a fallback.
        let rtf = br"{\rtf1\ansi\ansicpg936\deff0{\fonttbl{\f0\fnil\fcharset134 \'cb\'ce\'cc\'e5;}}
{\colortbl ;\red255\green0\blue0;}
{\*\generator Riched20 10.0.22621}\viewkind4\uc1
\pard\f0\fs22\'c4\'e3\'ba\'c3\par
Second \b bold\b0  line\tab end\par
\u8364?uro \{x\}\par
}";
        let text = to_text(rtf).expect("rtf");
        assert_eq!(text, "你好\nSecond bold line\tend\n€uro {x}");
        assert!(to_text(b"hello").is_err());
        // As Word writes it: \ansicpg0, the GBK bytes under a font with \fcharset134.
        let word = br"{\rtf1\ansi\ansicpg0\uc2{\fonttbl{\f0\froman\fcharset0 Times;}{\f31505\fnil\fcharset134 \'b5\'c8\'cf\'df;}}
{\pard {\loch\af0\hich\af0\dbch\f31505 \'b5\'da\'b6\'fe\'d2\'b3}{\f0  ok \u8364\'80\'80}\par}}";
        assert_eq!(to_text(word).expect("word"), "第二页 ok €");
    }
}
