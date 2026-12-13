//! `cargo run -p phdeskai-core --example docs -- <file> [<phdeskai-ocr> <tesseract> <tessdata>]`: the text PhDeskAI reads from a
//! document or zip. `-- mkxlsx <out.xlsx>` writes a small test workbook. `PHDESKAI_OCR_PORTABLE=1` reads scanned pages
//! the Windows/Linux way (the page's picture decoded in Rust + Tesseract; `<phdeskai-ocr>` unused, pass `-`).
fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a[1] == "mkxlsx" {
        let mut wb = rust_xlsxwriter::Workbook::new();
        let s = wb.add_worksheet().set_name("Orders").unwrap();
        for (r, row) in [["Item", "Qty", "Price"], ["বই", "2", "150.5"], ["Pen | blue", "10", "12"]].iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                match v.parse::<f64>() {
                    Ok(n) => s.write_number(r as u32, c as u16, n).unwrap(),
                    Err(_) => s.write_string(r as u32, c as u16, *v).unwrap(),
                };
            }
        }
        s.write_formula(3, 2, "=SUM(C2:C3)").unwrap();
        wb.add_worksheet().set_name("Empty").unwrap();
        wb.save(&a[2]).unwrap();
        return;
    }
    if std::env::var_os("PHDESKAI_OCR_PORTABLE").is_some() {
        phdeskai_core::ocr::force_portable(true);
    }
    if let (Some(h), Some(t), Some(d)) = (a.get(2), a.get(3), a.get(4)) {
        let _ = phdeskai_core::docs::OCR.set(phdeskai_core::ocr::Ocr { helper: h.into(), tmp: std::env::temp_dir().join("phdeskai-docs-test"), tesseract: Some((t.into(), d.into())) });
    }
    let p = std::path::Path::new(&a[1]);
    let t = std::time::Instant::now();
    let r = if a[1].to_lowercase().ends_with(".zip") { phdeskai_core::docs::zip_digest(p, 20_000) } else { phdeskai_core::docs::read_file_text(p).map(|t| t.as_ref().clone()) };
    match r {
        Ok(text) => println!("{text}\n({} ms, {} chars)", t.elapsed().as_millis(), text.chars().count()),
        Err(e) => println!("error: {e}"),
    }
}
