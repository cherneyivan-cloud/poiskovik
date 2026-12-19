//! Устаревшие офисные форматы (OLE/CFB): `.doc`, `.xls`, `.ppt`.
//!
//! Контейнер разбирает pure-Rust крейт `cfb`; извлечение текста:
//! - `.xls` — строки из BIFF-записи SST (общая таблица строк);
//! - `.ppt` — атомы `TextCharsAtom`/`TextBytesAtom` в записях презентации;
//! - `.doc` — эвристика: последовательности печатных ASCII и UTF-16LE.
//!
//! Это «best-effort»: для `.doc`/`.ppt` возможен мусор из служебных данных, но
//! поиск по содержимому становится заметно лучше, чем только имя файла.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use cfb::{CompoundFile, Stream};

use crate::indexer::parsers::{CP1251_HIGH, CP1252_HIGH, decode_single_byte};

/// Читает поток контейнера по первому подходящему имени.
fn read_stream(path: &Path, names: &[&str]) -> Option<Vec<u8>> {
    let file = File::open(path).ok()?;
    let mut comp = CompoundFile::open(file).ok()?;
    for name in names {
        let candidates = [name.to_string(), format!("/{name}")];
        for candidate in candidates {
            if let Ok(mut stream) = comp.open_stream(&candidate) {
                let mut buf = Vec::new();
                if stream.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                    return Some(buf);
                }
            }
        }
    }
    None
}

/// Текст `.xls`: строки из BIFF SST (BIFF8).
pub fn read_xls(path: &Path) -> Option<String> {
    let data = read_stream(path, &["Workbook", "Book"])?;
    let mut parts: Vec<String> = Vec::new();
    biff_sst(&data, &mut parts);
    if parts.is_empty() {
        return None;
    }
    Some(parts.join(" "))
}

fn biff_sst(stream: &[u8], out: &mut Vec<String>) {
    let mut pos = 0usize;
    while pos + 4 <= stream.len() {
        let id = u16::from_le_bytes([stream[pos], stream[pos + 1]]);
        let len = u16::from_le_bytes([stream[pos + 2], stream[pos + 3]]) as usize;
        let end = (pos + 4 + len).min(stream.len());
        if id == 0x00FC
            && let Some(data) = stream.get(pos + 4..end)
        {
            parse_sst(data, out);
        }
        pos = end;
    }
}

fn parse_sst(data: &[u8], out: &mut Vec<String>) {
    if data.len() < 8 {
        return;
    }
    let mut pos = 8usize; // total + unique counts
    while pos + 3 <= data.len() {
        let cch = u16::from_le_bytes([data[pos], data[pos + 1]]) as usize;
        let flags = data[pos + 2];
        pos += 3;
        if flags & 0x01 != 0 {
            // UTF-16LE
            let bytes = cch * 2;
            let Some(raw) = data.get(pos..pos + bytes) else {
                break;
            };
            out.push(decode_utf16(raw, true));
            pos += bytes;
        } else {
            let Some(raw) = data.get(pos..pos + cch) else {
                break;
            };
            out.push(String::from_utf8_lossy(raw).into_owned());
            pos += cch;
        }
        // Если включены rich-text/расширенные флаги — дальше формат сложнее, останавливаемся.
        if flags & 0x0C != 0 {
            break;
        }
    }
}

/// Текст `.ppt`: атомы TextCharsAtom (UTF-16) и TextBytesAtom (ANSI).
pub fn read_ppt(path: &Path) -> Option<String> {
    let data = read_stream(path, &["PowerPoint Document"])?;
    let mut out = String::new();
    walk_ppt_records(&data, 0, data.len(), 0, &mut out);
    if out.trim().is_empty() {
        return None;
    }
    Some(out)
}

fn walk_ppt_records(buf: &[u8], start: usize, end: usize, depth: usize, out: &mut String) {
    if depth > 40 {
        return;
    }
    let mut pos = start;
    while pos + 8 <= end {
        let ver_inst = u16::from_le_bytes([buf[pos], buf[pos + 1]]);
        let rec_type = u16::from_le_bytes([buf[pos + 2], buf[pos + 3]]);
        let len =
            u32::from_le_bytes([buf[pos + 4], buf[pos + 5], buf[pos + 6], buf[pos + 7]]) as usize;
        let data_start = pos + 8;
        let data_end = data_start.saturating_add(len).min(end);
        if data_end <= data_start && len > 0 {
            break;
        }
        match rec_type {
            4000 => {
                // TextCharsAtom — UTF-16LE.
                out.push_str(&decode_utf16(&buf[data_start..data_end], true));
                out.push(' ');
            }
            4008 => {
                // TextBytesAtom — 8-битный текст.
                out.push_str(&String::from_utf8_lossy(&buf[data_start..data_end]));
                out.push(' ');
            }
            _ if ver_inst & 0x000F == 0x000F => {
                // Контейнер: обходим вложенные записи.
                walk_ppt_records(buf, data_start, data_end, depth + 1, out);
            }
            _ => {}
        }
        pos = data_end;
    }
}

/// Текст `.doc`: эвристика — последовательности печатных символов в UTF-16LE и ASCII.
/// Максимальный размер WordDocument-потока для эвристического fallback без FIB
/// (старые/синтетические файлы). Настоящие .doc разбираются по таблице кусков.
const DOC_FALLBACK_MAX_BYTES: u64 = 4 * 1024 * 1024;

fn open_named_stream(comp: &mut CompoundFile<File>, names: &[&str]) -> Option<Stream<File>> {
    for name in names {
        let candidates = [name.to_string(), format!("/{name}")];
        for candidate in candidates {
            if let Ok(stream) = comp.open_stream(&candidate) {
                return Some(stream);
            }
        }
    }
    None
}

struct DocPiece {
    offset: u64,
    compressed: bool,
    chars: usize,
}

fn read_u16_le(data: &[u8], off: usize) -> Option<u16> {
    let b = data.get(off..off + 2)?;
    Some(u16::from_le_bytes([b[0], b[1]]))
}

fn read_u32_le(data: &[u8], off: usize) -> Option<u32> {
    let b = data.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Разбирает CLX из табличного потока Word: Prc-записи пропускаются, из Pcdt
/// достаётся PlcPcd (CP-массив + дескрипторы кусков текста).
fn parse_doc_clx(clx: &[u8]) -> Option<Vec<DocPiece>> {
    let mut pos = 0usize;
    loop {
        let tag = *clx.get(pos)?;
        match tag {
            0x01 => {
                let cb = read_u16_le(clx, pos + 1)? as usize;
                pos = pos.checked_add(3)?.checked_add(cb)?;
                if pos > clx.len() {
                    return None;
                }
            }
            0x02 => {
                let lcb = read_u32_le(clx, pos + 1)? as usize;
                let start = pos.checked_add(5)?;
                let end = start.checked_add(lcb)?;
                if lcb < 4 || end > clx.len() {
                    return None;
                }
                let plc = &clx[start..end];
                if !(plc.len() - 4).is_multiple_of(12) {
                    return None;
                }
                let n = (plc.len() - 4) / 12;
                let pcd_base = 4 * (n + 1);
                let mut pieces = Vec::with_capacity(n);
                for i in 0..n {
                    let cp_start = read_u32_le(plc, i * 4)?;
                    let cp_end = read_u32_le(plc, (i + 1) * 4)?;
                    if cp_end <= cp_start {
                        continue;
                    }
                    let pcd = plc.get(pcd_base + i * 8..pcd_base + i * 8 + 8)?;
                    let fc_raw = read_u32_le(pcd, 2)?;
                    let compressed = fc_raw & 0x4000_0000 != 0;
                    let fc = fc_raw & 0x3FFF_FFFF;
                    let offset = if compressed {
                        u64::from(fc / 2)
                    } else {
                        u64::from(fc)
                    };
                    pieces.push(DocPiece {
                        offset,
                        compressed,
                        chars: (cp_end - cp_start) as usize,
                    });
                }
                return Some(pieces);
            }
            _ => return None,
        }
    }
}

fn decode_legacy_ansi(bytes: &[u8]) -> String {
    let high = bytes.iter().filter(|b| **b >= 0x80).count();
    if high == 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    let cp1251 = decode_single_byte(bytes, &CP1251_HIGH);
    let cyrillic = cp1251
        .chars()
        .filter(|c| ('\u{0400}'..='\u{04FF}').contains(c))
        .count();
    if cyrillic + 1 >= high {
        cp1251
    } else {
        decode_single_byte(bytes, &CP1252_HIGH)
    }
}

fn normalize_doc_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\r' | '\u{000b}' | '\u{000c}' => out.push('\n'),
            '\u{0007}' => out.push('\t'),
            '\n' | '\t' => out.push(ch),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Достаёт текст .doc по FIB и CLX (таблица кусков Word 97+). Читает только
/// служебные поля и сами куски текста, не загружая поток с картинками целиком.
fn read_doc_from_fib(comp: &mut CompoundFile<File>) -> Option<String> {
    let mut wd = open_named_stream(comp, &["WordDocument"])?;
    let wd_len = wd.seek(SeekFrom::End(0)).ok()?;
    if wd_len < 64 {
        return None;
    }
    wd.seek(SeekFrom::Start(0)).ok()?;
    let header_len = wd_len.min(8192) as usize;
    let mut fib = vec![0u8; header_len];
    wd.read_exact(&mut fib).ok()?;
    if read_u16_le(&fib, 0)? != 0xA5EC {
        return None;
    }
    let csw = read_u16_le(&fib, 32)? as usize;
    let off_cslw = 34usize.checked_add(csw.checked_mul(2)?)?;
    let cslw = read_u16_le(&fib, off_cslw)? as usize;
    let off_cb = off_cslw.checked_add(2)?.checked_add(cslw.checked_mul(4)?)?;
    let cb_rg_fc_lcb = read_u16_le(&fib, off_cb)? as usize;
    let off_pairs = off_cb.checked_add(2)?;
    // fcClx/lcbClx — 34-я пара (индекс 33) в FibRgFcLcb97.
    if cb_rg_fc_lcb <= 33 {
        return None;
    }
    let off_clx = off_pairs.checked_add(33 * 8)?;
    let fc_clx = read_u32_le(&fib, off_clx)? as u64;
    let lcb_clx = read_u32_le(&fib, off_clx + 4)? as usize;
    if lcb_clx == 0 {
        return None;
    }
    let flags = read_u16_le(&fib, 10)?;
    let table_name = if flags & 0x0200 != 0 {
        "1Table"
    } else {
        "0Table"
    };
    let pieces = {
        let mut table = open_named_stream(comp, &[table_name])?;
        let len = table.seek(SeekFrom::End(0)).ok()?;
        if fc_clx.checked_add(lcb_clx as u64)? > len {
            return None;
        }
        table.seek(SeekFrom::Start(fc_clx)).ok()?;
        let mut clx = vec![0u8; lcb_clx];
        table.read_exact(&mut clx).ok()?;
        parse_doc_clx(&clx)?
    };
    let mut out = String::new();
    let mut reads = 0usize;
    for piece in pieces {
        let byte_len = if piece.compressed {
            piece.chars
        } else {
            piece.chars.checked_mul(2)?
        };
        if piece.offset.checked_add(byte_len as u64)? > wd_len {
            continue;
        }
        wd.seek(SeekFrom::Start(piece.offset)).ok()?;
        let mut raw = vec![0u8; byte_len];
        wd.read_exact(&mut raw).ok()?;
        let text = if piece.compressed {
            decode_legacy_ansi(&raw)
        } else {
            decode_utf16(&raw, true)
        };
        out.push_str(&text);
        reads += 1;
    }
    if reads == 0 {
        return None;
    }
    let out = normalize_doc_text(&out);
    if out.trim().is_empty() {
        None
    } else {
        Some(out)
    }
}

/// Текст `.doc`: Word 97+ разбирается по FIB/CLX; для старых/синтетических
/// потоков без FIB остаётся ограниченный эвристический разбор (чтобы не
/// вытаскивать мегабайты «текста» из двоичных картинок и вложений).
pub fn read_doc(path: &Path) -> Option<String> {
    let file = File::open(path).ok()?;
    let mut comp = CompoundFile::open(file).ok()?;
    if let Some(text) = read_doc_from_fib(&mut comp) {
        return Some(text);
    }
    let mut wd = open_named_stream(&mut comp, &["WordDocument"])?;
    let len = wd.seek(SeekFrom::End(0)).ok()?;
    if len > DOC_FALLBACK_MAX_BYTES {
        return None;
    }
    wd.seek(SeekFrom::Start(0)).ok()?;
    let mut data = Vec::with_capacity(len as usize);
    wd.read_to_end(&mut data).ok()?;
    let mut parts: Vec<String> = Vec::new();
    collect_utf16_runs(&data, &mut parts);
    collect_ascii_runs(&data, &mut parts);
    if parts.is_empty() {
        return None;
    }
    Some(parts.join(" "))
}

fn collect_utf16_runs(data: &[u8], out: &mut Vec<String>) {
    let mut current = String::new();
    let mut i = 0usize;
    while i + 1 < data.len() {
        let unit = u16::from_le_bytes([data[i], data[i + 1]]);
        let ch = char::from_u32(u32::from(unit));
        if let Some(c) = ch
            && is_text_char(c)
        {
            current.push(c);
            i += 2;
            continue;
        }
        if current.chars().count() >= 4 {
            out.push(std::mem::take(&mut current));
        } else {
            current.clear();
        }
        i += 2;
    }
    if current.chars().count() >= 4 {
        out.push(current);
    }
}

fn collect_ascii_runs(data: &[u8], out: &mut Vec<String>) {
    let mut current = String::new();
    for &b in data {
        if (0x20..0x7f).contains(&b) || b == b'\t' {
            current.push(b as char);
        } else {
            if current.chars().count() >= 5 {
                out.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if current.chars().count() >= 5 {
        out.push(current);
    }
}

fn is_text_char(c: char) -> bool {
    c.is_alphanumeric() || c == ' ' || c.is_ascii_punctuation() || c == '«' || c == '»'
}

fn decode_utf16(bytes: &[u8], little_endian: bool) -> String {
    let mut units = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.as_chunks::<2>().0 {
        units.push(if little_endian {
            u16::from_le_bytes(*pair)
        } else {
            u16::from_be_bytes(*pair)
        });
    }
    String::from_utf16_lossy(&units)
}

/// Содержимое письма Outlook `.msg`.
#[derive(Debug, Clone)]
pub struct MsgContent {
    pub meta: crate::core::EmailMeta,
    pub body: String,
}

/// Читает письмо `.msg`: свойства MAPI (`__substg1.0_XXXXYYYY`) + тело.
///
/// Поддержаны Subject (0037), SenderName (0C1A), SenderEmailAddress (0C1F),
/// DisplayTo (0E04), DisplayCc (0E03), Body (1000), HtmlBody (1013).
pub fn read_msg(path: &Path) -> Option<MsgContent> {
    let file = File::open(path).ok()?;
    let mut comp = CompoundFile::open(file).ok()?;

    // Сначала собираем имена потоков свойств (immutable-заимствование),
    // затем читаем их (mutable).
    let mut entries: Vec<String> = Vec::new();
    for entry in comp.walk() {
        if entry.is_stream() {
            let p = entry.path().to_string_lossy().into_owned();
            let name = p.rsplit(['/', '\\']).next().unwrap_or("");
            if name.starts_with("__substg1.0_") && name.len() >= 20 {
                entries.push(p);
            }
        }
    }

    let mut props: std::collections::HashMap<(u16, String), Vec<u8>> =
        std::collections::HashMap::new();
    for p in entries {
        let name = p.rsplit(['/', '\\']).next().unwrap_or("").to_string();
        let Ok(id) = u16::from_str_radix(&name[12..16], 16) else {
            continue;
        };
        let type_hex = name[16..20].to_ascii_lowercase();
        let Ok(mut stream) = comp.open_stream(&p) else {
            continue;
        };
        let mut buf = Vec::new();
        if stream.read_to_end(&mut buf).is_ok() {
            props.insert((id, type_hex), buf);
        }
    }

    let get = |id: u16| -> Option<String> {
        if let Some(bytes) = props.get(&(id, "001f".to_string())) {
            return Some(decode_utf16(bytes, true));
        }
        props
            .get(&(id, "001e".to_string()))
            .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
    };

    let subject = get(0x0037).unwrap_or_default();
    let sender_name = get(0x0C1A).unwrap_or_default();
    let sender_email = get(0x0C1F).unwrap_or_default();
    let to = get(0x0E04).unwrap_or_default();
    let cc = get(0x0E03).unwrap_or_default();
    let body = get(0x1000)
        .or_else(|| get(0x1013).map(|html| crate::indexer::parsers::html_to_text(&html)))
        .unwrap_or_default();

    let from = if sender_email.trim().is_empty() {
        sender_name
    } else {
        sender_email
    };
    if from.trim().is_empty() && subject.trim().is_empty() && body.trim().is_empty() {
        return None;
    }
    Some(MsgContent {
        meta: crate::core::EmailMeta {
            from,
            to,
            cc,
            bcc: String::new(),
            subject,
        },
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn write_cfb(path: &Path, stream: &str, data: &[u8]) {
        let file = File::create(path).unwrap();
        let mut comp = CompoundFile::create(file).unwrap();
        let name = format!("/{stream}");
        {
            let mut s = comp.create_stream(&name).unwrap();
            s.write_all(data).unwrap();
        }
        comp.flush().unwrap();
    }

    #[test]
    fn xls_sst_is_extracted() {
        let dir = std::env::temp_dir().join("poiskovik_xls_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.xls");
        // BIFF SST-запись: total=1, unique=1, строка "zebraxls" в UTF-16LE.
        let mut sst = Vec::new();
        sst.extend_from_slice(&1u32.to_le_bytes());
        sst.extend_from_slice(&1u32.to_le_bytes());
        sst.extend_from_slice(&8u16.to_le_bytes()); // cch
        sst.push(0x01); // fHighByte
        for u in "zebraxls".encode_utf16() {
            sst.extend_from_slice(&u.to_le_bytes());
        }
        let mut biff = Vec::new();
        biff.extend_from_slice(&0x00FCu16.to_le_bytes());
        biff.extend_from_slice(&(sst.len() as u16).to_le_bytes());
        biff.extend_from_slice(&sst);
        write_cfb(&path, "Workbook", &biff);
        let text = read_xls(&path).expect("xls");
        assert!(text.contains("zebraxls"), "текст: {text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ppt_text_atom_is_extracted() {
        let dir = std::env::temp_dir().join("poiskovik_ppt_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.ppt");
        let text = "zebrappt slide";
        let mut rec = Vec::new();
        // TextCharsAtom (4000), recVer=0.
        rec.extend_from_slice(&0x0000u16.to_le_bytes());
        rec.extend_from_slice(&4000u16.to_le_bytes());
        rec.extend_from_slice(&((text.len() as u32) * 2).to_le_bytes());
        for u in text.encode_utf16() {
            rec.extend_from_slice(&u.to_le_bytes());
        }
        write_cfb(&path, "PowerPoint Document", &rec);
        let found = read_ppt(&path).expect("ppt");
        assert!(found.contains("zebrappt"), "текст: {found}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_fib_piece_table_extracts_only_text_pieces() {
        let dir = std::env::temp_dir().join("poiskovik_doc_fib_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("real.doc");

        // WordDocument: FIB (wIdent/nFib + FibRgFcLcb97 с fcClx на 34-й паре).
        let mut wd = vec![0u8; 1024];
        wd[0..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
        wd[2..4].copy_from_slice(&0x00C1u16.to_le_bytes());
        wd[10..12].copy_from_slice(&0x0200u16.to_le_bytes()); // 1Table
        wd[32..34].copy_from_slice(&14u16.to_le_bytes()); // csw
        wd[62..64].copy_from_slice(&22u16.to_le_bytes()); // cslw
        wd[152..154].copy_from_slice(&93u16.to_le_bytes()); // cbRgFcLcb
        let off_clx = 154 + 33 * 8;

        // Текст 1: UTF-16LE "Hello " по смещению 1024.
        let p1 = "Hello ";
        let p1_bytes: Vec<u8> = p1.encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        let off1 = wd.len() as u32;
        wd.extend_from_slice(&p1_bytes);
        // Текст 2: сжатый ANSI CP1251 "мир" по смещению 2048.
        wd.resize(2048, 0);
        let off2 = wd.len() as u32;
        wd.extend_from_slice(&[0xEC, 0xE8, 0xF0]);
        // Мусор/картинка: двоичные данные, похожие на текст (не должны попасть).
        wd.resize(8192, 0);
        for (k, b) in wd[4096..8192].iter_mut().enumerate() {
            *b = b'A' + ((k + 4096) % 26) as u8;
        }

        let n = 2usize;
        let mut plc = Vec::new();
        for cp in [
            0u32,
            p1.chars().count() as u32,
            (p1.chars().count() + 3) as u32,
        ] {
            plc.extend_from_slice(&cp.to_le_bytes());
        }
        // PCD1: fc=off1 (несжатый), PCD2: fcCompressed = (off2 << 1)|0x40000000.
        plc.extend_from_slice(&[0, 0]);
        plc.extend_from_slice(&off1.to_le_bytes());
        plc.extend_from_slice(&[0, 0]);
        plc.extend_from_slice(&[0, 0]);
        plc.extend_from_slice(&((off2 << 1) | 0x4000_0000).to_le_bytes());
        plc.extend_from_slice(&[0, 0]);
        assert_eq!(plc.len(), 4 * (n + 1) + 8 * n);

        // CLX: Prc (пропускается) + Pcdt.
        let mut clx = vec![0x01, 2, 0, 0xAA, 0xBB];
        clx.push(0x02);
        clx.extend_from_slice(&(plc.len() as u32).to_le_bytes());
        clx.extend_from_slice(&plc);
        let fc_clx = 17u32;
        let mut table = vec![0u8; fc_clx as usize];
        table.extend_from_slice(&clx);
        wd[off_clx..off_clx + 4].copy_from_slice(&fc_clx.to_le_bytes());
        wd[off_clx + 4..off_clx + 8].copy_from_slice(&(clx.len() as u32).to_le_bytes());

        {
            let file = File::create(&path).unwrap();
            let mut comp = CompoundFile::create(file).unwrap();
            {
                let mut s = comp.create_stream("/WordDocument").unwrap();
                s.write_all(&wd).unwrap();
            }
            {
                let mut s = comp.create_stream("/1Table").unwrap();
                s.write_all(&table).unwrap();
            }
            comp.flush().unwrap();
        }
        let text = read_doc(&path).expect("doc");
        assert!(text.contains("Hello"), "текст: {text}");
        assert!(text.contains("мир"), "текст: {text}");
        assert!(
            !text.contains("ABCDEFGHIJKLMNOP"),
            "мусор не должен попасть: {text}"
        );
        assert!(text.len() < 64, "лишний мусор: {text:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn doc_utf16_runs_are_extracted() {
        let dir = std::env::temp_dir().join("poiskovik_doc_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.doc");
        let mut data = vec![0u8; 16];
        for u in "zebradoc text".encode_utf16() {
            data.extend_from_slice(&u.to_le_bytes());
        }
        data.extend_from_slice(&[0, 0, 0, 0]);
        write_cfb(&path, "WordDocument", &data);
        let found = read_doc(&path).expect("doc");
        assert!(found.contains("zebradoc"), "текст: {found}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_cfb_is_rejected() {
        let dir = std::env::temp_dir().join("poiskovik_ole_bad");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("bad.doc");
        std::fs::write(&path, b"not a compound file").unwrap();
        assert!(read_doc(&path).is_none());
        assert!(read_xls(&path).is_none());
        assert!(read_ppt(&path).is_none());
        assert!(read_msg(&path).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn msg_properties_are_extracted() {
        let dir = std::env::temp_dir().join("poiskovik_msg_test");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.msg");
        {
            let file = File::create(&path).unwrap();
            let mut comp = CompoundFile::create(file).unwrap();
            let mut add = |name: &str, text: &str| {
                let mut s = comp.create_stream(format!("/{name}").as_str()).unwrap();
                for u in text.encode_utf16() {
                    s.write_all(&u.to_le_bytes()).unwrap();
                }
            };
            add("__substg1.0_0037001F", "zebramsg subject");
            add("__substg1.0_0C1F001F", "zebramsgsender@example.com");
            add("__substg1.0_0E04001F", "zebramsgto@example.com");
            add("__substg1.0_1000001F", "zebramsg body text");
            comp.flush().unwrap();
        }
        let mail = read_msg(&path).expect("msg");
        assert_eq!(mail.meta.subject, "zebramsg subject");
        assert!(mail.meta.from.contains("zebramsgsender"));
        assert!(mail.meta.to.contains("zebramsgto"));
        assert!(mail.body.contains("zebramsg body"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_cfb_does_not_panic() {
        let dir = std::env::temp_dir().join("poiskovik_cfb_trunc");
        std::fs::create_dir_all(&dir).unwrap();
        let good = dir.join("good.doc");
        write_cfb(&good, "WordDocument", b"zebradoc text data here");
        let bytes = std::fs::read(&good).unwrap();
        let bad = dir.join("bad.doc");
        std::fs::write(&bad, &bytes[..bytes.len().min(200)]).unwrap();
        // Не должно паниковать; допустим None или частичный текст.
        let _ = read_doc(&bad);
        let _ = read_xls(&bad);
        let _ = read_ppt(&bad);
        let _ = read_msg(&bad);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
