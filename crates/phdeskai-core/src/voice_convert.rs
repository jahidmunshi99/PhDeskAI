//! Turns a Hugging Face Whisper model (config.json + vocab.json + model.safetensors) into whisper.cpp's ggml file,
//! on the user's own Mac. A line-for-line port of whisper.cpp's `models/convert-h5-to-ggml.py`, without Python:
//! the same header, the same filter table, the same vocabulary bytes, the same tensor names and types.

use crate::{Error, Result};
use std::collections::BTreeMap;
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// OpenAI Whisper's 80-band mel filter table (`whisper/assets/mel_filters.npz`, key `mel_80`, MIT licence,
/// Copyright (c) 2022 OpenAI), stored as 80 × 201 little-endian f32.
const MEL_80: &[u8] = include_bytes!("mel_filters_80.bin");

/// Hugging Face names → whisper.cpp names (`conv_map` in the Python script).
fn conv_map(k: &str) -> Option<&'static str> {
    Some(match k {
        "self_attn.k_proj" => "attn.key",
        "self_attn.q_proj" => "attn.query",
        "self_attn.v_proj" => "attn.value",
        "self_attn.out_proj" => "attn.out",
        "self_attn_layer_norm" => "attn_ln",
        "encoder_attn.q_proj" => "cross_attn.query",
        "encoder_attn.v_proj" => "cross_attn.value",
        "encoder_attn.out_proj" => "cross_attn.out",
        "encoder_attn_layer_norm" => "cross_attn_ln",
        "fc1" => "mlp.0",
        "fc2" => "mlp.2",
        "final_layer_norm" => "mlp_ln",
        "encoder.layer_norm.bias" => "encoder.ln_post.bias",
        "encoder.layer_norm.weight" => "encoder.ln_post.weight",
        "encoder.embed_positions.weight" => "encoder.positional_embedding",
        "decoder.layer_norm.bias" => "decoder.ln.bias",
        "decoder.layer_norm.weight" => "decoder.ln.weight",
        "decoder.embed_positions.weight" => "decoder.positional_embedding",
        "decoder.embed_tokens.weight" => "decoder.token_embedding.weight",
        "proj_out.weight" => "decoder.proj.weight",
        _ => return None,
    })
}

/// `model.encoder.layers.3.self_attn.k_proj.weight` → `encoder.blocks.3.attn.key.weight`.
pub fn ggml_name(hf: &str) -> Result<String> {
    let parts: Vec<&str> = hf.split('.').collect();
    if parts.len() < 3 {
        return Err(Error::msg(format!("unexpected tensor name {hf}")));
    }
    let nn = &parts[1..];
    if nn[1] == "layers" {
        if nn.len() < 5 {
            return Err(Error::msg(format!("unexpected tensor name {hf}")));
        }
        let mid = nn[3..nn.len() - 1].join(".");
        let mapped = if mid == "encoder_attn.k_proj" {
            if nn[0] == "encoder" { "attn.key" } else { "cross_attn.key" }
        } else {
            conv_map(&mid).ok_or_else(|| Error::msg(format!("unknown tensor {hf}")))?
        };
        Ok(format!("{}.blocks.{}.{}.{}", nn[0], nn[2], mapped, nn[nn.len() - 1]))
    } else {
        let name = nn.join(".");
        Ok(conv_map(&name).map(str::to_string).unwrap_or(name))
    }
}

/// GPT-2's byte ↔ printable-character table, reversed: the vocabulary stores bytes as these characters.
fn byte_decoder() -> std::collections::HashMap<char, u8> {
    let mut bs: Vec<u32> = (u32::from('!')..=u32::from('~')).chain(0xA1..=0xAC).chain(0xAE..=0xFF).collect();
    let mut cs = bs.clone();
    let mut n = 0;
    for b in 0..256u32 {
        if !bs.contains(&b) {
            bs.push(b);
            cs.push(256 + n);
            n += 1;
        }
    }
    bs.iter().zip(cs).map(|(&b, c)| (char::from_u32(c).unwrap(), b as u8)).collect()
}

/// f32 → IEEE half, round to nearest even (what numpy's `astype(np.float16)` does).
pub fn f16_bits(f: f32) -> u16 {
    let x = f.to_bits();
    let sign = ((x >> 16) & 0x8000) as u16;
    let exp = ((x >> 23) & 0xff) as i32;
    let man = x & 0x7f_ffff;
    if exp == 0xff {
        return sign | 0x7c00 | if man != 0 { 0x200 } else { 0 };
    }
    let e = exp - 127 + 15;
    if e >= 0x1f {
        return sign | 0x7c00;
    }
    if e <= 0 {
        if e < -10 {
            return sign;
        }
        let m = man | 0x80_0000;
        let shift = (14 - e) as u32;
        let half = m >> shift;
        let rem = m & ((1 << shift) - 1);
        let mid = 1 << (shift - 1);
        let r = if rem > mid || (rem == mid && half & 1 == 1) { half + 1 } else { half };
        return sign | r as u16;
    }
    let half = ((e as u32) << 10) | (man >> 13);
    let rem = man & 0x1fff;
    let r = if rem > 0x1000 || (rem == 0x1000 && half & 1 == 1) { half + 1 } else { half };
    sign | r as u16 // a carry into the exponent is right: it rounds up to the next power of two (or infinity)
}

/// IEEE half → f32 (exact).
pub fn f16_to_f32(h: u16) -> f32 {
    let sign = ((h as u32) & 0x8000) << 16;
    let exp = ((h >> 10) & 0x1f) as u32;
    let man = (h & 0x3ff) as u32;
    let bits = match exp {
        0 if man == 0 => sign,
        0 => {
            // subnormal: normalise
            let mut e = 127 - 15 + 1;
            let mut m = man;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | (e << 23) | ((m & 0x3ff) << 13)
        }
        0x1f => sign | 0x7f80_0000 | (man << 13),
        _ => sign | ((exp + 127 - 15) << 23) | (man << 13),
    };
    f32::from_bits(bits)
}

#[derive(serde::Deserialize)]
struct Entry {
    dtype: String,
    shape: Vec<usize>,
    data_offsets: [u64; 2],
}

fn int(cfg: &serde_json::Value, k: &str) -> Result<i32> {
    cfg.get(k).and_then(|v| v.as_i64()).and_then(|v| i32::try_from(v).ok()).ok_or_else(|| Error::msg(format!("config.json has no {k}")))
}

/// Writes the ggml file. `progress(done, total)` counts tensor bytes read. Only 80-band, f32 safetensors models.
pub fn convert(dir: &Path, out: &Path, cancel: &dyn Fn() -> bool, progress: &mut dyn FnMut(u64, u64)) -> Result<()> {
    let cfg: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.join("config.json"))?)?;
    let n_mels = int(&cfg, "num_mel_bins")?;
    if n_mels != 80 {
        return Err(Error::msg("only 80-band Whisper models can be converted"));
    }
    let max_length = cfg.get("max_length").and_then(|v| v.as_i64()).map(|v| v as i32).unwrap_or(int(&cfg, "max_target_positions").unwrap_or(448));
    let vocab: BTreeMap<String, i64> = serde_json::from_slice(&std::fs::read(dir.join("vocab.json"))?)?;

    let mut st = std::fs::File::open(dir.join("model.safetensors"))?;
    let mut len8 = [0u8; 8];
    st.read_exact(&mut len8)?;
    let hlen = u64::from_le_bytes(len8);
    if hlen > 16 << 20 {
        return Err(Error::msg("model.safetensors header is too large"));
    }
    let mut hbuf = vec![0u8; hlen as usize];
    st.read_exact(&mut hbuf)?;
    let header: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&hbuf)?;
    let file_len = st.metadata()?.len();
    let base = 8 + hlen;
    let mut tensors: Vec<(String, Entry)> = Vec::new();
    for (k, v) in header {
        if k == "__metadata__" {
            continue;
        }
        let e: Entry = serde_json::from_value(v)?;
        if e.dtype != "F32" {
            return Err(Error::msg(format!("{k} is {}, expected F32", e.dtype)));
        }
        let count = e.shape.iter().try_fold(1u64, |a, &d| a.checked_mul(d as u64)).and_then(|c| c.checked_mul(4));
        let fits = e.data_offsets[1].checked_add(base).is_some_and(|end| end <= file_len);
        // One tensor of this model is at most ~210 MB; 1 GB leaves room and stops a crafted header early.
        if e.data_offsets[1] < e.data_offsets[0] || count != Some(e.data_offsets[1] - e.data_offsets[0]) || !fits || e.data_offsets[1] - e.data_offsets[0] > 1 << 30 {
            return Err(Error::msg(format!("{k}: damaged size or offset")));
        }
        tensors.push((k, e));
    }
    // The file's own order, so reading never jumps back and forth.
    tensors.sort_by_key(|(_, e)| e.data_offsets[0]);
    let total: u64 = tensors.iter().map(|(_, e)| e.data_offsets[1] - e.data_offsets[0]).sum();

    let tmp = out.with_extension("part");
    if std::fs::symlink_metadata(&tmp).is_ok() {
        std::fs::remove_file(&tmp)?;
    }
    let mut w = BufWriter::with_capacity(1 << 20, std::fs::OpenOptions::new().write(true).create_new(true).open(&tmp)?);
    let put = |w: &mut BufWriter<std::fs::File>, v: i32| w.write_all(&v.to_le_bytes());
    put(&mut w, 0x6767_6d6c)?;
    put(&mut w, int(&cfg, "vocab_size")?)?;
    put(&mut w, int(&cfg, "max_source_positions")?)?;
    put(&mut w, int(&cfg, "d_model")?)?;
    put(&mut w, int(&cfg, "encoder_attention_heads")?)?;
    put(&mut w, int(&cfg, "encoder_layers")?)?;
    put(&mut w, max_length)?;
    put(&mut w, int(&cfg, "d_model")?)?;
    put(&mut w, int(&cfg, "decoder_attention_heads")?)?;
    put(&mut w, int(&cfg, "decoder_layers")?)?;
    put(&mut w, n_mels)?;
    put(&mut w, 1)?; // f16
    put(&mut w, 80)?;
    put(&mut w, 201)?;
    w.write_all(MEL_80)?;

    let dec = byte_decoder();
    let mut toks: Vec<(&String, &i64)> = vocab.iter().collect();
    toks.sort_by_key(|(_, id)| **id);
    put(&mut w, toks.len() as i32)?;
    for (t, _) in toks {
        let bytes: Vec<u8> = t.chars().map(|c| dec.get(&c).copied().ok_or_else(|| Error::msg("vocab.json has an unknown character"))).collect::<Result<_>>()?;
        put(&mut w, bytes.len() as i32)?;
        w.write_all(&bytes)?;
    }

    let mut done = 0u64;
    let mut buf = Vec::new();
    for (hf, e) in &tensors {
        if cancel() {
            drop(w);
            let _ = std::fs::remove_file(&tmp);
            return Err(Error::msg("stopped"));
        }
        let bytes = e.data_offsets[1] - e.data_offsets[0];
        done += bytes;
        if hf == "proj_out.weight" {
            continue;
        }
        let name = ggml_name(hf)?;
        // numpy's squeeze(): drop dimensions of size 1.
        let mut shape: Vec<usize> = e.shape.iter().copied().filter(|&d| d != 1).collect();
        if name == "encoder.conv1.bias" || name == "encoder.conv2.bias" {
            shape = vec![shape.iter().product(), 1];
        }
        let f32_kept = shape.len() < 2 || matches!(name.as_str(), "encoder.conv1.bias" | "encoder.conv2.bias" | "encoder.positional_embedding" | "decoder.positional_embedding");
        put(&mut w, shape.len() as i32)?;
        put(&mut w, name.len() as i32)?;
        put(&mut w, if f32_kept { 0 } else { 1 })?;
        for d in shape.iter().rev() {
            put(&mut w, *d as i32)?;
        }
        w.write_all(name.as_bytes())?;
        st.seek(SeekFrom::Start(base + e.data_offsets[0]))?;
        buf.resize(bytes as usize, 0);
        st.read_exact(&mut buf)?;
        if f32_kept {
            // The script casts every tensor to f16 first and widens the small ones back: same here, so the
            // file is byte-identical to its output (the one measured on real Bangla speech).
            let mut wide = Vec::with_capacity(buf.len());
            for c in buf.chunks_exact(4) {
                wide.extend_from_slice(&f16_to_f32(f16_bits(f32::from_le_bytes([c[0], c[1], c[2], c[3]]))).to_le_bytes());
            }
            w.write_all(&wide)?;
        } else {
            let mut half = Vec::with_capacity(buf.len() / 2);
            for c in buf.chunks_exact(4) {
                // The f32 → f16 step numpy takes, via its float16 cast.
                half.extend_from_slice(&f16_bits(f32::from_le_bytes([c[0], c[1], c[2], c[3]])).to_le_bytes());
            }
            w.write_all(&half)?;
        }
        progress(done, total);
    }
    w.flush()?;
    w.get_ref().sync_all()?;
    drop(w);
    std::fs::rename(&tmp, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_the_python_converter() {
        assert_eq!(ggml_name("model.encoder.layers.3.self_attn.k_proj.weight").unwrap(), "encoder.blocks.3.attn.key.weight");
        assert_eq!(ggml_name("model.decoder.layers.0.encoder_attn.k_proj.weight").unwrap(), "decoder.blocks.0.cross_attn.key.weight");
        assert_eq!(ggml_name("model.decoder.layers.11.fc2.bias").unwrap(), "decoder.blocks.11.mlp.2.bias");
        assert_eq!(ggml_name("model.encoder.layer_norm.weight").unwrap(), "encoder.ln_post.weight");
        assert_eq!(ggml_name("model.decoder.embed_tokens.weight").unwrap(), "decoder.token_embedding.weight");
        assert_eq!(ggml_name("model.encoder.conv1.weight").unwrap(), "encoder.conv1.weight");
    }

    #[test]
    fn half_rounding_matches_ieee() {
        for (f, h) in [(0.0f32, 0u16), (1.0, 0x3c00), (-2.0, 0xc000), (65504.0, 0x7bff), (70000.0, 0x7c00), (1e-8, 0), (0.333_333_34, 0x3555), (5.960_464_5e-8, 0x0001), (6.1e-5, 0x03ff)] {
            assert_eq!(f16_bits(f), h, "{f}");
        }
        // Exactly halfway between two halves: round to the even one.
        assert_eq!(f16_bits(1.0 + 1.0 / 2048.0), 0x3c00);
        assert_eq!(f16_bits(1.0 + 3.0 / 2048.0), 0x3c02);
        assert!(f16_bits(f32::NAN) & 0x7c00 == 0x7c00 && f16_bits(f32::NAN) & 0x3ff != 0);
        for h in [0u16, 0x0001, 0x03ff, 0x0400, 0x3c00, 0x3555, 0x7bff, 0x8001, 0xc000] {
            assert_eq!(f16_bits(f16_to_f32(h)), h, "{h:#x}");
        }
    }

    #[test]
    fn gpt2_byte_table_is_a_bijection() {
        let d = byte_decoder();
        assert_eq!(d.len(), 256);
        assert_eq!(d[&'Ġ'], b' ');
        assert_eq!(d[&'a'], b'a');
    }
}
