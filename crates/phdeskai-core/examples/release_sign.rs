//! Release signing for PhDeskAI's updater (used by the release workflow, or locally with the key).
//!
//!   cargo run -p phdeskai-core --example release_sign -- keygen <secret-key-file>
//!       Makes a new Ed25519 key (32 random bytes, file 0600, never overwrites) and prints the public
//!       key as a Rust array for crates/phdeskai-core/src/update_key.in.
//!   cargo run -p phdeskai-core --example release_sign -- sign <secret-key-file> <installer>...
//!       Writes <installer>.sig (base64) for each file, then checks it with the app's own verifier.
//!   cargo run -p phdeskai-core --example release_sign -- verify <installer>...
//!       Checks each <installer>.sig against the installer's bytes NOW, with the app's own verifier and the
//!       public key built into PhDeskAI (no secret key needed). Exits 1 on the first mismatch.
//!   cargo run -p phdeskai-core --example release_sign -- sign-sums <secret-key-file> <SHA256SUMS> <out-dir>
//!       Signs straight from a SHA256SUMS file ("<64 hex>  <name>" lines) without the installers: a
//!       signature covers only the name and the SHA-256, so the files need not be downloaded. Writes
//!       <out-dir>/<name>.sig for each line. The caller must have checked the sums against the published
//!       files (the release workflow checks them with sha256sum -c first).
//!   cargo run -p phdeskai-core --example release_sign -- verify-sums <SHA256SUMS> <dir>
//!       Checks <dir>/<name>.sig for every line with the app's own verifier.
use base64::Engine;
use sha2::Digest;
use std::io::{Read, Write};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("keygen") if a.len() == 2 => keygen(&a[1]),
        Some("sign") if a.len() >= 3 => a[2..].iter().for_each(|f| sign(&a[1], f)),
        Some("verify") if a.len() >= 2 => a[1..].iter().for_each(|f| verify(f)),
        Some("sign-sums") if a.len() == 4 => sign_sums(&a[1], &a[2], &a[3]),
        Some("verify-sums") if a.len() == 3 => verify_sums(&a[1], &a[2]),
        _ => {
            eprintln!("usage: release_sign keygen <key> | sign <key> <file>... | verify <file>...");
            std::process::exit(2);
        }
    }
}

fn keygen(path: &str) {
    use std::os::unix::fs::OpenOptionsExt;
    let mut seed = [0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut seed)).expect("random");
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path).expect("key file exists already; refusing to overwrite");
    f.write_all(&seed).expect("write key");
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    let pubk = key.verifying_key().to_bytes();
    println!("{:?}", pubk);
}

fn verify(file: &str) {
    let bytes = std::fs::read(file).expect("read installer");
    let digest: [u8; 32] = sha2::Sha256::digest(&bytes).into();
    let name = std::path::Path::new(file).file_name().unwrap().to_str().unwrap();
    let sig = std::fs::read_to_string(format!("{file}.sig")).unwrap_or_default();
    if !phdeskai_core::update::signature_ok(name, &digest, sig.trim()) {
        eprintln!("{name}.sig does not match {name}");
        std::process::exit(1);
    }
    println!("verified {name}");
}

/// (name, sha256) per line of a SHA256SUMS file. Refuses anything odd: a wrong line shape, a name with a
/// path in it, a name twice.
fn read_sums(path: &str) -> Vec<(String, [u8; 32])> {
    let text = std::fs::read_to_string(path).expect("read SHA256SUMS");
    let mut out: Vec<(String, [u8; 32])> = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (hex, name) = line.split_once("  ").unwrap_or_else(|| panic!("bad SHA256SUMS line: {line}"));
        let name = name.strip_prefix('*').unwrap_or(name);
        assert!(hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()), "bad checksum in: {line}");
        assert!(!name.is_empty() && !name.contains(['/', '\\']) && name != "." && name != "..", "bad file name in: {line}");
        assert!(!out.iter().any(|(n, _)| n == name), "{name} listed twice");
        let mut d = [0u8; 32];
        for (i, b) in d.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).unwrap();
        }
        out.push((name.to_string(), d));
    }
    assert!(!out.is_empty(), "SHA256SUMS is empty");
    out
}

fn sign_sums(key_path: &str, sums: &str, dir: &str) {
    let seed: [u8; 32] = std::fs::read(key_path).expect("read key").try_into().expect("key must be 32 bytes");
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    assert_eq!(key.verifying_key().to_bytes(), phdeskai_core::update::SIGNING_KEY, "this key does not match the public key built into PhDeskAI");
    use ed25519_dalek::Signer;
    for (name, digest) in read_sums(sums) {
        let sig = key.sign(&phdeskai_core::update::signed_message(&name, &digest));
        let b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
        assert!(phdeskai_core::update::signature_ok(&name, &digest, &b64), "verification failed");
        std::fs::write(std::path::Path::new(dir).join(format!("{name}.sig")), format!("{b64}\n")).expect("write sig");
        println!("signed {name}");
    }
}

fn verify_sums(sums: &str, dir: &str) {
    for (name, digest) in read_sums(sums) {
        let sig = std::fs::read_to_string(std::path::Path::new(dir).join(format!("{name}.sig"))).unwrap_or_default();
        if !phdeskai_core::update::signature_ok(&name, &digest, sig.trim()) {
            eprintln!("{name}.sig does not match the SHA256SUMS entry");
            std::process::exit(1);
        }
        println!("verified {name}");
    }
}

fn sign(key_path: &str, file: &str) {
    let seed: [u8; 32] = std::fs::read(key_path).expect("read key").try_into().expect("key must be 32 bytes");
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    assert_eq!(key.verifying_key().to_bytes(), phdeskai_core::update::SIGNING_KEY, "this key does not match the public key built into PhDeskAI");
    let bytes = std::fs::read(file).expect("read installer");
    let digest: [u8; 32] = sha2::Sha256::digest(&bytes).into();
    let name = std::path::Path::new(file).file_name().unwrap().to_str().unwrap();
    use ed25519_dalek::Signer;
    let sig = key.sign(&phdeskai_core::update::signed_message(name, &digest));
    let b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
    std::fs::write(format!("{file}.sig"), format!("{b64}\n")).expect("write sig");
    assert!(phdeskai_core::update::signature_ok(name, &digest, &b64), "verification failed");
    println!("signed {name}");
}
