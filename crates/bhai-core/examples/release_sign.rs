//! Release signing for BHAI's updater (run on the publisher's Mac only).
//!
//!   cargo run -p bhai-core --example release_sign -- keygen <secret-key-file>
//!       Makes a new Ed25519 key (32 random bytes, file 0600, never overwrites) and prints the public
//!       key as a Rust array for crates/bhai-core/src/update_key.in.
//!   cargo run -p bhai-core --example release_sign -- sign <secret-key-file> <installer>...
//!       Writes <installer>.sig (base64) for each file, then checks it with the app's own verifier.
use base64::Engine;
use sha2::Digest;
use std::io::{Read, Write};

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.first().map(String::as_str) {
        Some("keygen") if a.len() == 2 => keygen(&a[1]),
        Some("sign") if a.len() >= 3 => a[2..].iter().for_each(|f| sign(&a[1], f)),
        _ => {
            eprintln!("usage: release_sign keygen <key> | sign <key> <file>...");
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

fn sign(key_path: &str, file: &str) {
    let seed: [u8; 32] = std::fs::read(key_path).expect("read key").try_into().expect("key must be 32 bytes");
    let key = ed25519_dalek::SigningKey::from_bytes(&seed);
    assert_eq!(key.verifying_key().to_bytes(), bhai_core::update::SIGNING_KEY, "this key does not match the public key built into BHAI");
    let bytes = std::fs::read(file).expect("read installer");
    let digest: [u8; 32] = sha2::Sha256::digest(&bytes).into();
    let name = std::path::Path::new(file).file_name().unwrap().to_str().unwrap();
    use ed25519_dalek::Signer;
    let sig = key.sign(&bhai_core::update::signed_message(name, &digest));
    let b64 = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
    std::fs::write(format!("{file}.sig"), format!("{b64}\n")).expect("write sig");
    assert!(bhai_core::update::signature_ok(name, &digest, &b64), "verification failed");
    println!("signed {name}");
}
