//! Shared helpers of the storage contract tests.

#![allow(dead_code)]

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use md5::Md5;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tempest_rust_sdk::storage::{BlockEncryptor, EncryptedHeader, LocalObjectCipher, NoncePrefix};

const FIXTURES: &str = include_str!("../fixtures/storage.json");

/// Modification time the recorder gave every stored file.
pub const MTIME: u64 = 1_767_323_045;

/// Instant every fixture link was signed at (2026-01-02T03:04:05Z).
pub const FIXTURES_NOW: DateTime<Utc> =
    DateTime::from_timestamp(1_767_323_045, 0).expect("instant");

static NEXT_SCRATCH: AtomicU64 = AtomicU64::new(0);

/// The recorded fixture document.
pub fn fixtures() -> Value {
    serde_json::from_str(FIXTURES).expect("valid JSON")
}

/// Lowercase hex of `data`.
pub fn hex(data: &[u8]) -> String {
    data.iter().fold(String::new(), |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

/// The bytes of a hex string.
pub fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
        .collect()
}

/// SHA-256 of `data`, in hex.
pub fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

/// MD5 of `data`, in hex.
pub fn md5_hex(data: &[u8]) -> String {
    hex(&Md5::digest(data))
}

/// The recorder's `pattern(size, seed)`: `(i * 31 + seed) % 251`.
pub fn pattern(size: usize, seed: usize) -> Vec<u8> {
    (0..size)
        .map(|index| u8::try_from((index * 31 + seed) % 251).expect("byte"))
        .collect()
}

/// The fixed nonce prefix of the recorded sealed files.
pub fn prefix(crypto: &Value) -> NoncePrefix {
    unhex(crypto["prefix"].as_str().expect("prefix"))
        .try_into()
        .expect("7 bytes")
}

/// The recorded key ring, write key first.
pub fn keys(crypto: &Value) -> IndexMap<String, Vec<u8>> {
    crypto["keys"]
        .as_object()
        .expect("keys")
        .iter()
        .map(|(id, key)| (id.clone(), unhex(key.as_str().expect("key"))))
        .collect()
}

/// The recorded key ring as a cipher.
pub fn cipher(crypto: &Value) -> LocalObjectCipher {
    LocalObjectCipher::new(&keys(crypto)).expect("ring")
}

/// Seal `data` under the write key with the recorded nonce prefix, feeding
/// the encryptor `chunk` bytes at a time.
pub fn seal(ring: &LocalObjectCipher, object_name: &str, data: &[u8], chunk: usize) -> Vec<u8> {
    let fixed: NoncePrefix = prefix(&fixtures()["crypto"]);
    let mut encryptor: BlockEncryptor = ring
        .encryptor_with_header(
            EncryptedHeader::build(ring.write_key_id(), fixed),
            object_name,
        )
        .expect("encryptor");
    let mut out: Vec<u8> = encryptor.header().raw.clone();
    for piece in data.chunks(chunk.max(1)) {
        out.extend_from_slice(&encryptor.update(piece).expect("update"));
    }
    out.extend_from_slice(&encryptor.finalize().expect("finalize"));
    out
}

/// Pin a stored file's modification time to [`MTIME`].
pub fn set_mtime(path: &Path) {
    let file: std::fs::File = std::fs::File::options()
        .write(true)
        .open(path)
        .expect("open");
    let instant: SystemTime = UNIX_EPOCH + Duration::from_secs(MTIME);
    file.set_modified(instant).expect("mtime");
}

/// A temporary directory removed on drop.
pub struct Scratch {
    path: PathBuf,
}

impl Scratch {
    /// A fresh, empty directory named after `label`.
    pub fn new(label: &str) -> Self {
        let path: PathBuf = std::env::temp_dir().join(format!(
            "trs-storage-{label}-{}-{}",
            std::process::id(),
            NEXT_SCRATCH.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("scratch");
        Self { path }
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
