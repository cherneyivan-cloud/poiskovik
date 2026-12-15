//! Генерирует OLE/CFB-фикстуры `.doc`/`.xls`/`.ppt` в `tests/corpus/` для golden-тестов.
//!
//! Запуск: `cargo run --example make_legacy_fixtures`
//! (нужен один раз; файлы затем лежат в репозитории).

use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

fn write_cfb(path: &PathBuf, stream: &str, data: &[u8]) {
    let file = File::create(path).expect("создать файл");
    let mut comp = cfb::CompoundFile::create(file).expect("создать CFB");
    let name = format!("/{stream}");
    {
        let mut s = comp.create_stream(&name).expect("создать поток");
        s.write_all(data).expect("записать поток");
    }
    comp.flush().expect("flush");
}

fn main() {
    let corpus = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("corpus");

    // .doc — UTF-16LE текст в потоке WordDocument.
    let mut doc = vec![0u8; 16];
    for u in "zebralegacydoc text in a Word document".encode_utf16() {
        doc.extend_from_slice(&u.to_le_bytes());
    }
    doc.extend_from_slice(&[0, 0, 0, 0]);
    write_cfb(&corpus.join("legacy.doc"), "WordDocument", &doc);

    // .xls — BIFF SST со строкой.
    let mut sst = Vec::new();
    sst.extend_from_slice(&1u32.to_le_bytes());
    sst.extend_from_slice(&1u32.to_le_bytes());
    let text = "zebralegacyxls cell";
    sst.extend_from_slice(&(text.encode_utf16().count() as u16).to_le_bytes());
    sst.push(0x01);
    for u in text.encode_utf16() {
        sst.extend_from_slice(&u.to_le_bytes());
    }
    let mut biff = Vec::new();
    biff.extend_from_slice(&0x00FCu16.to_le_bytes());
    biff.extend_from_slice(&(sst.len() as u16).to_le_bytes());
    biff.extend_from_slice(&sst);
    write_cfb(&corpus.join("legacy.xls"), "Workbook", &biff);

    // .ppt — TextCharsAtom.
    let text = "zebralegacyppt slide";
    let mut rec = Vec::new();
    rec.extend_from_slice(&0x0000u16.to_le_bytes());
    rec.extend_from_slice(&4000u16.to_le_bytes());
    rec.extend_from_slice(&((text.len() as u32) * 2).to_le_bytes());
    for u in text.encode_utf16() {
        rec.extend_from_slice(&u.to_le_bytes());
    }
    write_cfb(&corpus.join("legacy.ppt"), "PowerPoint Document", &rec);

    // .msg (Outlook): свойства MAPI (subject/from/to/body) в одном CFB.
    {
        let path = corpus.join("legacy.msg");
        let file = File::create(&path).expect("создать msg");
        let mut comp = cfb::CompoundFile::create(file).expect("создать CFB");
        for (name, text) in [
            ("__substg1.0_0037001F", "zebramsg subject"),
            ("__substg1.0_0C1F001F", "zebramsgsender@example.com"),
            ("__substg1.0_0E04001F", "zebramsgto@example.com"),
            (
                "__substg1.0_1000001F",
                "zebramsgbody text in an Outlook message",
            ),
        ] {
            let mut s = comp
                .create_stream(format!("/{name}").as_str())
                .expect("поток");
            for u in text.encode_utf16() {
                s.write_all(&u.to_le_bytes()).expect("запись");
            }
        }
        comp.flush().expect("flush");
    }

    println!("Фикстуры созданы в {}", corpus.display());
}
