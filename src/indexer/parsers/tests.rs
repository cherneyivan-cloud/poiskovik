use super::*;

#[test]
fn text_file_is_read_verbatim() {
    let dir = std::env::temp_dir().join("poiskovik_parsers_test");
    fs::create_dir_all(&dir).unwrap();
    let p = dir.join("a.txt");
    fs::write(&p, "привет мир").unwrap();
    let e = extract(&p, Kind::Text);
    assert_eq!(e.content, "привет мир");
    assert_eq!(e.title, None);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn html_title_and_text() {
    let html = "<html><head><title>  Заголовок </title></head>\
                <body><p>Hello &amp; welcome</p><script>var x=1;</script></body></html>";
    assert_eq!(extract_title(html).as_deref(), Some("Заголовок"));
    let text = html_to_text(html);
    assert!(text.contains("Hello & welcome"));
    assert!(!text.contains("var x"));
    assert!(!text.contains("<title>"));
}

#[test]
fn entity_decoding() {
    assert_eq!(
        decode_entities("a &lt; b &amp; c &nbsp; d"),
        "a < b & c   d"
    );
}

#[test]
fn binary_files_are_not_read() {
    let bytes = [0u8, 1, 2, 3, 0, 5];
    assert!(is_binary(&bytes));
    assert!(!is_binary(b"plain text"));
}

#[test]
fn rtf_extraction() {
    let text = rtf_to_text("{\\rtf1\\ansi Hello \\b bold\\b0\\par Next\\line Line}");
    assert!(text.contains("Hello"), "текст: {text}");
    assert!(text.contains("bold"), "текст: {text}");
    assert!(text.contains('\n'), "должны быть переводы строк: {text}");
}

#[test]
fn docx_extraction() {
    use std::io::Write;
    let dir = std::env::temp_dir().join("poiskovik_docx_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.docx");
    {
        let file = fs::File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("word/document.xml", opts).unwrap();
        zw.write_all(b"<w:document><w:body><w:p><w:r><w:t>Hello DOCX</w:t></w:r></w:p><w:p><w:r><w:t>Second paragraph</w:t></w:r></w:p></w:body></w:document>")
            .unwrap();
        zw.finish().unwrap();
    }
    let e = extract(&path, Kind::Docx);
    assert!(e.content.contains("Hello DOCX"), "текст: {}", e.content);
    assert!(
        e.content.contains("Second paragraph"),
        "текст: {}",
        e.content
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn odf_extraction_reads_content_xml() {
    let dir = std::env::temp_dir().join("poiskovik_odf_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.odt");
    write_zip(
        &path,
        &[(
            "content.xml",
            "<?xml version=\"1.0\"?><office:document-content><text:h>Квартальный отчёт</text:h><text:p>Бюджет &amp; план</text:p></office:document-content>",
        )],
    );
    let e = extract(&path, Kind::Odf);
    assert!(
        e.content.contains("Квартальный отчёт"),
        "текст: {}",
        e.content
    );
    assert!(e.content.contains("Бюджет & план"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fb2_extraction_skips_binary_blocks() {
    let dir = std::env::temp_dir().join("poiskovik_fb2_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("book.fb2");
    let xml = "<?xml version=\"1.0\" encoding=\"UTF-8\"?><FictionBook><description><title-info><book-title>Тестовая книга</book-title></title-info></description><body><section><p>Глава первая: приключения.</p></section></body><binary id=\"img\" content-type=\"image/png\">QUJDREVGRw==</binary></FictionBook>";
    fs::write(&path, xml).unwrap();
    let e = extract(&path, Kind::Fb2);
    assert_eq!(e.title.as_deref(), Some("Тестовая книга"));
    assert!(e.content.contains("приключения"), "текст: {}", e.content);
    assert!(!e.content.contains("QUJDREVGRw"), "base64 попал в текст");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn epub_extraction_reads_xhtml() {
    let dir = std::env::temp_dir().join("poiskovik_epub_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("book.epub");
    write_zip(
        &path,
        &[
            (
                "OEBPS/ch1.xhtml",
                "<html><head><title>Глава 1</title></head><body><p>Текст главы</p></body></html>",
            ),
            ("mimetype", "application/epub+zip"),
        ],
    );
    let e = extract(&path, Kind::Epub);
    assert_eq!(e.title.as_deref(), Some("Глава 1"));
    assert!(e.content.contains("Текст главы"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zip_text_entries_respect_total_budget() {
    let dir = std::env::temp_dir().join("poiskovik_zip_budget_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("budget.zip");
    write_zip(
        &path,
        &[
            ("a.txt", "01234567890123456789"),
            ("b.txt", "abcdefghijabcdefghij"),
        ],
    );
    let size = fs::metadata(&path).unwrap().len();
    let entries = read_zip_text_entries_with_budget(&path, size, 25).expect("zip");
    assert_eq!(
        entries.len(),
        1,
        "бюджет 25 байт должен пропустить только первую запись"
    );
    assert_eq!(entries[0].name, "a.txt");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zip_text_entries_are_extracted() {
    let dir = std::env::temp_dir().join("poiskovik_zip_text_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("a.zip");
    write_zip(
        &path,
        &[
            ("docs/notes.txt", "hello from zip"),
            (
                "page.html",
                "<html><head><title>Zip Page</title></head><body><p>inside page</p></body></html>",
            ),
            ("image.png", "not-really-png"),
            ("docs/", ""),
        ],
    );
    let size = fs::metadata(&path).unwrap().len();
    let entries = read_zip_text_entries(&path, size).expect("zip должен открыться");
    assert_eq!(entries.len(), 2, "записи: {entries:?}");
    assert_eq!(entries[0].name, "docs/notes.txt");
    assert_eq!(entries[0].text, "hello from zip");
    assert_eq!(entries[1].title.as_deref(), Some("Zip Page"));
    assert!(entries[1].text.contains("inside page"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zip_without_text_is_empty() {
    let dir = std::env::temp_dir().join("poiskovik_zip_empty_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("b.zip");
    write_zip(&path, &[("img.jpg", "bytes")]);
    let size = fs::metadata(&path).unwrap().len();
    let entries = read_zip_text_entries(&path, size).expect("zip должен открыться");
    assert!(entries.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn ics_events_are_extracted() {
    let dir = std::env::temp_dir().join("poiskovik_ics_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cal.ics");
    let ics = "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nSUMMARY:Совещание по бюджету\r\nLOCATION:Переговорная 5\r\nDESCRIPTION:Обсудим квартальный отчёт\\nи план\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nSUMMARY:Отпуск\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    fs::write(&path, ics).unwrap();
    let e = extract(&path, Kind::Ics);
    assert_eq!(e.title.as_deref(), Some("Совещание по бюджету"));
    assert!(e.content.contains("Переговорная 5"), "текст: {}", e.content);
    assert!(
        e.content.contains("квартальный отчёт"),
        "текст: {}",
        e.content
    );
    assert!(e.content.contains("Отпуск"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn vcf_cards_are_extracted() {
    let dir = std::env::temp_dir().join("poiskovik_vcf_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("contacts.vcf");
    let vcf = "BEGIN:VCARD\nVERSION:3.0\nFN:Иван Петров\nORG:ООО Ромашка\nEMAIL:ivan@example.com\nTEL:+7 999 123-45-67\nEND:VCARD\nBEGIN:VCARD\nFN:Анна Смирнова\nORG:ООО Лютик\nEND:VCARD\n";
    fs::write(&path, vcf).unwrap();
    let e = extract(&path, Kind::Vcf);
    assert_eq!(e.title.as_deref(), Some("Иван Петров"));
    assert!(e.content.contains("Ромашка"), "текст: {}", e.content);
    assert!(e.content.contains("Анна Смирнова"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn docx_missing_entry_is_empty() {
    use std::io::Write;
    let dir = std::env::temp_dir().join("poiskovik_docx_empty");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("b.docx");
    {
        let file = fs::File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        zw.start_file("other.txt", opts).unwrap();
        zw.write_all(b"nothing").unwrap();
        zw.finish().unwrap();
    }
    assert_eq!(extract(&path, Kind::Docx).content, "");
    let _ = fs::remove_dir_all(&dir);
}

/// Пишет zip с перечисленными (имя, содержимое) записями.
fn write_zip(path: &Path, entries: &[(&str, &str)]) {
    use std::io::Write;
    let file = fs::File::create(path).unwrap();
    let mut zw = zip::ZipWriter::new(file);
    let opts =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, body) in entries {
        zw.start_file(*name, opts).unwrap();
        zw.write_all(body.as_bytes()).unwrap();
    }
    zw.finish().unwrap();
}

#[test]
fn xlsx_extraction() {
    let dir = std::env::temp_dir().join("poiskovik_xlsx_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("s.xlsx");
    write_zip(
        &path,
        &[
            (
                "xl/sharedStrings.xml",
                "<sst><si><t>zebraxlsx</t></si></sst>",
            ),
            (
                "xl/worksheets/sheet1.xml",
                "<worksheet><sheetData><row><c><v>42</v></c></row></sheetData></worksheet>",
            ),
        ],
    );
    let e = extract(&path, Kind::Xlsx);
    assert!(e.content.contains("zebraxlsx"), "текст: {}", e.content);
    assert!(e.content.contains("42"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pptx_notes_are_indexed() {
    let dir = std::env::temp_dir().join("poiskovik_pptx_notes_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("n.pptx");
    write_zip(
        &path,
        &[
            (
                "ppt/slides/slide1.xml",
                "<p:sld><a:t>Слайд про бюджет</a:t></p:sld>",
            ),
            (
                "ppt/notesSlides/notesSlide1.xml",
                "<p:notes><a:t>Заметка докладчика: уточнить цифры</a:t></p:notes>",
            ),
        ],
    );
    let e = extract(&path, Kind::Pptx);
    assert!(
        e.content.contains("Слайд про бюджет"),
        "текст: {}",
        e.content
    );
    assert!(
        e.content.contains("Заметка докладчика"),
        "заметки не попали в текст: {}",
        e.content
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn docx_footnotes_are_indexed() {
    let dir = std::env::temp_dir().join("poiskovik_docx_notes_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("f.docx");
    write_zip(
        &path,
        &[
            (
                "word/document.xml",
                "<w:document><w:body><w:p><w:r><w:t>Основной текст</w:t></w:r></w:p></w:body></w:document>",
            ),
            (
                "word/footnotes.xml",
                "<w:footnotes><w:footnote><w:p><w:r><w:t>Сноска про источник</w:t></w:r></w:p></w:footnote></w:footnotes>",
            ),
        ],
    );
    let e = extract(&path, Kind::Docx);
    assert!(e.content.contains("Основной текст"), "текст: {}", e.content);
    assert!(
        e.content.contains("Сноска про источник"),
        "сноски не попали в текст: {}",
        e.content
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pptx_extraction() {
    let dir = std::env::temp_dir().join("poiskovik_pptx_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("p.pptx");
    write_zip(
        &path,
        &[(
            "ppt/slides/slide1.xml",
            "<p:sld><a:t>zebrapptx slide title</a:t></p:sld>",
        )],
    );
    let e = extract(&path, Kind::Pptx);
    assert!(e.content.contains("zebrapptx"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

/// Минимальный валидный PDF с одной страницей и текстом `text`.
fn minimal_pdf(text: &str) -> Vec<u8> {
    minimal_pdf_with_title(text, None)
}

/// PDF с одной страницей текста и (опционально) `/Info /Title` в UTF-16BE.
fn minimal_pdf_with_title(text: &str, title: Option<&str>) -> Vec<u8> {
    let mut buf: Vec<u8> = Vec::new();
    let mut offsets: Vec<usize> = Vec::new();
    buf.extend_from_slice(b"%PDF-1.4\n");
    let push = |buf: &mut Vec<u8>, offsets: &mut Vec<usize>, body: String| {
        offsets.push(buf.len());
        buf.extend_from_slice(body.as_bytes());
    };
    push(
        &mut buf,
        &mut offsets,
        "1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n".into(),
    );
    push(
        &mut buf,
        &mut offsets,
        "2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n".into(),
    );
    push(&mut buf, &mut offsets, "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>\nendobj\n".into());
    let stream = format!("BT /F1 18 Tf 20 100 Td ({text}) Tj ET");
    push(
        &mut buf,
        &mut offsets,
        format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
            stream.len(),
            stream
        ),
    );
    push(
        &mut buf,
        &mut offsets,
        "5 0 obj\n<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>\nendobj\n".into(),
    );
    let info_obj = if let Some(title) = title {
        let mut utf16 = vec![0xFEu8, 0xFF];
        for unit in title.encode_utf16() {
            utf16.extend_from_slice(&unit.to_be_bytes());
        }
        let hex: String = utf16.iter().map(|b| format!("{b:02X}")).collect();
        push(
            &mut buf,
            &mut offsets,
            format!("6 0 obj\n<< /Title <{hex}> >>\nendobj\n"),
        );
        true
    } else {
        false
    };
    let xref_pos = buf.len();
    let size = offsets.len() + 1;
    buf.extend_from_slice(format!("xref\n0 {size}\n0000000000 65535 f \n").as_bytes());
    for off in &offsets {
        buf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    let info_ref = if info_obj { " /Info 6 0 R" } else { "" };
    buf.extend_from_slice(
        format!(
            "trailer\n<< /Size {size} /Root 1 0 R{info_ref} >>\nstartxref\n{xref_pos}\n%%EOF\n"
        )
        .as_bytes(),
    );
    buf
}

#[test]
fn pdf_extraction() {
    let dir = std::env::temp_dir().join("poiskovik_pdf_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("d.pdf");
    fs::write(&path, minimal_pdf("zebrapdf report body")).unwrap();
    let e = extract(&path, Kind::Pdf);
    assert!(e.content.contains("zebrapdf"), "текст PDF: {:?}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pdf_title_from_info_is_read() {
    let dir = std::env::temp_dir().join("poiskovik_pdf_title_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.pdf");
    fs::write(
        &path,
        minimal_pdf_with_title("body text", Some("Квартальный отчёт")),
    )
    .unwrap();
    let e = extract(&path, Kind::Pdf);
    assert_eq!(e.title.as_deref(), Some("Квартальный отчёт"));
    assert!(e.content.contains("body text"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn zip_entry_bomb_is_rejected() {
    use std::io::Write;
    let dir = std::env::temp_dir().join("poiskovik_zipbomb_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("bomb.docx");
    {
        let file = fs::File::create(&path).unwrap();
        let mut zw = zip::ZipWriter::new(file);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zw.start_file("word/document.xml", opts).unwrap();
        // ~2 МБ нулей, сжимаются почти до нуля; лимит записи должен срабатывать.
        let payload = vec![b'0'; 2 * 1024 * 1024];
        zw.write_all(&payload).unwrap();
        zw.finish().unwrap();
    }
    // Не паникует и не раздувается: содержимое ограничено лимитом записи.
    let e = extract(&path, Kind::Docx);
    assert!(e.content.len() as u64 <= MAX_ZIP_ENTRY_BYTES);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn audio_id3_metadata() {
    let dir = std::env::temp_dir().join("poiskovik_audio_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.mp3");
    fs::write(&path, b"").unwrap();
    let mut tag = id3::Tag::new();
    tag.set_title("zebraaudio title");
    tag.set_artist("zebraartist");
    tag.write_to_path(&path, id3::Version::Id3v24).unwrap();
    let e = extract(&path, Kind::Audio);
    assert!(e.content.contains("zebraaudio"), "content: {}", e.content);
    assert!(e.content.contains("zebraartist"), "content: {}", e.content);
    assert_eq!(e.title.as_deref(), Some("zebraaudio title"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn image_without_exif_is_empty() {
    let dir = std::env::temp_dir().join("poiskovik_image_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("i.jpg");
    fs::write(&path, b"\xFF\xD8\xFF\xD9").unwrap(); // SOI/EOI без EXIF
    assert_eq!(extract(&path, Kind::Image).content, "");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn utf16_with_bom_is_decoded() {
    // "zebrautf16 привет" в UTF-16LE с BOM.
    let mut bytes: Vec<u8> = vec![0xFF, 0xFE];
    for u in "zebrautf16 привет".encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    assert_eq!(decode_text(&bytes).as_deref(), Some("zebrautf16 привет"));

    // UTF-16BE.
    let mut be: Vec<u8> = vec![0xFE, 0xFF];
    for u in "zebrabe".encode_utf16() {
        be.extend_from_slice(&u.to_be_bytes());
    }
    assert_eq!(decode_text(&be).as_deref(), Some("zebrabe"));

    // UTF-8 BOM отбрасывается.
    let mut utf8: Vec<u8> = vec![0xEF, 0xBB, 0xBF];
    utf8.extend_from_slice("zebra8".as_bytes());
    assert_eq!(decode_text(&utf8).as_deref(), Some("zebra8"));
}

#[test]
fn rtf_cyrillic_via_codepage() {
    // \ansicpg1251 + \'f2 = 'т' (CP1251 0xF2).
    let text = rtf_to_text(r"{\rtf1\ansi\ansicpg1251 \'f2\'e5\'ea\'f1\'f2}");
    assert_eq!(text, "текст");
}

#[test]
fn rtf_cp1252_default() {
    // Без ansicpg — 1252: \'e9 = 'é'.
    let text = rtf_to_text(r"{\rtf1\ansi caf\'e9}");
    assert_eq!(text, "café");
}

#[test]
fn mime_words_are_decoded() {
    // =?UTF-8?B?0J7RgtGH0ZHRgg==?= = «Отчёт»
    let subject = decode_mime_words("=?UTF-8?B?0J7RgtGH0ZHRgg==?= за ноябрь");
    assert_eq!(subject, "Отчёт за ноябрь");
    // Q-кодирование: =D0=9E=D1=82 (UTF-8 «От»), _ — пробел.
    let q = decode_mime_words("=?UTF-8?Q?=D0=9E=D1=82=D1=87=D0=B5=D1=82?=");
    assert_eq!(q, "Отчет");
    // CP1251: 0xCE 0xF2 0xF7 0xE5 0xF2 = «Отчет».
    let cp = decode_mime_words("=?windows-1251?B?zvL35fI=?=");
    assert_eq!(cp, "Отчет");
    // Не encoded-word — без изменений.
    assert_eq!(decode_mime_words("plain subject"), "plain subject");
}

#[test]
fn q_encoding_handles_bytes() {
    assert_eq!(decode_q_encoding("a_b=20c"), b"a b c".to_vec());
}

#[test]
fn eml_base64_body_is_decoded() {
    let mail = "Subject: Base64\n\
                Content-Type: text/plain; charset=utf-8\n\
                Content-Transfer-Encoding: base64\n\
                \n\
                0J/RgNC40LLQtdGC\n";
    let (meta, body) = parse_mail(mail);
    assert_eq!(meta.subject, "Base64");
    assert_eq!(body.trim(), "Привет");
}

#[test]
fn eml_quoted_printable_cp1251_body_is_decoded() {
    let mail = "Subject: QP\n\
                Content-Type: text/plain; charset=windows-1251\n\
                Content-Transfer-Encoding: quoted-printable\n\
                \n\
                =CE=F2=F7=B8=F2\n";
    let (_, body) = parse_mail(mail);
    assert_eq!(body.trim(), "Отчёт");
}

#[test]
fn eml_multipart_prefers_plain_text() {
    let mail = "Subject: Multi\n\
                Content-Type: multipart/alternative; boundary=\"b1\"\n\
                \n\
                --b1\n\
                Content-Type: text/plain; charset=utf-8\n\
                \n\
                plain part\n\
                --b1\n\
                Content-Type: text/html; charset=utf-8\n\
                \n\
                <p>html part</p>\n\
                --b1--\n";
    let (_, body) = parse_mail(mail);
    assert_eq!(body.trim(), "plain part");
}

#[test]
fn eml_html_only_part_becomes_text() {
    let mail = "Subject: Html\n\
                Content-Type: text/html; charset=utf-8\n\
                \n\
                <html><body><p>Привет <b>мир</b></p></body></html>\n";
    let (_, body) = parse_mail(mail);
    assert!(body.contains("Привет"), "тело: {body}");
    assert!(body.contains("мир"), "тело: {body}");
    assert!(!body.contains("<p>"), "теги не убраны: {body}");
}

#[test]
fn quoted_printable_soft_breaks() {
    assert_eq!(decode_quoted_printable("abc=\ndef"), b"abcdef".to_vec());
    assert_eq!(decode_quoted_printable("a_b"), b"a_b".to_vec());
}

#[test]
fn pdf_strings_are_decoded() {
    // UTF-16BE с BOM: «Тест».
    let mut utf16 = vec![0xFE, 0xFF];
    for unit in "Тест".encode_utf16() {
        utf16.extend_from_slice(&unit.to_be_bytes());
    }
    assert_eq!(decode_pdf_text(&utf16), "Тест");
    // PDFDocEncoding (≈CP1252): 0xE9 = é.
    assert_eq!(decode_pdf_text(b"Caf\xe9"), "Café");
}

#[test]
fn dxf_text_mtext_and_attributes_are_indexed() {
    use acadrust::entities::{AttributeEntity, EntityType, Insert, MText, Text};
    use acadrust::{CadDocument, DxfWriter};

    let dir = std::env::temp_dir().join("poiskovik_dxf_text");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("drawing.dxf");

    let mut doc = CadDocument::new();
    doc.add_entity(EntityType::Text(Text::with_value(
        "УникальныйТекстЧертежа",
        acadrust::types::Vector3::ZERO,
    )))
    .unwrap();
    let mut mtext = MText::with_value(
        "Многострочный\\PТекст{\\fArial|b0;СФорматированием}",
        acadrust::types::Vector3::ZERO,
    );
    mtext.value = "Многострочный\\PТекст{\\fArial|b0;СФорматированием}".to_string();
    doc.add_entity(EntityType::MText(Box::new(mtext))).unwrap();
    let mut insert = Insert::new("ШТАМП", acadrust::types::Vector3::ZERO);
    insert
        .attributes
        .push(AttributeEntity::simple("ШИФР", "Р-132-Уникальный"));
    doc.add_entity(EntityType::Insert(insert)).unwrap();
    DxfWriter::new(&doc).write_to_file(&path).unwrap();

    let e = extract(&path, Kind::Dxf);
    assert!(
        e.content.contains("УникальныйТекстЧертежа"),
        "текст: {}",
        e.content
    );
    assert!(
        e.content
            .contains("[МТекст] Многострочный ТекстСФорматированием"),
        "mtext: {}",
        e.content
    );
    assert!(
        e.content.contains("[Атрибут ШИФР] Р-132-Уникальный"),
        "атрибут: {}",
        e.content
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn mtext_formatting_is_cleaned() {
    let cleaned = clean_mtext("Строка1\\PСтрока2{\\fArial|b0;Жирный}\\~и \\S1/2;");
    assert!(cleaned.contains("Строка1"));
    assert!(cleaned.contains("Строка2"));
    assert!(cleaned.contains("Жирный"));
    assert!(!cleaned.contains("\\P"));
    assert!(!cleaned.contains("Arial"));
}

#[test]
fn xlsx_title_from_core_props() {
    let dir = std::env::temp_dir().join("poiskovik_xlsx_title");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("t.xlsx");
    write_zip(
        &path,
        &[
            ("xl/sharedStrings.xml", "<sst><si><t>ячейка</t></si></sst>"),
            (
                "docProps/core.xml",
                "<cp:coreProperties><dc:title>Бюджет 2026</dc:title></cp:coreProperties>",
            ),
        ],
    );
    let e = extract(&path, Kind::Xlsx);
    assert_eq!(e.title.as_deref(), Some("Бюджет 2026"));
    assert!(e.content.contains("ячейка"), "текст: {}", e.content);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn pdf_title_cp1251_without_bom_is_decoded() {
    // Windows-программы пишут /Title в CP1251 без BOM: «ТП-ТОМ-ХХ-25».
    let bytes = b"\xd2\xcf-\xd2\xce\xcc-\xd5\xd5-25";
    assert_eq!(decode_pdf_text(bytes), "ТП-ТОМ-ХХ-25");
    // Латинские акценты не должны превращаться в кириллицу.
    assert_eq!(decode_pdf_text(b"caf\xe9"), "café");
}

#[test]
fn eml_headers_and_body() {
    let mail = "From: Zebra Sender <zebrasender@example.com>\r\n\
                To: zebrarecipient@example.com\r\n\
                Subject: Zebra Dinner\r\n\
                X-Long: first\r\n\
                 second\r\n\
                \r\n\
                Hello zebrabody text.\r\n";
    let (meta, body) = parse_mail(mail);
    assert!(meta.from.contains("zebrasender"));
    assert_eq!(meta.to, "zebrarecipient@example.com");
    assert_eq!(meta.subject, "Zebra Dinner");
    assert!(body.contains("zebrabody"));
}

#[test]
fn mbox_messages_are_split() {
    let dir = std::env::temp_dir().join("poiskovik_mbox_split_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("mail.mbox");
    fs::write(
        &path,
        "From - Mon Jan 1 00:00:00 2026\nSubject: Первое\nFrom: a@example.com\n\nтело один\n\
         From - Mon Jan 2 00:00:00 2026\nSubject: Второе\nFrom: b@example.com\n\nтело два\n",
    )
    .unwrap();
    let size = fs::metadata(&path).unwrap().len();
    let messages = read_mbox_messages(&path, size, 10).expect("mbox");
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[0].0.subject, "Первое");
    assert_eq!(messages[1].0.from, "b@example.com");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn eml_extraction_title_is_subject() {
    let dir = std::env::temp_dir().join("poiskovik_eml_test");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("m.eml");
    fs::write(
        &path,
        "From: a@b.c\r\nTo: d@e.f\r\nSubject: zebrasubject line\r\n\r\nzebrabody\r\n",
    )
    .unwrap();
    let e = extract(&path, Kind::Email);
    assert_eq!(e.title.as_deref(), Some("zebrasubject line"));
    assert!(e.content.contains("zebrabody"));
    assert!(e.content.contains("from: a@b.c"));
    // Метаданные приходят из того же прохода, что и текст (без второго чтения).
    let (same, meta) = extract_with_size(&path, Kind::Email, 200);
    assert_eq!(same, e);
    let meta = meta.expect("метаданные письма");
    assert!(meta.from.contains("a@b.c"));
    assert_eq!(meta.subject, "zebrasubject line");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn truncated_or_garbage_email_inputs_do_not_panic() {
    let dir = std::env::temp_dir().join("poiskovik_email_trunc");
    fs::create_dir_all(&dir).unwrap();
    let samples = [
        "From - Mon Nov 24 09:00:00 2026\nSubject: One\n\nbody...",
        "Subject: no from\r\n\r\nтело письма\r\n",
        "garbage without any headers",
        "",
    ];
    for (i, s) in samples.iter().enumerate() {
        for kind in [Kind::Email, Kind::Mbox] {
            let path = dir.join(format!("m{i}.eml"));
            fs::write(&path, s).unwrap();
            // Парсер не должен паниковать на любом входе.
            let (ex, _meta) = extract_with_size(&path, kind, s.len() as u64);
            let _ = ex.title;
        }
    }
    // Минимальный OLE-заголовок .msg без потоков.
    fs::write(
        dir.join("x.msg"),
        b"\xd0\xcf\x11\xe0\xa1\xb1\x1a\xe1\x00\x00\x00\x00",
    )
    .unwrap();
    let _ = extract_with_size(&dir.join("x.msg"), Kind::Msg, 12);
    // Mbox-разбиение на лимите сообщений.
    let big = dir.join("big.mbox");
    fs::write(
        &big,
        (0..300).map(|_| "From - filler\n").collect::<String>(),
    )
    .unwrap();
    let _ = read_mbox_messages(&big, 3000, 150);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn truncated_docx_does_not_panic() {
    let dir = std::env::temp_dir().join("poiskovik_docx_trunc");
    fs::create_dir_all(&dir).unwrap();
    let good = dir.join("good.docx");
    write_zip(
        &good,
        &[(
            "word/document.xml",
            "<w:document><w:body>zebradocx</w:body></w:document>",
        )],
    );
    let bytes = fs::read(&good).unwrap();
    let bad = dir.join("bad.docx");
    fs::write(&bad, &bytes[..bytes.len() / 2]).unwrap();
    let _ = extract(&bad, Kind::Docx);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn oversized_txt_limit_is_two_gib() {
    assert!(text_within_limit(0));
    assert!(text_within_limit(MAX_TEXT_FILE_BYTES));
    assert!(!text_within_limit(MAX_TEXT_FILE_BYTES + 1));
}

#[test]
fn truncated_pdf_does_not_panic() {
    let dir = std::env::temp_dir().join("poiskovik_pdf_trunc");
    fs::create_dir_all(&dir).unwrap();
    let full = minimal_pdf("zebrapdf");
    let bad = dir.join("bad.pdf");
    fs::write(&bad, &full[..full.len() / 2]).unwrap();
    let _ = extract(&bad, Kind::Pdf);
    let _ = fs::remove_dir_all(&dir);
}
