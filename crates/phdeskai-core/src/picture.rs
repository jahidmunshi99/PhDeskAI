//! Pictures and scanned PDF pages turned into greyscale for Tesseract, in Rust. Used on Windows and Linux (macOS
//! does this in `phdeskai-ocr` with its own image and PDF code).
//!
//! A scanned PDF page is a picture embedded in the PDF, so the page's largest embedded picture is decoded (JPEG,
//! CCITT fax G3/G4, or raw pixels behind Flate/LZW) instead of drawing the whole page. JPEG 2000 and JBIG2 pictures
//! are not decoded (no small pure-Rust decoder): such pages say so.
//!
//! Every size is checked BEFORE anything is unpacked, so a small file that would unpack to gigabytes never does.

use crate::{Error, Result};
use image::{GrayImage, Luma};
use std::io::Read;

/// Most pixels a picture or a page picture may have (checked from its header, before decoding).
pub const MAX_PIXELS: u64 = 80_000_000;
/// Long side the picture is shrunk to for reading (as on macOS).
pub const MAX_SIDE: u32 = 4000;
/// Pictures with a long side under this are enlarged 2× first: Tesseract misses small screen text.
const SMALL_SIDE: u32 = 1600;

/// A picture file's bytes (png, jpeg, gif, webp, bmp) as greyscale on white, upright, at most `MAX_SIDE` px.
pub fn decode_gray(bytes: &[u8]) -> Result<GrayImage> {
    let reader = || image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().map_err(|_| Error::msg("damaged picture"));
    let (w, h) = reader()?.into_dimensions().map_err(|_| Error::msg("not a supported picture"))?;
    check_size(w as u64, h as u64)?;
    let mut r = reader()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(w);
    limits.max_image_height = Some(h);
    limits.max_alloc = Some(MAX_PIXELS * 4 + (64 << 20));
    r.limits(limits);
    let mut dec = r.into_decoder().map_err(|_| Error::msg("not a supported picture"))?;
    use image::ImageDecoder as _;
    let orientation = dec.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(dec).map_err(|_| Error::msg("damaged picture"))?;
    img.apply_orientation(orientation);
    Ok(fit(on_white(&img)))
}

fn check_size(w: u64, h: u64) -> Result<()> {
    if w == 0 || h == 0 || w.saturating_mul(h) > MAX_PIXELS || w > 65_000 || h > 65_000 {
        return Err(Error::msg("the picture is too large to read"));
    }
    Ok(())
}

/// Greyscale with transparency put on white (a screenshot with a clear background would otherwise turn black).
fn on_white(img: &image::DynamicImage) -> GrayImage {
    if !img.color().has_alpha() {
        return img.to_luma8();
    }
    let la = img.to_luma_alpha8();
    GrayImage::from_fn(la.width(), la.height(), |x, y| {
        let p = la.get_pixel(x, y);
        let (l, a) = (p[0] as u32, p[1] as u32);
        Luma([((l * a + 255 * (255 - a)) / 255) as u8])
    })
}

/// Shrinks to `MAX_SIDE`, or enlarges small pictures 2×.
fn fit(g: GrayImage) -> GrayImage {
    let long = g.width().max(g.height());
    if long > MAX_SIDE {
        let s = MAX_SIDE as f64 / long as f64;
        let (w, h) = (((g.width() as f64 * s) as u32).max(1), ((g.height() as f64 * s) as u32).max(1));
        image::imageops::resize(&g, w, h, image::imageops::FilterType::Triangle)
    } else if long < SMALL_SIDE {
        image::imageops::resize(&g, g.width() * 2, g.height() * 2, image::imageops::FilterType::CatmullRom)
    } else {
        g
    }
}

/// The picture as 8-bit PGM, written as a private file (Tesseract reads PGM without any image library).
pub fn write_pgm(g: &GrayImage, path: &std::path::Path) -> Result<()> {
    let mut out = format!("P5\n{} {}\n255\n", g.width(), g.height()).into_bytes();
    out.extend_from_slice(g.as_raw());
    crate::store::write_private(path, &out)
}

// ---------- scanned PDF pages ----------

/// A PDF opened once for reading several scanned pages.
pub struct ScannedPdf {
    doc: lopdf::Document,
    pages: std::collections::BTreeMap<u32, lopdf::ObjectId>,
}

impl ScannedPdf {
    pub fn open(bytes: &[u8]) -> Result<Self> {
        let doc = lopdf::Document::load_mem(bytes).map_err(|_| Error::msg("the PDF could not be opened"))?;
        let pages = doc.get_pages();
        Ok(ScannedPdf { doc, pages })
    }

    /// Page `n` (from 1) as greyscale: its largest embedded picture, turned as the page is turned.
    pub fn page(&self, n: u32) -> Result<GrayImage> {
        let id = *self.pages.get(&n).ok_or_else(|| Error::msg("no such page"))?;
        let mut found: Vec<&lopdf::Stream> = Vec::new();
        if let Ok((own, inherited)) = self.doc.get_page_resources(id) {
            let mut dicts: Vec<&lopdf::Dictionary> = own.into_iter().collect();
            dicts.extend(inherited.iter().filter_map(|r| self.doc.get_dictionary(*r).ok()));
            for d in dicts {
                self.images_in(d, 0, &mut found);
            }
        }
        let best = found
            .into_iter()
            .max_by_key(|s| num(&self.doc, &s.dict, b"Width").unwrap_or(0).saturating_mul(num(&self.doc, &s.dict, b"Height").unwrap_or(0)))
            .ok_or_else(|| Error::msg("the page has no picture"))?;
        let g = decode_pdf_image(&self.doc, best)?;
        let g = match self.rotation(id).rem_euclid(360) {
            90 => image::imageops::rotate90(&g),
            180 => image::imageops::rotate180(&g),
            270 => image::imageops::rotate270(&g),
            _ => g,
        };
        // Mostly dark = colours came out inverted (a BlackIs1/Decode mix-up): scans are dark text on light paper.
        let mean = g.as_raw().iter().map(|&v| v as u64).sum::<u64>() / (g.as_raw().len().max(1) as u64);
        let g = if mean < 90 { GrayImage::from_fn(g.width(), g.height(), |x, y| Luma([255 - g.get_pixel(x, y)[0]])) } else { g };
        Ok(fit_page(g))
    }

    /// Picture streams in a resources dictionary, and in its forms (a few levels deep).
    fn images_in<'a>(&'a self, res: &'a lopdf::Dictionary, depth: u32, out: &mut Vec<&'a lopdf::Stream>) {
        let Some(xo) = res.get(b"XObject").ok().and_then(|o| self.doc.dereference(o).ok()).and_then(|(_, o)| o.as_dict().ok()) else { return };
        for (_, v) in xo.iter() {
            let Ok((_, obj)) = self.doc.dereference(v) else { continue };
            let Ok(s) = obj.as_stream() else { continue };
            match s.dict.get(b"Subtype").and_then(|o| o.as_name()) {
                Ok(b"Image") => out.push(s),
                Ok(b"Form") if depth < 3 => {
                    if let Some(r) = s.dict.get(b"Resources").ok().and_then(|o| self.doc.dereference(o).ok()).and_then(|(_, o)| o.as_dict().ok()) {
                        self.images_in(r, depth + 1, out);
                    }
                }
                _ => {}
            }
        }
    }

    /// The page's /Rotate, inherited from its parents when it has none.
    fn rotation(&self, mut id: lopdf::ObjectId) -> i64 {
        for _ in 0..32 {
            let Ok(d) = self.doc.get_dictionary(id) else { return 0 };
            if let Ok(r) = d.get(b"Rotate").and_then(|o| o.as_i64()) {
                return r;
            }
            match d.get(b"Parent").and_then(|o| o.as_reference()) {
                Ok(p) => id = p,
                Err(_) => return 0,
            }
        }
        0
    }
}

/// Page pictures: shrunk to `MAX_SIDE`, never enlarged (scans are already 150–600 dpi).
fn fit_page(g: GrayImage) -> GrayImage {
    if g.width().max(g.height()) > MAX_SIDE {
        fit(g)
    } else {
        g
    }
}

fn num(doc: &lopdf::Document, d: &lopdf::Dictionary, key: &[u8]) -> Option<u64> {
    let (_, o) = doc.dereference(d.get(key).ok()?).ok()?;
    o.as_i64().ok().filter(|v| *v >= 0).map(|v| v as u64)
}

fn names(doc: &lopdf::Document, o: Option<&lopdf::Object>) -> Vec<Vec<u8>> {
    let Some(o) = o.and_then(|o| doc.dereference(o).ok()).map(|(_, o)| o) else { return Vec::new() };
    match o {
        lopdf::Object::Name(n) => vec![n.clone()],
        lopdf::Object::Array(a) => a.iter().filter_map(|x| doc.dereference(x).ok().and_then(|(_, x)| x.as_name().ok()).map(|n| n.to_vec())).collect(),
        _ => Vec::new(),
    }
}

/// DecodeParms for filter `i` (a dictionary, or an array of them).
fn parms<'a>(doc: &'a lopdf::Document, d: &'a lopdf::Dictionary, i: usize) -> Option<&'a lopdf::Dictionary> {
    let (_, o) = doc.dereference(d.get(b"DecodeParms").or_else(|_| d.get(b"DP")).ok()?).ok()?;
    match o {
        lopdf::Object::Dictionary(p) => (i == 0).then_some(p),
        lopdf::Object::Array(a) => a.get(i).and_then(|x| doc.dereference(x).ok()).and_then(|(_, x)| x.as_dict().ok()),
        _ => None,
    }
}

fn pnum(p: Option<&lopdf::Dictionary>, key: &[u8], default: i64) -> i64 {
    p.and_then(|p| p.get(key).ok()).and_then(|o| o.as_i64().ok()).unwrap_or(default)
}

/// How the picture's samples become colours.
enum Space {
    Gray,
    Rgb,
    Cmyk,
    /// Separation / DeviceN with one colourant: more ink = darker.
    Ink,
    /// Palette of `base` colours (gray/rgb/cmyk), `n` components each.
    Indexed { base: Box<Space>, table: Vec<u8> },
}

impl Space {
    fn comps(&self) -> usize {
        match self {
            Space::Gray | Space::Ink | Space::Indexed { .. } => 1,
            Space::Rgb => 3,
            Space::Cmyk => 4,
        }
    }
}

fn space(doc: &lopdf::Document, o: Option<&lopdf::Object>, depth: u32) -> Result<Space> {
    let Some((_, o)) = o.and_then(|o| doc.dereference(o).ok()) else { return Ok(Space::Gray) };
    let unsupported = || Error::msg("the page picture uses a colour type that cannot be read");
    match o {
        lopdf::Object::Name(n) => match n.as_slice() {
            b"DeviceGray" | b"CalGray" | b"G" => Ok(Space::Gray),
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Ok(Space::Rgb),
            b"DeviceCMYK" | b"CMYK" => Ok(Space::Cmyk),
            _ => Err(unsupported()),
        },
        lopdf::Object::Array(a) if !a.is_empty() && depth < 3 => {
            let kind = a[0].as_name().map_err(|_| unsupported())?;
            match kind {
                b"CalGray" => Ok(Space::Gray),
                b"CalRGB" | b"Lab" => Ok(Space::Rgb),
                b"ICCBased" => {
                    let s = a.get(1).and_then(|x| doc.dereference(x).ok()).and_then(|(_, x)| x.as_stream().ok()).ok_or_else(unsupported)?;
                    match s.dict.get(b"N").and_then(|n| n.as_i64()).unwrap_or(3) {
                        1 => Ok(Space::Gray),
                        4 => Ok(Space::Cmyk),
                        _ => Ok(Space::Rgb),
                    }
                }
                b"Separation" => Ok(Space::Ink),
                b"DeviceN" => match a.get(1).and_then(|x| doc.dereference(x).ok()).and_then(|(_, x)| x.as_array().ok()).map(|v| v.len()) {
                    Some(1) => Ok(Space::Ink),
                    _ => Err(unsupported()),
                },
                b"Indexed" | b"I" => {
                    let base = space(doc, a.get(1), depth + 1)?;
                    let hival = a.get(2).and_then(|x| x.as_i64().ok()).unwrap_or(255).clamp(0, 255) as usize;
                    let table = match a.get(3).and_then(|x| doc.dereference(x).ok()).map(|(_, x)| x) {
                        Some(lopdf::Object::String(s, _)) => s.clone(),
                        Some(lopdf::Object::Stream(s)) => inflate_all(doc, s, (hival + 1) * 4 + 16)?,
                        _ => return Err(unsupported()),
                    };
                    if table.len() < (hival + 1) * base.comps() {
                        return Err(Error::msg("damaged page picture"));
                    }
                    Ok(Space::Indexed { base: Box::new(base), table })
                }
                _ => Err(unsupported()),
            }
        }
        _ => Err(unsupported()),
    }
}

/// One colour (components 0–255) as grey.
fn to_gray(sp: &Space, c: &[u8]) -> u8 {
    match sp {
        Space::Gray => c[0],
        Space::Ink => 255 - c[0],
        Space::Rgb => ((c[0] as u32 * 299 + c[1] as u32 * 587 + c[2] as u32 * 114) / 1000) as u8,
        Space::Cmyk => {
            let k = 255 - c[3] as u32;
            let ch = |v: u8| (255 - v as u32) * k / 255;
            ((ch(c[0]) * 299 + ch(c[1]) * 587 + ch(c[2]) * 114) / 1000) as u8
        }
        Space::Indexed { base, table } => {
            let n = base.comps();
            let i = c[0] as usize * n;
            table.get(i..i + n).map(|e| to_gray(base, e)).unwrap_or(255)
        }
    }
}

/// A stream's Flate/LZW stages unpacked, at most `cap` bytes (everything else is refused).
fn inflate_all(doc: &lopdf::Document, s: &lopdf::Stream, cap: usize) -> Result<Vec<u8>> {
    let mut data = s.content.clone();
    for (i, f) in names(doc, s.dict.get(b"Filter").ok()).iter().enumerate() {
        data = unpack(f, &data, parms(doc, &s.dict, i), cap)?;
    }
    Ok(data)
}

fn unpack(filter: &[u8], data: &[u8], p: Option<&lopdf::Dictionary>, cap: usize) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    match filter {
        b"FlateDecode" | b"Fl" => {
            let n = flate2::read::ZlibDecoder::new(data).take(cap as u64 + 1).read_to_end(&mut out);
            if n.is_err() && out.is_empty() {
                // Some writers leave out the zlib header.
                out.clear();
                let _ = flate2::read::DeflateDecoder::new(data.get(2..).unwrap_or_default()).take(cap as u64 + 1).read_to_end(&mut out);
            }
        }
        b"LZWDecode" | b"LZW" => {
            let early = pnum(p, b"EarlyChange", 1) != 0;
            let mut d = if early { weezl::decode::Decoder::with_tiff_size_switch(weezl::BitOrder::Msb, 8) } else { weezl::decode::Decoder::new(weezl::BitOrder::Msb, 8) };
            let mut buf = vec![0u8; 64 << 10];
            let mut input = data;
            loop {
                let r = d.decode_bytes(input, &mut buf);
                out.extend_from_slice(&buf[..r.consumed_out]);
                input = &input[r.consumed_in..];
                if out.len() > cap || r.status.is_err() || matches!(r.status, Ok(weezl::LzwStatus::Done)) || (r.consumed_in == 0 && r.consumed_out == 0) {
                    break;
                }
            }
        }
        b"RunLengthDecode" | b"RL" => {
            let mut i = 0;
            while i < data.len() && out.len() <= cap {
                let n = data[i] as usize;
                match n {
                    128 => break,
                    0..=127 => {
                        out.extend_from_slice(data.get(i + 1..(i + 2 + n).min(data.len())).unwrap_or_default());
                        i += n + 2;
                    }
                    _ => {
                        if let Some(&b) = data.get(i + 1) {
                            out.extend(std::iter::repeat_n(b, 257 - n));
                        }
                        i += 2;
                    }
                }
            }
        }
        _ => return Err(Error::msg("the page picture uses a compression that cannot be read (JPEG 2000 or JBIG2)")),
    }
    if out.len() > cap {
        return Err(Error::msg("the page picture is too large to read"));
    }
    predict(out, p)
}

/// Undoes PNG (10–15) and TIFF (2, 8-bit) predictors.
fn predict(data: Vec<u8>, p: Option<&lopdf::Dictionary>) -> Result<Vec<u8>> {
    let pred = pnum(p, b"Predictor", 1);
    if pred < 2 {
        return Ok(data);
    }
    let colors = pnum(p, b"Colors", 1).clamp(1, 32) as usize;
    let bpc = pnum(p, b"BitsPerComponent", 8).clamp(1, 16) as usize;
    let cols = pnum(p, b"Columns", 1).clamp(1, 1 << 20) as usize;
    let row = (cols * colors * bpc).div_ceil(8);
    let bpp = (colors * bpc).div_ceil(8).max(1);
    if pred == 2 {
        if bpc != 8 {
            return Err(Error::msg("the page picture cannot be read"));
        }
        let mut d = data;
        for r in d.chunks_mut(row) {
            for i in bpp..r.len() {
                r[i] = r[i].wrapping_add(r[i - bpp]);
            }
        }
        return Ok(d);
    }
    let mut out = Vec::with_capacity(data.len());
    let mut prev = vec![0u8; row];
    for chunk in data.chunks(row + 1) {
        if chunk.len() < 2 {
            break;
        }
        let (kind, src) = (chunk[0], &chunk[1..]);
        let mut cur = vec![0u8; row];
        for i in 0..src.len() {
            let a = if i >= bpp { cur[i - bpp] } else { 0 } as i16;
            let b = prev[i] as i16;
            let c = if i >= bpp { prev[i - bpp] } else { 0 } as i16;
            let x = src[i];
            cur[i] = match kind {
                1 => x.wrapping_add(a as u8),
                2 => x.wrapping_add(b as u8),
                3 => x.wrapping_add(((a + b) / 2) as u8),
                4 => {
                    let pp = a + b - c;
                    let (pa, pb, pc) = ((pp - a).abs(), (pp - b).abs(), (pp - c).abs());
                    x.wrapping_add(if pa <= pb && pa <= pc { a } else if pb <= pc { b } else { c } as u8)
                }
                _ => x,
            };
        }
        out.extend_from_slice(&cur);
        prev = cur;
    }
    Ok(out)
}

/// One embedded picture as greyscale.
fn decode_pdf_image(doc: &lopdf::Document, s: &lopdf::Stream) -> Result<GrayImage> {
    let d = &s.dict;
    let (w, h) = (num(doc, d, b"Width").unwrap_or(0), num(doc, d, b"Height").unwrap_or(0));
    check_size(w, h)?;
    let (w32, h32) = (w as u32, h as u32);
    let mask = d.get(b"ImageMask").and_then(|o| o.as_bool()).unwrap_or(false);
    let invert = d
        .get(b"Decode")
        .ok()
        .and_then(|o| doc.dereference(o).ok())
        .and_then(|(_, o)| o.as_array().ok().cloned())
        .and_then(|a| Some(a.first()?.as_float().ok()? > a.get(1)?.as_float().ok()?))
        .unwrap_or(false);
    let filters = names(doc, d.get(b"Filter").ok());
    let last = filters.last().cloned().unwrap_or_default();
    // The stages before a JPEG/fax stage (usually none) are unpacked first.
    let image_stage = matches!(last.as_slice(), b"DCTDecode" | b"DCT" | b"CCITTFaxDecode" | b"CCF" | b"JPXDecode" | b"JBIG2Decode");
    let pre = if image_stage { filters.len() - 1 } else { filters.len() };
    let cap = (w * h * 4 + 4096) as usize;
    let mut data = s.content.clone();
    for (i, f) in filters.iter().take(pre).enumerate() {
        data = unpack(f, &data, parms(doc, d, i), cap.max(data.len() * 4))?;
    }
    let flip = |g: GrayImage| if invert { GrayImage::from_fn(g.width(), g.height(), |x, y| Luma([255 - g.get_pixel(x, y)[0]])) } else { g };
    match last.as_slice() {
        b"DCTDecode" | b"DCT" => {
            let mut r = image::ImageReader::with_format(std::io::Cursor::new(&data), image::ImageFormat::Jpeg);
            let (jw, jh) = r.into_dimensions().map_err(|_| Error::msg("damaged page picture"))?;
            check_size(jw as u64, jh as u64)?;
            r = image::ImageReader::with_format(std::io::Cursor::new(&data), image::ImageFormat::Jpeg);
            let mut limits = image::Limits::default();
            limits.max_alloc = Some(MAX_PIXELS * 4 + (64 << 20));
            r.limits(limits);
            let img = r.decode().map_err(|_| Error::msg("damaged page picture"))?;
            Ok(flip(img.to_luma8()))
        }
        b"CCITTFaxDecode" | b"CCF" => {
            let p = parms(doc, d, filters.len() - 1);
            let k = pnum(p, b"K", 0);
            let cols = pnum(p, b"Columns", 1728).clamp(1, 65_000) as u16;
            let rows = pnum(p, b"Rows", h as i64).clamp(0, 65_000) as u16;
            let black_is_1 = p.and_then(|p| p.get(b"BlackIs1").ok()).and_then(|o| o.as_bool().ok()).unwrap_or(false);
            check_size(cols as u64, rows.max(1) as u64)?;
            let mut px: Vec<u8> = Vec::with_capacity(cols as usize * rows as usize);
            let mut lines = 0u32;
            let mut line = |t: &[u16]| {
                if (lines < rows as u32 || rows == 0) && (px.len() + cols as usize) as u64 <= MAX_PIXELS {
                    px.extend(fax::decoder::pels(t, cols).map(|c| if c == fax::Color::Black { 0u8 } else { 255u8 }));
                    lines += 1;
                }
            };
            let ok = if k < 0 {
                fax::decoder::decode_g4(data.iter().copied(), cols, (rows > 0).then_some(rows), &mut line)
            } else if k == 0 {
                fax::decoder::decode_g3(data.iter().copied(), &mut line)
            } else {
                return Err(Error::msg("the page picture uses a fax compression that cannot be read"));
            };
            if lines == 0 || (ok.is_none() && lines < 8) {
                return Err(Error::msg("damaged page picture"));
            }
            let g = GrayImage::from_raw(cols as u32, lines, px).ok_or_else(|| Error::msg("damaged page picture"))?;
            // Semantic black ends up black unless exactly one of BlackIs1 and /Decode [1 0] swaps it (the same
            // holds for an image mask, which paints where its sample is 0, or 1 with /Decode [1 0]).
            Ok(if black_is_1 != invert { GrayImage::from_fn(g.width(), g.height(), |x, y| Luma([255 - g.get_pixel(x, y)[0]])) } else { g })
        }
        b"JPXDecode" | b"JBIG2Decode" => Err(Error::msg("the page picture uses a compression that cannot be read (JPEG 2000 or JBIG2)")),
        _ => {
            // Raw samples.
            let (sp, bpc) = if mask { (Space::Gray, 1) } else { (space(doc, d.get(b"ColorSpace").ok(), 0)?, num(doc, d, b"BitsPerComponent").unwrap_or(8) as usize) };
            if !matches!(bpc, 1 | 2 | 4 | 8 | 16) {
                return Err(Error::msg("damaged page picture"));
            }
            let n = sp.comps();
            let row = (w as usize * n * bpc).div_ceil(8);
            if data.len() < row * h as usize {
                return Err(Error::msg("damaged page picture"));
            }
            let max = (1u32 << bpc.min(8)) - 1;
            let indexed = matches!(sp, Space::Indexed { .. });
            let mut c = vec![0u8; n];
            let g = GrayImage::from_fn(w32, h32, |x, y| {
                let r = &data[y as usize * row..];
                for (j, cj) in c.iter_mut().enumerate() {
                    let i = x as usize * n + j;
                    let v: u32 = match bpc {
                        8 => r[i] as u32,
                        16 => r[i * 2] as u32,
                        b => {
                            let bit = i * b;
                            ((r[bit / 8] >> (8 - b - bit % 8)) as u32) & max
                        }
                    };
                    // Palette indexes stay indexes; other samples are scaled to 0–255.
                    *cj = if indexed { v as u8 } else if bpc >= 8 { v as u8 } else { (v * 255 / max) as u8 };
                }
                let v = to_gray(&sp, &c);
                // A mask paints (black) where its sample is 0, or 1 with Decode [1 0].
                Luma([if invert && !indexed { 255 - v } else { v }])
            });
            Ok(g)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huge_header_refused_before_decoding() {
        // A PNG header that claims 100k × 100k pixels.
        assert!(check_size(100_000, 100_000).is_err());
        let mut png = Vec::new();
        let img = image::RgbImage::new(4, 4);
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        // IHDR width/height live at bytes 16..24.
        png[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        png[20..24].copy_from_slice(&100_000u32.to_be_bytes());
        assert!(decode_gray(&png).is_err());
    }

    #[test]
    fn transparent_picture_lands_on_white_and_small_is_enlarged() {
        let img = image::RgbaImage::from_pixel(10, 5, image::Rgba([0, 0, 0, 0]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let g = decode_gray(&png).unwrap();
        assert_eq!((g.width(), g.height()), (20, 10));
        assert!(g.as_raw().iter().all(|&v| v == 255));
    }

    #[test]
    fn png_predictor_up() {
        // Two rows of 3 bytes; row 2 uses "up" (2).
        let raw = vec![0, 10, 20, 30, 2, 1, 1, 1];
        let mut p = lopdf::Dictionary::new();
        p.set("Predictor", 12);
        p.set("Columns", 3);
        assert_eq!(predict(raw, Some(&p)).unwrap(), vec![10, 20, 30, 11, 21, 31]);
    }

    /// A one-page PDF holding one raw greyscale picture (Flate) on a page turned 90°.
    #[test]
    fn scanned_page_picture_read_and_turned() {
        use lopdf::{Dictionary, Object, Stream};
        let (w, h) = (40u32, 20u32);
        let mut px = vec![255u8; (w * h) as usize];
        px[0] = 0; // top-left black
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut z, &px).unwrap();
        let mut doc = lopdf::Document::with_version("1.5");
        let mut img = Dictionary::new();
        img.set("Type", Object::Name(b"XObject".to_vec()));
        img.set("Subtype", Object::Name(b"Image".to_vec()));
        img.set("Width", w as i64);
        img.set("Height", h as i64);
        img.set("ColorSpace", Object::Name(b"DeviceGray".to_vec()));
        img.set("BitsPerComponent", 8);
        img.set("Filter", Object::Name(b"FlateDecode".to_vec()));
        let img_id = doc.add_object(Stream::new(img, z.finish().unwrap()));
        let mut xo = Dictionary::new();
        xo.set("Im0", Object::Reference(img_id));
        let mut res = Dictionary::new();
        res.set("XObject", Object::Dictionary(xo));
        let pages_id = doc.new_object_id();
        let content = doc.add_object(Stream::new(Dictionary::new(), b"q 40 0 0 20 0 0 cm /Im0 Do Q".to_vec()));
        let mut page = Dictionary::new();
        page.set("Type", Object::Name(b"Page".to_vec()));
        page.set("Parent", Object::Reference(pages_id));
        page.set("Resources", Object::Dictionary(res));
        page.set("Contents", Object::Reference(content));
        page.set("MediaBox", Object::Array(vec![0.into(), 0.into(), 40.into(), 20.into()]));
        let page_id = doc.add_object(page);
        let mut pages = Dictionary::new();
        pages.set("Type", Object::Name(b"Pages".to_vec()));
        pages.set("Count", 1);
        pages.set("Kids", Object::Array(vec![Object::Reference(page_id)]));
        pages.set("Rotate", 90);
        doc.objects.insert(pages_id, Object::Dictionary(pages));
        let mut cat = Dictionary::new();
        cat.set("Type", Object::Name(b"Catalog".to_vec()));
        cat.set("Pages", Object::Reference(pages_id));
        let cat_id = doc.add_object(cat);
        doc.trailer.set("Root", Object::Reference(cat_id));
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let g = ScannedPdf::open(&bytes).unwrap().page(1).unwrap();
        // Turned 90° clockwise: 20 wide, 40 high, and the black corner is now top-right.
        assert_eq!((g.width(), g.height()), (20, 40));
        assert_eq!(g.get_pixel(19, 0)[0], 0);
        assert_eq!(g.get_pixel(0, 0)[0], 255);
        assert!(ScannedPdf::open(&bytes).unwrap().page(2).is_err());
    }
}
