//! Writing documents: Word (.docx) and HTML from Markdown, Excel (.xlsx) from sheets of text cells.
//!
//! Everything here is pure: input text in, file bytes (or an HTML string) out. Callers do the file I/O.

use crate::{Error, Result};
use std::io::Cursor;
use std::panic::{catch_unwind, AssertUnwindSafe};

/// Largest input accepted, in bytes of text.
pub const MAX_TEXT: usize = 5 * 1024 * 1024;
/// Most rows accepted for one workbook (all sheets together).
pub const MAX_ROWS: usize = 200_000;
/// Most sheets accepted for one workbook.
pub const MAX_SHEETS: usize = 50;

const EXCEL_MAX_COLS: usize = 16_384;
const EXCEL_MAX_CELL: usize = 32_767;
const WORD_MAX_COLS: usize = 63;

/// One worksheet: a name and its rows of cell text.
#[derive(Debug, Clone, PartialEq)]
pub struct Sheet {
    pub name: String,
    pub rows: Vec<Vec<String>>,
}

fn too_big(len: usize) -> Result<()> {
    if len > MAX_TEXT {
        return Err(Error::msg(format!(
            "The text is too large ({:.1} MB); the limit is 5 MB.",
            len as f64 / 1_048_576.0
        )));
    }
    Ok(())
}

/// Runs `f`, turning a panic inside a library into an error.
fn guarded<T>(what: &str, f: impl FnOnce() -> Result<T>) -> Result<T> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let why = p
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| p.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown error".into());
            Err(Error::msg(format!("Could not write the {what}: internal error ({why}).")))
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Markdown: blocks
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
struct Item {
    level: usize,
    ordered: bool,
    num: u64,
    text: String,
}

#[derive(Debug, Clone, PartialEq)]
enum Block {
    Heading(usize, String),
    Para(String),
    Quote(String),
    List(Vec<Item>),
    Table(Vec<String>, Vec<Vec<String>>),
    Code(Vec<String>),
    Rule,
}

fn indent_of(line: &str) -> usize {
    let mut n = 0;
    for c in line.chars() {
        match c {
            ' ' => n += 1,
            '\t' => n += 4,
            _ => break,
        }
    }
    n
}

/// A fence line: returns (fence char, run length).
fn fence(t: &str) -> Option<(char, usize)> {
    let c = t.chars().next()?;
    if c != '`' && c != '~' {
        return None;
    }
    let n = t.chars().take_while(|&x| x == c).count();
    if n < 3 {
        return None;
    }
    if c == '`' && t[n..].contains('`') {
        return None;
    }
    Some((c, n))
}

fn heading(t: &str) -> Option<(usize, String)> {
    let n = t.chars().take_while(|&c| c == '#').count();
    if n == 0 || n > 6 {
        return None;
    }
    let rest = &t[n..];
    if !rest.is_empty() && !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let mut text = rest.trim();
    // A closing run of #s preceded by a space is not part of the text.
    let stripped = text.trim_end_matches('#');
    if stripped.len() != text.len() && (stripped.is_empty() || stripped.ends_with(' ')) {
        text = stripped.trim_end();
    }
    Some((n, text.to_string()))
}

fn is_rule(t: &str) -> bool {
    let s: String = t.chars().filter(|c| !c.is_whitespace()).collect();
    let Some(c) = s.chars().next() else { return false };
    matches!(c, '-' | '*' | '_') && s.len() >= 3 && s.chars().all(|x| x == c)
}

fn list_item(line: &str) -> Option<Item> {
    let ind = indent_of(line);
    let t = line.trim_start();
    let level = (ind / 2).min(5);
    let b = t.as_bytes();
    if b.len() >= 2 && matches!(b[0], b'-' | b'*' | b'+') && (b[1] == b' ' || b[1] == b'\t') {
        return Some(Item { level, ordered: false, num: 0, text: t[2..].trim().to_string() });
    }
    if b.len() == 1 && matches!(b[0], b'-' | b'*' | b'+') {
        return Some(Item { level, ordered: false, num: 0, text: String::new() });
    }
    let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if d > 0 && d <= 9 && b.len() > d && (b[d] == b'.' || b[d] == b')') {
        let after = &t[d + 1..];
        if after.is_empty() || after.starts_with(' ') || after.starts_with('\t') {
            let num = t[..d].parse().unwrap_or(1);
            return Some(Item { level, ordered: true, num, text: after.trim().to_string() });
        }
    }
    None
}

/// Splits a table row on `|`, ignoring escaped pipes and pipes inside `code`.
fn table_cells(line: &str) -> Vec<String> {
    let mut t = line.trim();
    if let Some(r) = t.strip_prefix('|') {
        t = r;
    }
    if t.ends_with('|') && !t.ends_with("\\|") {
        t = &t[..t.len() - 1];
    }
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_code = false;
    let mut chars = t.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                chars.next();
                cur.push('|');
            }
            '`' => {
                in_code = !in_code;
                cur.push(c);
            }
            '|' if !in_code => cells.push(std::mem::take(&mut cur).trim().to_string()),
            _ => cur.push(c),
        }
    }
    cells.push(cur.trim().to_string());
    cells
}

fn is_table_sep(line: &str) -> bool {
    if !line.contains('-') {
        return false;
    }
    let cells = table_cells(line);
    !cells.is_empty()
        && cells.iter().all(|c| {
            let c = c.trim();
            let inner = c.trim_start_matches(':').trim_end_matches(':');
            !inner.is_empty() && inner.chars().all(|x| x == '-')
        })
}

fn blocks(md: &str) -> Vec<Block> {
    let md = md.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = md.split('\n').collect();
    let n = lines.len();
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, out: &mut Vec<Block>| {
        if !para.is_empty() {
            out.push(Block::Para(para.join(" ")));
            para.clear();
        }
    };
    let mut i = 0;
    while i < n {
        let line = lines[i];
        let t = line.trim();
        if t.is_empty() {
            flush(&mut para, &mut out);
            i += 1;
            continue;
        }
        if let Some((fc, fl)) = fence(t) {
            flush(&mut para, &mut out);
            let ind = indent_of(line);
            let mut code = Vec::new();
            i += 1;
            while i < n {
                let lt = lines[i].trim();
                if let Some((c2, l2)) = fence(lt) {
                    if c2 == fc && l2 >= fl && lt.chars().all(|x| x == fc) {
                        i += 1;
                        break;
                    }
                }
                // Strip up to the fence's own indentation from each code line.
                let l = lines[i];
                let cut = l.char_indices().take_while(|(k, c)| *k < ind && *c == ' ').count();
                code.push(l[cut..].to_string());
                i += 1;
            }
            out.push(Block::Code(code));
            continue;
        }
        if let Some((lv, text)) = heading(t) {
            flush(&mut para, &mut out);
            out.push(Block::Heading(lv, text));
            i += 1;
            continue;
        }
        // Setext heading: a line of = or - under paragraph text.
        if !para.is_empty() && t.len() >= 2 && (t.chars().all(|c| c == '=') || t.chars().all(|c| c == '-')) {
            let lv = if t.starts_with('=') { 1 } else { 2 };
            out.push(Block::Heading(lv, para.join(" ")));
            para.clear();
            i += 1;
            continue;
        }
        if is_rule(t) {
            flush(&mut para, &mut out);
            out.push(Block::Rule);
            i += 1;
            continue;
        }
        if t.contains('|') && i + 1 < n && is_table_sep(lines[i + 1]) {
            flush(&mut para, &mut out);
            let header = table_cells(t);
            let mut rows = Vec::new();
            i += 2;
            while i < n {
                let lt = lines[i].trim();
                if lt.is_empty() || !lt.contains('|') {
                    break;
                }
                rows.push(table_cells(lt));
                i += 1;
            }
            out.push(Block::Table(header, rows));
            continue;
        }
        if list_item(line).is_some() && (para.is_empty() || indent_of(line) < 4) {
            flush(&mut para, &mut out);
            let mut items: Vec<Item> = Vec::new();
            while i < n {
                if let Some(it) = list_item(lines[i]) {
                    if is_rule(lines[i].trim()) {
                        break;
                    }
                    items.push(it);
                    i += 1;
                } else if lines[i].trim().is_empty() {
                    if i + 1 < n && list_item(lines[i + 1]).is_some() && !is_rule(lines[i + 1].trim()) {
                        i += 1;
                    } else {
                        break;
                    }
                } else if indent_of(lines[i]) >= 2 && !items.is_empty() {
                    let last = items.last_mut().unwrap();
                    if !last.text.is_empty() {
                        last.text.push(' ');
                    }
                    last.text.push_str(lines[i].trim());
                    i += 1;
                } else {
                    break;
                }
            }
            out.push(Block::List(items));
            continue;
        }
        if t.starts_with('>') {
            flush(&mut para, &mut out);
            let mut q = Vec::new();
            while i < n && lines[i].trim().starts_with('>') {
                let s = lines[i].trim()[1..].trim();
                if !s.is_empty() {
                    q.push(s.to_string());
                }
                i += 1;
            }
            out.push(Block::Quote(q.join(" ")));
            continue;
        }
        para.push(t.to_string());
        i += 1;
    }
    flush(&mut para, &mut out);
    out
}

// ---------------------------------------------------------------------------------------------
// Markdown: inline spans
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Sty {
    bold: bool,
    italic: bool,
    code: bool,
}

#[derive(Debug, Clone, PartialEq)]
struct Span {
    text: String,
    sty: Sty,
}

fn spans(s: &str) -> Vec<Span> {
    let mut raw = Vec::new();
    parse_inline(s, Sty::default(), &mut raw, 0);
    let mut out: Vec<Span> = Vec::new();
    for sp in raw {
        if sp.text.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(l) if l.sty == sp.sty => l.text.push_str(&sp.text),
            _ => out.push(sp),
        }
    }
    out
}

fn plain(s: &str) -> String {
    spans(s).into_iter().map(|s| s.text).collect()
}

fn word_char(c: Option<char>) -> bool {
    c.map(|c| c.is_alphanumeric()).unwrap_or(false)
}

/// Finds the end of a `**`/`__` span starting after the opener at `from`.
fn find_double(s: &str, from: usize, m: &str) -> Option<usize> {
    let mut pos = from;
    while let Some(off) = s[pos..].find(m) {
        let mut p = pos + off;
        // `***x***`: let the closing pair be the last two of the run.
        while s[p + 2..].starts_with(&m[..1]) {
            p += 1;
        }
        let inner = &s[from..p];
        if !inner.is_empty() && !inner.starts_with(char::is_whitespace) && !inner.ends_with(char::is_whitespace) {
            return Some(p);
        }
        pos = p + 2;
        if pos >= s.len() {
            break;
        }
    }
    None
}

/// Finds the end of a `*`/`_` span starting after the opener at `from`.
fn find_single(s: &str, from: usize, c: u8) -> Option<usize> {
    let b = s.as_bytes();
    let mut j = from;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'`' => {
                let n = b[j..].iter().take_while(|&&x| x == b'`').count();
                let tick = "`".repeat(n);
                match s[j + n..].find(&tick) {
                    Some(k) => j = j + n + k + n,
                    None => j += n,
                }
            }
            x if x == c => {
                if j + 1 < b.len() && b[j + 1] == c {
                    j += 2;
                    continue;
                }
                let inner = &s[from..j];
                let after = s[j + 1..].chars().next();
                if !inner.is_empty()
                    && !inner.ends_with(char::is_whitespace)
                    && !(c == b'_' && word_char(after))
                {
                    return Some(j);
                }
                j += 1;
            }
            _ => j += 1,
        }
    }
    None
}

fn parse_inline(s: &str, sty: Sty, out: &mut Vec<Span>, depth: usize) {
    if depth > 16 {
        out.push(Span { text: s.to_string(), sty });
        return;
    }
    let b = s.as_bytes();
    let mut buf = String::new();
    let mut i = 0;
    macro_rules! flush {
        () => {
            if !buf.is_empty() {
                out.push(Span { text: std::mem::take(&mut buf), sty });
            }
        };
    }
    while i < b.len() {
        let c = b[i];
        match c {
            b'\\' if i + 1 < b.len() && b[i + 1].is_ascii_punctuation() => {
                buf.push(b[i + 1] as char);
                i += 2;
            }
            b'`' => {
                let n = b[i..].iter().take_while(|&&x| x == b'`').count();
                let tick = "`".repeat(n);
                if let Some(k) = s[i + n..].find(&tick) {
                    flush!();
                    let mut code = &s[i + n..i + n + k];
                    if code.len() >= 2 && code.starts_with(' ') && code.ends_with(' ') {
                        code = &code[1..code.len() - 1];
                    }
                    out.push(Span { text: code.to_string(), sty: Sty { code: true, ..sty } });
                    i = i + n + k + n;
                } else {
                    buf.push_str(&tick);
                    i += n;
                }
            }
            b'*' | b'_' => {
                let prev = s[..i].chars().next_back();
                let next = s[i + 1..].chars().next();
                let opens = c == b'*' || !word_char(prev);
                let double = i + 1 < b.len() && b[i + 1] == c;
                if opens && double {
                    let m = if c == b'*' { "**" } else { "__" };
                    if let Some(end) = find_double(s, i + 2, m) {
                        flush!();
                        parse_inline(&s[i + 2..end], Sty { bold: true, ..sty }, out, depth + 1);
                        i = end + 2;
                        continue;
                    }
                }
                if opens && next.map(|x| !x.is_whitespace()).unwrap_or(false) {
                    if let Some(end) = find_single(s, i + 1, c) {
                        flush!();
                        parse_inline(&s[i + 1..end], Sty { italic: true, ..sty }, out, depth + 1);
                        i = end + 1;
                        continue;
                    }
                }
                buf.push(c as char);
                i += 1;
            }
            b'!' | b'[' => {
                let img = c == b'!';
                let start = if img { i + 1 } else { i };
                if img && !(start < b.len() && b[start] == b'[') {
                    buf.push('!');
                    i += 1;
                    continue;
                }
                let link = s[start + 1..].find(']').and_then(|close| {
                    let close = start + 1 + close;
                    if s[close + 1..].starts_with('(') {
                        s[close + 2..].find(')').map(|e| (close, close + 2 + e))
                    } else {
                        None
                    }
                });
                match link {
                    Some((close, end)) => {
                        flush!();
                        let text = &s[start + 1..close];
                        let url = s[close + 2..end].split_whitespace().next().unwrap_or("");
                        if img {
                            out.push(Span { text: "Image: ".into(), sty });
                        }
                        parse_inline(text, sty, out, depth + 1);
                        if !url.is_empty() && url != text {
                            let sep = if text.is_empty() { "" } else { " " };
                            out.push(Span { text: format!("{sep}[{url}]"), sty: Sty { code: false, ..sty } });
                        }
                        i = end + 1;
                    }
                    None => {
                        buf.push(c as char);
                        i += 1;
                    }
                }
            }
            b'<' => {
                // Autolink `<https://…>` becomes its plain text.
                let inner = s[i + 1..].find('>').map(|e| &s[i + 1..i + 1 + e]);
                match inner {
                    Some(u) if !u.contains(char::is_whitespace) && (u.contains("://") || u.starts_with("mailto:")) => {
                        buf.push_str(u);
                        i += u.len() + 2;
                    }
                    _ => {
                        buf.push('<');
                        i += 1;
                    }
                }
            }
            _ => {
                let ch = s[i..].chars().next().unwrap();
                buf.push(ch);
                i += ch.len_utf8();
            }
        }
    }
    flush!();
}

// ---------------------------------------------------------------------------------------------
// Word
// ---------------------------------------------------------------------------------------------

const MONO: &str = "Courier New";
const HEAD_SIZES: [usize; 6] = [36, 30, 26, 24, 22, 22];

fn mono() -> docx_rs::RunFonts {
    docx_rs::RunFonts::new().ascii(MONO).hi_ansi(MONO)
}

fn word_runs(mut p: docx_rs::Paragraph, text: &str, force_bold: bool) -> docx_rs::Paragraph {
    use docx_rs::*;
    for sp in spans(text) {
        let mut r = Run::new().add_text(sp.text);
        if sp.sty.bold || force_bold {
            r = r.bold();
        }
        if sp.sty.italic {
            r = r.italic();
        }
        if sp.sty.code {
            r = r.fonts(mono()).shading(Shading::new().shd_type(ShdType::Clear).fill("F2F2F2"));
        }
        p = p.add_run(r);
    }
    p
}

fn spaced(p: docx_rs::Paragraph, before: u32, after: u32) -> docx_rs::Paragraph {
    p.line_spacing(docx_rs::LineSpacing::new().before(before).after(after))
}

/// Builds a Word document from Markdown.
pub fn docx_from_markdown(md: &str) -> Result<Vec<u8>> {
    too_big(md.len())?;
    guarded("Word file", || build_docx(md))
}

fn build_docx(md: &str) -> Result<Vec<u8>> {
    use docx_rs::*;
    let mut doc = Docx::new().default_size(22);
    for (k, sz) in HEAD_SIZES.iter().enumerate() {
        doc = doc.add_style(
            Style::new(format!("Heading{}", k + 1), StyleType::Paragraph)
                .name(format!("Heading {}", k + 1))
                .bold()
                .size(*sz)
                .outline_lvl(k),
        );
    }
    let mut any = false;
    for block in blocks(md) {
        any = true;
        match block {
            Block::Heading(lv, text) => {
                let p = Paragraph::new().style(&format!("Heading{lv}")).keep_next(true);
                doc = doc.add_paragraph(spaced(word_runs(p, &text, true), 240, 120));
            }
            Block::Para(text) => {
                doc = doc.add_paragraph(spaced(word_runs(Paragraph::new(), &text, false), 0, 160));
            }
            Block::Quote(text) => {
                let mut p = Paragraph::new().indent(Some(720), None, None, None);
                for sp in spans(&text) {
                    let mut r = Run::new().add_text(sp.text).italic().color("555555");
                    if sp.sty.bold {
                        r = r.bold();
                    }
                    if sp.sty.code {
                        r = r.fonts(mono());
                    }
                    p = p.add_run(r);
                }
                doc = doc.add_paragraph(spaced(p, 0, 160));
            }
            Block::List(items) => {
                let mut counters = [0u64; 6];
                let mut last_level = 0usize;
                let len = items.len();
                for (k, it) in items.into_iter().enumerate() {
                    let lv = it.level.min(5);
                    if lv > last_level {
                        for c in counters.iter_mut().skip(lv) {
                            *c = 0;
                        }
                    }
                    last_level = lv;
                    let marker = if it.ordered {
                        counters[lv] = if counters[lv] == 0 { it.num } else { counters[lv] + 1 };
                        format!("{}.", counters[lv])
                    } else {
                        ["•", "◦", "▪", "•", "◦", "▪"][lv].to_string()
                    };
                    let left = 360 * (lv as i32 + 1) + 360;
                    let p = Paragraph::new()
                        .indent(Some(left), Some(SpecialIndentType::Hanging(360)), None, None)
                        .add_run(Run::new().add_text(marker).add_tab());
                    let after = if k + 1 == len { 160 } else { 40 };
                    doc = doc.add_paragraph(spaced(word_runs(p, &it.text, false), 0, after));
                }
            }
            Block::Table(header, rows) => {
                let ncols = header.len().max(rows.iter().map(|r| r.len()).max().unwrap_or(0)).clamp(1, WORD_MAX_COLS);
                let w = 9000 / ncols;
                let row_of = |cells: &[String], head: bool| {
                    let mut out = Vec::with_capacity(ncols);
                    for c in 0..ncols {
                        let text = if c + 1 == ncols && cells.len() > ncols {
                            cells[c..].join(" | ")
                        } else {
                            cells.get(c).cloned().unwrap_or_default()
                        };
                        let mut cell = TableCell::new()
                            .width(w, WidthType::Dxa)
                            .add_paragraph(word_runs(Paragraph::new(), &text, head));
                        if head {
                            cell = cell.shading(Shading::new().shd_type(ShdType::Clear).fill("E7E6E6"));
                        }
                        out.push(cell);
                    }
                    TableRow::new(out)
                };
                let mut trs = vec![row_of(&header, true)];
                for r in &rows {
                    trs.push(row_of(r, false));
                }
                doc = doc.add_table(Table::new(trs).set_grid(vec![w; ncols]));
                doc = doc.add_paragraph(Paragraph::new());
            }
            Block::Code(lines) => {
                let mut p = Paragraph::new().indent(Some(240), None, None, None);
                let len = lines.len();
                if len == 0 {
                    p = p.add_run(Run::new().fonts(mono()));
                }
                for (k, l) in lines.into_iter().enumerate() {
                    let mut r = Run::new()
                        .add_text(l)
                        .fonts(mono())
                        .size(20)
                        .shading(Shading::new().shd_type(ShdType::Clear).fill("F2F2F2"));
                    if k + 1 < len {
                        r = r.add_break(BreakType::TextWrapping);
                    }
                    p = p.add_run(r);
                }
                doc = doc.add_paragraph(spaced(p, 0, 160));
            }
            Block::Rule => {
                let mut p = Paragraph::new();
                p.property = p.property.set_border(
                    ParagraphBorder::new(ParagraphBorderPosition::Bottom)
                        .val(BorderType::Single)
                        .size(6)
                        .color("999999"),
                );
                doc = doc.add_paragraph(spaced(p, 0, 160));
            }
        }
    }
    if !any {
        doc = doc.add_paragraph(Paragraph::new());
    }
    let mut buf = Cursor::new(Vec::new());
    doc.build()
        .pack(&mut buf)
        .map_err(|e| Error::msg(format!("Could not write the Word file: {e}")))?;
    Ok(buf.into_inner())
}

// ---------------------------------------------------------------------------------------------
// HTML (fed to the PDF maker: headless Chromium, or phdeskai-pdf on macOS)
// ---------------------------------------------------------------------------------------------

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            _ => o.push(c),
        }
    }
    o
}

fn html_inline(text: &str) -> String {
    let mut o = String::new();
    for sp in spans(text) {
        let mut t = esc(&sp.text);
        if sp.sty.code {
            t = format!("<code>{t}</code>");
        }
        if sp.sty.italic {
            t = format!("<em>{t}</em>");
        }
        if sp.sty.bold {
            t = format!("<strong>{t}</strong>");
        }
        o.push_str(&t);
    }
    o
}

const CSS: &str = "body{font-family:'Helvetica Neue','Kohinoor Bangla','Bangla Sangam MN',Helvetica,Arial,'Nirmala UI','Noto Sans Bengali','Noto Sans','Liberation Sans','DejaVu Sans',sans-serif;font-size:11pt;line-height:1.4;color:#111;}\
h1{font-size:20pt;margin:14pt 0 6pt;}h2{font-size:16pt;margin:12pt 0 6pt;}h3{font-size:13pt;margin:10pt 0 4pt;}\
h4,h5,h6{font-size:11pt;margin:8pt 0 4pt;}p{margin:0 0 8pt;}\
code{font-family:Menlo,Consolas,'DejaVu Sans Mono','Liberation Mono',Courier,monospace;font-size:9.5pt;background-color:#f2f2f2;}\
pre{font-family:Menlo,Consolas,'DejaVu Sans Mono','Liberation Mono',Courier,monospace;font-size:9pt;background-color:#f2f2f2;padding:6pt;margin:8pt 0 8pt;white-space:pre-wrap;}\
table{border-collapse:collapse;margin:0 0 10pt;}th,td{border:1px solid #999;padding:3pt 6pt;text-align:left;vertical-align:top;}\
th{background-color:#e7e6e6;font-weight:bold;}blockquote{margin:0 0 8pt 18pt;color:#555;font-style:italic;}\
hr{border:0;border-top:1px solid #999;margin:8pt 0;}ul,ol{margin:8pt 0 8pt;}";

/// Turns Markdown into a small self-contained HTML document (inline CSS, no scripts, no external URLs).
/// Input over 5 MB is cut at 5 MB.
pub fn html_from_markdown(md: &str) -> String {
    let mut md = md;
    if md.len() > MAX_TEXT {
        let mut cut = MAX_TEXT;
        while !md.is_char_boundary(cut) {
            cut -= 1;
        }
        md = &md[..cut];
    }
    let mut body = String::new();
    let mut title = String::new();
    for block in blocks(md) {
        match block {
            Block::Heading(lv, text) => {
                if title.is_empty() {
                    title = plain(&text);
                }
                body.push_str(&format!("<h{lv}>{}</h{lv}>\n", html_inline(&text)));
            }
            Block::Para(text) => body.push_str(&format!("<p>{}</p>\n", html_inline(&text))),
            Block::Quote(text) => body.push_str(&format!("<blockquote>{}</blockquote>\n", html_inline(&text))),
            Block::List(items) => {
                let mut stack: Vec<(usize, bool)> = Vec::new();
                for it in items {
                    let lv = it.level;
                    while let Some(&(l, o)) = stack.last() {
                        if l > lv || (l == lv && o != it.ordered) {
                            body.push_str(if o { "</li></ol>\n" } else { "</li></ul>\n" });
                            stack.pop();
                        } else {
                            break;
                        }
                    }
                    match stack.last() {
                        Some(&(l, _)) if l == lv => body.push_str("</li>\n"),
                        _ => {
                            let open = if it.ordered {
                                if it.num != 1 { format!("<ol start=\"{}\">", it.num) } else { "<ol>".into() }
                            } else {
                                "<ul>".into()
                            };
                            body.push_str(&open);
                            stack.push((lv, it.ordered));
                        }
                    }
                    body.push_str(&format!("<li>{}", html_inline(&it.text)));
                }
                while let Some((_, o)) = stack.pop() {
                    body.push_str(if o { "</li></ol>\n" } else { "</li></ul>\n" });
                }
            }
            Block::Table(header, rows) => {
                let ncols = header.len().max(rows.iter().map(|r| r.len()).max().unwrap_or(0)).max(1);
                body.push_str("<table border=\"1\" cellspacing=\"0\" cellpadding=\"4\">\n<tr>");
                for c in 0..ncols {
                    body.push_str(&format!("<th>{}</th>", html_inline(header.get(c).map(|s| s.as_str()).unwrap_or(""))));
                }
                body.push_str("</tr>\n");
                for r in rows {
                    body.push_str("<tr>");
                    for c in 0..ncols {
                        body.push_str(&format!("<td>{}</td>", html_inline(r.get(c).map(|s| s.as_str()).unwrap_or(""))));
                    }
                    body.push_str("</tr>\n");
                }
                body.push_str("</table>\n");
            }
            Block::Code(lines) => body.push_str(&format!("<pre>{}</pre>\n", esc(&lines.join("\n")))),
            Block::Rule => body.push_str("<hr>\n"),
        }
    }
    format!(
        "<!DOCTYPE html>\n<html><head><meta charset=\"utf-8\"><title>{}</title><style>{CSS}</style></head><body>\n{body}</body></html>\n",
        esc(&title)
    )
}

// ---------------------------------------------------------------------------------------------
// Excel
// ---------------------------------------------------------------------------------------------

/// A cell value that should be stored as a number (keeps leading zeros, `+` signs and long digit
/// strings such as phone or ID numbers as text).
fn as_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t.len() > 40 || t.starts_with('+') {
        return None;
    }
    if !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | 'e' | 'E' | '+')) {
        return None;
    }
    let unsigned = t.strip_prefix('-').unwrap_or(t);
    let ub = unsigned.as_bytes();
    if ub.len() > 1 && ub[0] == b'0' && ub[1].is_ascii_digit() {
        return None;
    }
    if !ub.first().map(|c| c.is_ascii_digit() || *c == b'.').unwrap_or(false) {
        return None;
    }
    let mantissa = unsigned.split(['e', 'E']).next().unwrap_or("");
    if mantissa.chars().filter(|c| c.is_ascii_digit()).count() > 15 {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Makes a sheet name valid for Excel and unique among `taken` (compared case-insensitively).
fn sheet_name(raw: &str, index: usize, taken: &mut Vec<String>) -> String {
    let mut s: String = raw
        .chars()
        .map(|c| if matches!(c, '[' | ']' | ':' | '*' | '?' | '/' | '\\') || c.is_control() { '_' } else { c })
        .collect();
    s = s.trim().trim_matches('\'').trim().to_string();
    if s.is_empty() {
        s = format!("Sheet{}", index + 1);
    }
    if s.eq_ignore_ascii_case("history") {
        s.push('_');
    }
    let fit = |s: &str, max: usize| -> String { s.chars().take(max).collect::<String>().trim_end().to_string() };
    let base = fit(&s, 31);
    let mut name = base.clone();
    let mut n = 2;
    while taken.iter().any(|t| t.to_lowercase() == name.to_lowercase()) {
        let suffix = format!(" ({n})");
        name = format!("{}{suffix}", fit(&base, 31 - suffix.chars().count()));
        n += 1;
    }
    taken.push(name.clone());
    name
}

/// A cell is written as a live formula only when it is plain arithmetic over cells with a few everyday
/// functions. Anything else that starts with "=" (links to other files or programs, web requests, lookups into
/// other workbooks) stays text: the workbook is model-written and the user opens it without reading formulas.
fn safe_formula(cell: &str) -> bool {
    const FUNCS: &[&str] = &["SUM", "AVERAGE", "MIN", "MAX", "COUNT", "COUNTA", "ROUND", "ROUNDUP", "ROUNDDOWN", "ABS", "PRODUCT", "IF", "AND", "OR", "NOT", "SUMIF", "COUNTIF", "AVERAGEIF", "INT", "MOD", "POWER", "SQRT"];
    let Some(body) = cell.strip_prefix('=') else { return false };
    if body.is_empty() || body.len() > 500 || !body.chars().all(|c| c.is_ascii_alphanumeric() || " $:,.+-*/()<>=%".contains(c)) {
        return false;
    }
    // Every name followed by "(" must be an allowed function; other letter runs are cell references (A1, $B$2).
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_alphabetic() {
            let start = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'$') {
                i += 1;
            }
            let word = &body[start..i];
            if b.get(i) == Some(&b'(') {
                if !FUNCS.contains(&word.to_ascii_uppercase().as_str()) {
                    return false;
                }
            } else {
                let w = word.replace('$', "");
                let letters = w.chars().take_while(|c| c.is_ascii_alphabetic()).count();
                if letters == 0 || letters > 3 || letters == w.len() || !w[letters..].chars().all(|c| c.is_ascii_digit()) {
                    return false;
                }
            }
        } else {
            i += 1;
        }
    }
    true
}

/// Builds an Excel workbook. Numbers become numbers, `=…` becomes a formula, the first row is bold.
pub fn xlsx_from_sheets(sheets: &[Sheet]) -> Result<Vec<u8>> {
    if sheets.len() > MAX_SHEETS {
        return Err(Error::msg(format!("Too many sheets ({}); the limit is {MAX_SHEETS}.", sheets.len())));
    }
    let rows: usize = sheets.iter().map(|s| s.rows.len()).sum();
    if rows > MAX_ROWS {
        return Err(Error::msg(format!("Too many rows ({rows}); the limit is {MAX_ROWS} for one workbook.")));
    }
    let bytes: usize = sheets.iter().flat_map(|s| s.rows.iter().flatten()).map(|c| c.len() + 1).sum();
    too_big(bytes)?;
    for s in sheets {
        for (r, row) in s.rows.iter().enumerate() {
            if row.len() > EXCEL_MAX_COLS {
                return Err(Error::msg(format!(
                    "Sheet \"{}\" row {} has {} columns; Excel allows {EXCEL_MAX_COLS}.",
                    s.name,
                    r + 1,
                    row.len()
                )));
            }
            if let Some(c) = row.iter().position(|c| c.chars().count() > EXCEL_MAX_CELL) {
                return Err(Error::msg(format!(
                    "Sheet \"{}\" row {} column {} is longer than Excel's {EXCEL_MAX_CELL}-character cell limit.",
                    s.name,
                    r + 1,
                    c + 1
                )));
            }
        }
    }
    guarded("Excel file", || build_xlsx(sheets))
}

fn build_xlsx(sheets: &[Sheet]) -> Result<Vec<u8>> {
    use rust_xlsxwriter::{Format, Formula, Workbook};
    let xe = |e: rust_xlsxwriter::XlsxError| Error::msg(format!("Could not write the Excel file: {e}"));
    let mut wb = Workbook::new();
    let bold = Format::new().set_bold();
    let plain = Format::new();
    let mut taken = Vec::new();
    let empty = [Sheet { name: "Sheet1".into(), rows: Vec::new() }];
    let sheets = if sheets.is_empty() { &empty[..] } else { sheets };
    for (k, sh) in sheets.iter().enumerate() {
        let name = sheet_name(&sh.name, k, &mut taken);
        let ws = wb.add_worksheet();
        ws.set_name(&name).map_err(xe)?;
        let mut widths: Vec<usize> = Vec::new();
        for (r, row) in sh.rows.iter().enumerate() {
            let fmt = if r == 0 { &bold } else { &plain };
            let r32 = r as u32;
            for (c, cell) in row.iter().enumerate() {
                let c16 = c as u16;
                let len = cell.lines().map(|l| l.chars().count()).max().unwrap_or(0);
                if widths.len() <= c {
                    widths.resize(c + 1, 0);
                }
                if cell.is_empty() {
                    continue;
                }
                if safe_formula(cell) {
                    ws.write_formula_with_format(r32, c16, Formula::new(cell.as_str()), fmt).map_err(xe)?;
                    widths[c] = widths[c].max(10);
                } else if let Some(v) = as_number(cell) {
                    ws.write_number_with_format(r32, c16, v, fmt).map_err(xe)?;
                    widths[c] = widths[c].max(len);
                } else {
                    ws.write_string_with_format(r32, c16, cell.as_str(), fmt).map_err(xe)?;
                    widths[c] = widths[c].max(len);
                }
            }
        }
        for (c, w) in widths.iter().enumerate() {
            let w = ((*w as f64) * 1.1 + 2.0).clamp(8.0, 60.0);
            ws.set_column_width(c as u16, w).map_err(xe)?;
        }
    }
    wb.save_to_buffer().map_err(xe)
}

// ---------------------------------------------------------------------------------------------
// Text → sheets
// ---------------------------------------------------------------------------------------------

/// The sheet name in a `## Sheet: Name` line.
fn sheet_marker(line: &str) -> Option<String> {
    let t = line.trim();
    let rest = t.strip_prefix('#')?.trim_start_matches('#').trim_start();
    let lower = rest.to_lowercase();
    if lower.starts_with("sheet:") {
        Some(rest["sheet:".len()..].trim().to_string())
    } else {
        None
    }
}

fn strip_md(cell: &str) -> String {
    let c = cell.trim();
    for m in ["**", "__", "`"] {
        if c.len() > 2 * m.len() && c.starts_with(m) && c.ends_with(m) {
            return c[m.len()..c.len() - m.len()].trim().to_string();
        }
    }
    c.to_string()
}

fn md_table_rows(text: &str) -> Option<Vec<Vec<String>>> {
    let lines: Vec<&str> = text.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).collect();
    if lines.len() < 2 || !lines[0].starts_with('|') || !is_table_sep(lines[1]) {
        return None;
    }
    Some(
        lines
            .iter()
            .filter(|l| !is_table_sep(l) && l.contains('|'))
            .map(|l| table_cells(l).iter().map(|c| strip_md(c)).collect())
            .collect(),
    )
}

/// Parses delimited text (RFC 4180 quoting: quoted fields may hold the delimiter, `""` and newlines).
fn csv_rows(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut was_quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
            continue;
        }
        match c {
            '"' if field.is_empty() && !was_quoted => {
                quoted = true;
                was_quoted = true;
            }
            '\r' => {}
            '\n' => {
                row.push(std::mem::take(&mut field));
                rows.push(std::mem::take(&mut row));
                was_quoted = false;
            }
            c if c == delim => {
                row.push(std::mem::take(&mut field));
                was_quoted = false;
            }
            _ => field.push(c),
        }
    }
    if !field.is_empty() || !row.is_empty() || was_quoted {
        row.push(field);
        rows.push(row);
    }
    while rows.last().map(|r| r.iter().all(|c| c.is_empty())).unwrap_or(false) {
        rows.pop();
    }
    rows
}

fn rows_of(text: &str) -> Vec<Vec<String>> {
    if let Some(rows) = md_table_rows(text) {
        return rows;
    }
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    let delim = if first.contains('\t') && !first.contains(',') {
        '\t'
    } else if first.contains(';') && !first.contains(',') {
        ';'
    } else {
        ','
    };
    let text = text.trim_start_matches('\u{feff}');
    let text = text.trim_start_matches(['\n', '\r']);
    csv_rows(text, delim)
}

/// Splits text into sheets: CSV/TSV (one sheet "Sheet1"), a Markdown table, or several sections
/// headed by `## Sheet: Name` lines (each section CSV or a Markdown table).
pub fn sheets_from_text(text: &str) -> Vec<Sheet> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut cur_name: Option<String> = None;
    let mut cur = String::new();
    let mut any_marker = false;
    for line in text.split_inclusive('\n') {
        if let Some(name) = sheet_marker(line) {
            any_marker = true;
            if cur_name.is_some() || !cur.trim().is_empty() {
                sections.push((cur_name.take().unwrap_or_else(|| "Sheet1".into()), std::mem::take(&mut cur)));
            }
            cur.clear();
            cur_name = Some(name);
        } else {
            cur.push_str(line);
        }
    }
    if cur_name.is_some() || !cur.trim().is_empty() || !any_marker {
        sections.push((cur_name.unwrap_or_else(|| "Sheet1".into()), cur));
    }
    sections.into_iter().map(|(name, body)| Sheet { name, rows: rows_of(&body) }).collect()
}

// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    #[test]
    fn only_plain_arithmetic_becomes_a_live_formula() {
        for ok in ["=SUM(B2:B3)", "=A1+B1*2", "=ROUND(AVERAGE($C$2:$C$9),2)", "=IF(A1>10,B1,0)", "=sum(a1:a3)"] {
            assert!(safe_formula(ok), "{ok}");
        }
        for bad in ["=", "=cmd|'/c calc'!A1", "=HYPERLINK(A1)", "=WEBSERVICE(A1)", "=[book.xlsx]Sheet1!A1", "=Sheet2!A1", "=INDIRECT(A1)", "=A1&B1", "=DDE(A1)", "=IMPORTXML(A1)", "=EXEC(A1)", "=1+\"x\"", "=ABCD1"] {
            assert!(!safe_formula(bad), "{bad}");
        }
    }

    use super::*;
    use std::io::Read;

    const BN: &str = "আমার নাম বেঞ্জামিন। এটা একটা পরীক্ষা।";

    fn doc_xml(bytes: &[u8]) -> String {
        let mut z = zip::ZipArchive::new(Cursor::new(bytes)).expect("docx is a zip");
        let mut s = String::new();
        z.by_name("word/document.xml").expect("document.xml").read_to_string(&mut s).unwrap();
        s
    }

    #[test]
    fn docx_has_text_table_bangla() {
        let md = format!(
            "# Report title\n\nIntro with **bold**, *italic* and `code` and [a link](https://example.com).\n\n{BN}\n\n\
             - one\n- two\n  - nested\n1. first\n2. second\n\n| Name | Qty | Note |\n|---|---:|---|\n| Apple | 3 | ভালো |\n| Pear | 5 | a \\| b |\n\n\
             ```rust\nfn main() {{}}\n    indented\n```\n\n---\n\n> quoted\n"
        );
        let bytes = docx_from_markdown(&md).unwrap();
        let x = doc_xml(&bytes);
        assert!(x.contains("Report title"));
        assert!(x.contains("Heading1"));
        assert!(x.contains(BN), "Bangla text must survive unchanged");
        assert!(x.contains("ভালো"));
        assert!(x.contains("<w:tbl>"), "table must be a real Word table");
        assert_eq!(x.matches("<w:tr>").count() + x.matches("<w:tr ").count(), 3);
        assert!(x.contains("Apple") && x.contains("a | b"));
        assert!(x.contains("<w:b />") || x.contains("<w:b/>"), "bold runs present");
        assert!(x.contains("<w:i />") || x.contains("<w:i/>"), "italic runs present");
        assert!(x.contains("Courier New"));
        assert!(x.contains("fn main() {}"));
        assert!(x.contains("    indented"));
        assert!(x.contains("[https://example.com]"));
        assert!(!x.contains("**bold**"));
        assert!(x.contains("•") && x.contains("1.") && x.contains("2."));
    }

    #[test]
    fn docx_escapes_markup() {
        let x = doc_xml(&docx_from_markdown("a < b & c > d <script>").unwrap());
        assert!(x.contains("a &lt; b &amp; c &gt; d &lt;script&gt;"));
        // Empty input still makes a valid file.
        doc_xml(&docx_from_markdown("").unwrap());
    }

    #[test]
    fn markdown_blocks_and_inline() {
        let b = blocks("Title\n===\n\ntext\nmore\n\n* * *\n## H2 ##\n");
        assert_eq!(
            b,
            vec![
                Block::Heading(1, "Title".into()),
                Block::Para("text more".into()),
                Block::Rule,
                Block::Heading(2, "H2".into())
            ]
        );
        let s = spans("a **b *c* d** snake_case_name *x*");
        let text: String = s.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(text, "a b c d snake_case_name x");
        assert!(s.iter().any(|s| s.text == "c" && s.sty.bold && s.sty.italic));
        assert!(s.iter().any(|s| s.text == "x" && s.sty.italic && !s.sty.bold));
        assert_eq!(plain("***both***"), "both");
        assert_eq!(plain("2 * 3 * 4"), "2 * 3 * 4");
        assert_eq!(plain("**unclosed"), "**unclosed");
    }

    #[test]
    fn html_is_escaped_and_has_no_urls() {
        let h = html_from_markdown(&format!(
            "# T <x>\n\n[click](https://evil.example/a\"b) ![img](http://x/y.png) <script>alert(1)</script>\n\n{BN}\n\n| a | b |\n|-|-|\n| 1 | 2 |\n"
        ));
        assert!(!h.contains("<script"));
        assert!(!h.contains("href=") && !h.contains("src="));
        assert!(h.contains("click [https://evil.example/a&quot;b]"));
        assert!(h.contains("&lt;script&gt;"));
        assert!(h.contains(BN));
        assert!(h.contains("<table") && h.contains("<th>a</th>") && h.contains("<td>2</td>"));
        assert!(h.contains("<title>T &lt;x&gt;</title>"));
    }

    #[test]
    fn html_nested_lists_balance() {
        let h = html_from_markdown("- a\n  - b\n  - c\n- d\n1. x\n");
        assert_eq!(h.matches("<ul>").count(), h.matches("</ul>").count());
        assert_eq!(h.matches("<ol>").count(), h.matches("</ol>").count());
        assert_eq!(h.matches("<li>").count(), h.matches("</li>").count());
    }

    #[test]
    fn xlsx_roundtrip() {
        use calamine::{Data, Reader, Xlsx};
        let sheets = vec![
            Sheet {
                name: "Sales: Q1/Q2 [draft]".into(),
                rows: vec![
                    vec!["Item".into(), "Qty".into(), "Phone".into()],
                    vec!["আম".into(), "12".into(), "01712345678".into()],
                    vec!["Pear".into(), "3.5".into(), "+8801".into()],
                    vec!["Total".into(), "=SUM(B2:B3)".into(), "".into()],
                ],
            },
            Sheet { name: "sales: q1/q2 [draft]".into(), rows: vec![vec!["x".into()]] },
            Sheet { name: "".into(), rows: vec![] },
            Sheet { name: "A name that is far longer than thirty one characters".into(), rows: vec![] },
        ];
        let bytes = xlsx_from_sheets(&sheets).unwrap();
        let mut wb: Xlsx<_> = Xlsx::new(Cursor::new(bytes)).unwrap();
        let names = wb.sheet_names();
        assert_eq!(names[0], "Sales_ Q1_Q2 _draft_");
        assert_eq!(names[1], "sales_ q1_q2 _draft_ (2)");
        assert_eq!(names[2], "Sheet3");
        // Cut to 31 characters; the trailing space left by the cut is trimmed.
        assert_eq!(names[3], "A name that is far longer than");
        let r = wb.worksheet_range(&names[0]).unwrap();
        assert_eq!(r.get_value((1, 0)), Some(&Data::String("আম".into())));
        assert_eq!(r.get_value((1, 1)), Some(&Data::Float(12.0)));
        assert_eq!(r.get_value((2, 1)), Some(&Data::Float(3.5)));
        assert_eq!(r.get_value((1, 2)), Some(&Data::String("01712345678".into())));
        assert_eq!(r.get_value((2, 2)), Some(&Data::String("+8801".into())));
        let f = wb.worksheet_formula(&names[0]).unwrap();
        assert!(f.used_cells().any(|(_, _, v)| v.contains("SUM(B2:B3)")), "formula kept");
        let r2 = wb.worksheet_range(&names[1]).unwrap();
        assert_eq!(r2.get_value((0, 0)), Some(&Data::String("x".into())));
    }

    #[test]
    fn numbers_and_names() {
        assert_eq!(as_number("42"), Some(42.0));
        assert_eq!(as_number("-0.5"), Some(-0.5));
        assert_eq!(as_number("1e3"), Some(1000.0));
        assert_eq!(as_number("007"), None);
        assert_eq!(as_number("+5"), None);
        assert_eq!(as_number("1234567890123456"), None);
        assert_eq!(as_number("inf"), None);
        assert_eq!(as_number("NaN"), None);
        assert_eq!(as_number("1,234"), None);
        let mut t = Vec::new();
        assert_eq!(sheet_name("'History'", 0, &mut t), "History_");
        assert_eq!(sheet_name("a*b?c", 1, &mut t), "a_b_c");
        assert_eq!(sheet_name("A_B_C", 2, &mut t), "A_B_C (2)");
    }

    #[test]
    fn csv_quoting() {
        let s = sheets_from_text("name,note,qty\n\"Smith, J\",\"He said \"\"hi\"\"\",3\n\"multi\nline\",x,4\r\n\n");
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].name, "Sheet1");
        assert_eq!(
            s[0].rows,
            vec![
                vec!["name", "note", "qty"],
                vec!["Smith, J", "He said \"hi\"", "3"],
                vec!["multi\nline", "x", "4"],
            ]
            .into_iter()
            .map(|r| r.into_iter().map(String::from).collect::<Vec<_>>())
            .collect::<Vec<_>>()
        );
        let tsv = sheets_from_text("a\tb\n1\t2\n");
        assert_eq!(tsv[0].rows[1], vec!["1", "2"]);
    }

    #[test]
    fn multi_sheet_and_markdown_table() {
        let s = sheets_from_text("## Sheet: Fruits\na,b\n1,2\n\n## Sheet: Table\n| x | y |\n|---|---|\n| **3** | 4 |\n");
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].name, "Fruits");
        assert_eq!(s[0].rows, vec![vec!["a", "b"], vec!["1", "2"]]);
        assert_eq!(s[1].name, "Table");
        assert_eq!(s[1].rows, vec![vec!["x", "y"], vec!["3", "4"]]);
        let only = sheets_from_text("| h1 | h2 |\n| :-- | --: |\n| a | b |\n");
        assert_eq!(only[0].rows, vec![vec!["h1", "h2"], vec!["a", "b"]]);
        let bytes = xlsx_from_sheets(&s).unwrap();
        assert!(bytes.starts_with(b"PK"));
    }

    #[test]
    fn caps() {
        let big = "a".repeat(MAX_TEXT + 1);
        assert!(docx_from_markdown(&big).unwrap_err().to_string().contains("5 MB"));
        let many: Vec<Sheet> = (0..51).map(|i| Sheet { name: format!("S{i}"), rows: vec![] }).collect();
        assert!(xlsx_from_sheets(&many).unwrap_err().to_string().contains("Too many sheets"));
        let rows = vec![Sheet { name: "R".into(), rows: vec![vec![]; MAX_ROWS + 1] }];
        assert!(xlsx_from_sheets(&rows).unwrap_err().to_string().contains("Too many rows"));
        let wide = vec![Sheet { name: "W".into(), rows: vec![vec![String::new(); EXCEL_MAX_COLS + 1]] }];
        assert!(xlsx_from_sheets(&wide).unwrap_err().to_string().contains("columns"));
        let huge_cell = vec![Sheet { name: "C".into(), rows: vec![vec!["x".repeat(EXCEL_MAX_CELL + 1)]] }];
        assert!(xlsx_from_sheets(&huge_cell).unwrap_err().to_string().contains("cell limit"));
        assert!(html_from_markdown(&big).len() < MAX_TEXT + 10_000);
    }

    #[test]
    fn panics_become_errors() {
        let r: Result<()> = guarded("test file", || panic!("boom"));
        assert!(r.unwrap_err().to_string().contains("boom"));
    }
}
