//! Диагностика PST: `cargo run --example pst_probe -- <файл.pst>`.

fn main() {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("usage: pst_probe <file.pst>");
        return;
    };
    match pst_markdown::Pst::open(&path) {
        Ok(pst) => {
            println!("format: {:?}", pst.format());
            println!("display_name: {:?}", pst.display_name());
            for entry in pst.entries().take(8) {
                match entry {
                    Ok(entry) => match pst.read(&entry) {
                        Ok(item) => {
                            let subject = item.mail.subject.clone().unwrap_or_default();
                            let body: String = item.mail.body.chars().take(60).collect();
                            println!("OK  subject={subject:?} body={body:?}");
                        }
                        Err(e) => println!("read ERR: {e:?}"),
                    },
                    Err(e) => println!("entry ERR: {e:?}"),
                }
            }
        }
        Err(e) => println!("open ERR: {e:?}"),
    }
}
