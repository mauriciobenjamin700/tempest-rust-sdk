//! Encryption at rest of the local object store: Python's
//! `storage/local_crypto.py`, byte for byte.
//!
//! An object is cut into blocks of [`LOCAL_ENCRYPTION_BLOCK_SIZE`] plaintext
//! bytes, and each block is sealed on its own with AES-256-GCM, so a write
//! streams to disk and a read (a whole download or one `Range`) decrypts only
//! the blocks it needs. This is the STREAM construction (Hoang,
//! Reyhanitabar, Rogaway and Vizár, CRYPTO 2015) with the nonce layout of
//! Tink's `AesGcmHkdfStreaming`:
//!
//! - **nonce** = a random 7-byte prefix per file, a 4-byte big-endian block
//!   counter and one byte that is `1` on the last block and `0` on every
//!   other, so reordering and truncation fail authentication;
//! - **associated data** = the whole header followed by `<bucket>/<key>`, so
//!   a file copied or renamed to another key does not decrypt there.
//!
//! ```text
//! magic (8) | version (1) | key id length (1) | key id | nonce prefix (7)
//! block 0 ciphertext | tag (16)
//! ...
//! last block ciphertext | tag (16)
//! ```
//!
//! A file written by either SDK is read by the other.

use std::io::{Read, Seek, SeekFrom};

use aes_gcm::aead::{Aead, Payload};
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use indexmap::IndexMap;

use super::error::StorageError;
use crate::python::repr_str;

/// First bytes of every encrypted object; a file without them is plaintext.
pub const LOCAL_ENCRYPTION_MAGIC: &[u8; 8] = b"TFSDKENC";

/// Version byte written after the magic; another value is refused.
pub const LOCAL_ENCRYPTION_FORMAT_VERSION: u8 = 1;

/// Plaintext bytes sealed per block (64 KiB). Part of the format: changing
/// it makes every stored object unreadable.
pub const LOCAL_ENCRYPTION_BLOCK_SIZE: usize = 64 * 1024;

/// Length of every key of the ring: AES-256.
pub const LOCAL_ENCRYPTION_KEY_BYTES: usize = 32;

/// Random bytes per file at the start of every block nonce.
pub const LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES: usize = 7;

/// GCM tag appended to every block.
pub const LOCAL_ENCRYPTION_TAG_BYTES: usize = 16;

/// Longest key id, in UTF-8 bytes: its length is stored in one byte.
pub const LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES: usize = 255;

/// Blocks a file can hold: the counter is four bytes.
const MAX_BLOCKS: u64 = 1 << 32;

/// Magic, version byte and key-id length byte.
const FIXED_HEADER_BYTES: usize = LOCAL_ENCRYPTION_MAGIC.len() + 2;

/// A block and its tag, as stored.
const SEALED_BLOCK_SIZE: usize = LOCAL_ENCRYPTION_BLOCK_SIZE + LOCAL_ENCRYPTION_TAG_BYTES;

/// [`SEALED_BLOCK_SIZE`] as a file offset.
const SEALED_BLOCK_BYTES: u64 = SEALED_BLOCK_SIZE as u64;

/// The nonce prefix of one file.
pub type NoncePrefix = [u8; LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES];

/// Validate a key ring: Python's `check_encryption_keys`.
///
/// # Errors
///
/// The Python `ValueError` message when a key id is empty or longer than
/// [`LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES`] UTF-8 bytes, or a key is not
/// [`LOCAL_ENCRYPTION_KEY_BYTES`] long. The message names the key id, never
/// the key.
pub fn check_encryption_keys(keys: &IndexMap<String, Vec<u8>>) -> Result<(), String> {
    for (key_id, key) in keys {
        if key_id.is_empty() || key_id.len() > LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES {
            return Err(format!(
                "encryption key ids must be 1 to {LOCAL_ENCRYPTION_MAX_KEY_ID_BYTES} UTF-8 bytes"
            ));
        }
        if key.len() != LOCAL_ENCRYPTION_KEY_BYTES {
            return Err(format!(
                "encryption key {} must be exactly {LOCAL_ENCRYPTION_KEY_BYTES} bytes",
                repr_str(key_id)
            ));
        }
    }
    Ok(())
}

/// The header of one encrypted object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncryptedHeader {
    /// Id of the key the blocks were sealed with.
    pub key_id: String,
    /// The file's random nonce prefix.
    pub nonce_prefix: NoncePrefix,
    /// The header exactly as stored, part of every block's associated data.
    pub raw: Vec<u8>,
}

impl EncryptedHeader {
    /// Serialize the header of a new object.
    ///
    /// `key_id` must already have passed [`check_encryption_keys`]: its
    /// length is stored in one byte.
    #[must_use]
    pub fn build(key_id: &str, nonce_prefix: NoncePrefix) -> Self {
        let mut raw: Vec<u8> = LOCAL_ENCRYPTION_MAGIC.to_vec();
        raw.push(LOCAL_ENCRYPTION_FORMAT_VERSION);
        raw.push(u8::try_from(key_id.len()).unwrap_or(u8::MAX));
        raw.extend_from_slice(key_id.as_bytes());
        raw.extend_from_slice(&nonce_prefix);
        Self {
            key_id: key_id.to_owned(),
            nonce_prefix,
            raw,
        }
    }

    /// Read the header at the start of an open file.
    ///
    /// Returns `Ok(None)` when the file does not start with
    /// [`LOCAL_ENCRYPTION_MAGIC`] (a plaintext object), with the reader back
    /// at its first byte; otherwise the reader is left just after the
    /// header.
    ///
    /// # Errors
    ///
    /// [`StorageError::Integrity`] `"format"` when the magic is there but
    /// the version is unknown, the key id is empty or not UTF-8, or the
    /// header is cut short; [`StorageError::Io`] when the read fails.
    pub fn read<R: Read + Seek>(reader: &mut R) -> Result<Option<Self>, StorageError> {
        let fixed: Vec<u8> = read_up_to(reader, FIXED_HEADER_BYTES)?;
        if !fixed.starts_with(LOCAL_ENCRYPTION_MAGIC) {
            reader.seek(SeekFrom::Start(0))?;
            return Ok(None);
        }
        if fixed.len() < FIXED_HEADER_BYTES {
            return Err(StorageError::integrity("format"));
        }
        let (version, id_length): (u8, usize) = (fixed[8], usize::from(fixed[9]));
        if version != LOCAL_ENCRYPTION_FORMAT_VERSION || id_length == 0 {
            return Err(StorageError::integrity("format"));
        }
        let rest: Vec<u8> = read_up_to(reader, id_length + LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES)?;
        if rest.len() != id_length + LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES {
            return Err(StorageError::integrity("format"));
        }
        let key_id: String = String::from_utf8(rest[..id_length].to_vec())
            .map_err(|_| StorageError::integrity("format"))?;
        let mut nonce_prefix: NoncePrefix = [0; LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES];
        nonce_prefix.copy_from_slice(&rest[id_length..]);
        let mut raw: Vec<u8> = fixed;
        raw.extend_from_slice(&rest);
        Ok(Some(Self {
            key_id,
            nonce_prefix,
            raw,
        }))
    }
}

/// Read up to `size` bytes, fewer only at the end of the file.
fn read_up_to<R: Read>(reader: &mut R, size: usize) -> Result<Vec<u8>, std::io::Error> {
    let mut buffer: Vec<u8> = Vec::with_capacity(size);
    reader.take(size as u64).read_to_end(&mut buffer)?;
    Ok(buffer)
}

/// Count the blocks of an encrypted body and the plaintext they hold:
/// Python's `block_layout`.
///
/// # Errors
///
/// [`StorageError::Integrity`] `"format"` when no writer of this format
/// produces a body of `ciphertext_bytes`: a file cut inside a tag, or with
/// no block at all.
pub fn block_layout(ciphertext_bytes: u64) -> Result<(u64, u64), StorageError> {
    let (tag, block): (u64, u64) = (
        LOCAL_ENCRYPTION_TAG_BYTES as u64,
        LOCAL_ENCRYPTION_BLOCK_SIZE as u64,
    );
    let (full, rest): (u64, u64) = (
        ciphertext_bytes / SEALED_BLOCK_BYTES,
        ciphertext_bytes % SEALED_BLOCK_BYTES,
    );
    if rest == 0 && full > 0 {
        return Ok((full, full * block));
    }
    if rest > tag || (rest == tag && full == 0) {
        return Ok((full + 1, full * block + rest - tag));
    }
    Err(StorageError::integrity("format"))
}

/// The 12-byte nonce of one block.
fn nonce(prefix: NoncePrefix, index: u64, last: bool) -> Result<[u8; 12], StorageError> {
    let counter: u32 = u32::try_from(index)
        .ok()
        .filter(|_| index < MAX_BLOCKS)
        .ok_or_else(|| {
            StorageError::Invalid("object too large for the encrypted format".to_owned())
        })?;
    let mut nonce: [u8; 12] = [0; 12];
    nonce[..LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES].copy_from_slice(&prefix);
    nonce[LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES..11].copy_from_slice(&counter.to_be_bytes());
    nonce[11] = u8::from(last);
    Ok(nonce)
}

/// The key ring of an encrypted local store: Python's `LocalObjectCipher`.
///
/// The first key (insertion order) seals new objects; any key opens the
/// objects sealed with it, by the id in their header. To rotate, put the
/// new key first and keep the old one until `reencrypt` rewrote everything.
#[derive(Clone)]
pub struct LocalObjectCipher {
    ciphers: IndexMap<String, Aes256Gcm>,
    write_key_id: String,
}

impl std::fmt::Debug for LocalObjectCipher {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("LocalObjectCipher")
            .field("key_ids", &self.ciphers.keys().collect::<Vec<&String>>())
            .field("write_key_id", &self.write_key_id)
            .finish()
    }
}

impl LocalObjectCipher {
    /// Validate the keys and build one AES-GCM instance per key.
    ///
    /// # Errors
    ///
    /// The Python `ValueError` message when `keys` is empty or a key fails
    /// [`check_encryption_keys`].
    pub fn new(keys: &IndexMap<String, Vec<u8>>) -> Result<Self, String> {
        check_encryption_keys(keys)?;
        let Some(write_key_id) = keys.keys().next().cloned() else {
            return Err("encryption_keys needs at least one key".to_owned());
        };
        let mut ciphers: IndexMap<String, Aes256Gcm> = IndexMap::new();
        for (key_id, key) in keys {
            let cipher: Aes256Gcm =
                Aes256Gcm::new_from_slice(key).map_err(|error| error.to_string())?;
            ciphers.insert(key_id.clone(), cipher);
        }
        Ok(Self {
            ciphers,
            write_key_id,
        })
    }

    /// Id of the key new objects are sealed with.
    #[must_use]
    pub fn write_key_id(&self) -> &str {
        &self.write_key_id
    }

    /// Whether objects sealed with `key_id` can be opened.
    #[must_use]
    pub fn has_key(&self, key_id: &str) -> bool {
        self.ciphers.contains_key(key_id)
    }

    /// Start sealing a new object with the write key and a fresh random
    /// nonce prefix. `object_name` is `<bucket>/<key>`.
    ///
    /// # Errors
    ///
    /// [`StorageError::Io`] when the operating system has no randomness.
    pub fn encryptor(&self, object_name: &str) -> Result<BlockEncryptor, StorageError> {
        let mut prefix: NoncePrefix = [0; LOCAL_ENCRYPTION_NONCE_PREFIX_BYTES];
        getrandom::fill(&mut prefix).map_err(|error| StorageError::Io(error.into()))?;
        self.encryptor_with_header(
            EncryptedHeader::build(&self.write_key_id, prefix),
            object_name,
        )
    }

    /// Seal a new object under a header built by the caller: Python's
    /// `BlockEncryptor(cipher, header, header.raw + object_name)`.
    ///
    /// A nonce prefix must never be reused with the same key; outside a
    /// reproducible test, use [`encryptor`](Self::encryptor).
    ///
    /// # Errors
    ///
    /// [`StorageError::Integrity`] `"unknown_key"` when the header's key id
    /// is not in the ring.
    pub fn encryptor_with_header(
        &self,
        header: EncryptedHeader,
        object_name: &str,
    ) -> Result<BlockEncryptor, StorageError> {
        let Some(cipher) = self.ciphers.get(&header.key_id).cloned() else {
            return Err(StorageError::integrity("unknown_key"));
        };
        let mut associated_data: Vec<u8> = header.raw.clone();
        associated_data.extend_from_slice(object_name.as_bytes());
        Ok(BlockEncryptor {
            header,
            cipher,
            associated_data,
            pending: Vec::new(),
            index: 0,
        })
    }

    /// Open the blocks of a stored object for reading.
    ///
    /// # Errors
    ///
    /// [`StorageError::Integrity`] `"unknown_key"` when the ring lacks the
    /// header's key id, `"format"` when `file_size` is not one this format
    /// produces.
    pub fn reader<R: Read + Seek>(
        &self,
        handle: R,
        header: EncryptedHeader,
        file_size: u64,
        object_name: &str,
    ) -> Result<EncryptedObjectReader<R>, StorageError> {
        let Some(cipher) = self.ciphers.get(&header.key_id) else {
            return Err(StorageError::integrity("unknown_key"));
        };
        let (block_count, plaintext_size): (u64, u64) =
            block_layout(file_size.saturating_sub(header.raw.len() as u64))?;
        let mut associated_data: Vec<u8> = header.raw.clone();
        associated_data.extend_from_slice(object_name.as_bytes());
        Ok(EncryptedObjectReader {
            handle,
            cipher: cipher.clone(),
            header,
            associated_data,
            block_count,
            plaintext_size,
        })
    }
}

/// Seal a plaintext stream block by block, holding back the last block:
/// Python's `BlockEncryptor`. A full block is only sealed once more data
/// arrives, because the last block is sealed differently.
#[derive(Clone)]
pub struct BlockEncryptor {
    header: EncryptedHeader,
    cipher: Aes256Gcm,
    associated_data: Vec<u8>,
    pending: Vec<u8>,
    index: u64,
}

impl std::fmt::Debug for BlockEncryptor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BlockEncryptor")
            .field("header", &self.header)
            .field("index", &self.index)
            .finish_non_exhaustive()
    }
}

impl BlockEncryptor {
    /// The header to write before the blocks.
    #[must_use]
    pub fn header(&self) -> &EncryptedHeader {
        &self.header
    }

    fn seal(&mut self, block: &[u8], last: bool) -> Result<Vec<u8>, StorageError> {
        let nonce: [u8; 12] = nonce(self.header.nonce_prefix, self.index, last)?;
        let sealed: Vec<u8> = self
            .cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: block,
                    aad: &self.associated_data,
                },
            )
            .map_err(|_| StorageError::Invalid("block too large to seal".to_owned()))?;
        self.index += 1;
        Ok(sealed)
    }

    /// Take more plaintext and return the blocks it completed (possibly
    /// none).
    ///
    /// # Errors
    ///
    /// [`StorageError::Invalid`] when the object passes the 2³² blocks the
    /// counter holds.
    pub fn update(&mut self, data: &[u8]) -> Result<Vec<u8>, StorageError> {
        self.pending.extend_from_slice(data);
        let mut out: Vec<u8> = Vec::new();
        while self.pending.len() > LOCAL_ENCRYPTION_BLOCK_SIZE {
            let block: Vec<u8> = self.pending.drain(..LOCAL_ENCRYPTION_BLOCK_SIZE).collect();
            out.extend_from_slice(&self.seal(&block, false)?);
        }
        Ok(out)
    }

    /// Seal what is left as the last block: the only block of an empty
    /// object, sealing zero bytes.
    ///
    /// # Errors
    ///
    /// As [`update`](Self::update).
    pub fn finalize(&mut self) -> Result<Vec<u8>, StorageError> {
        let block: Vec<u8> = std::mem::take(&mut self.pending);
        self.seal(&block, true)
    }
}

/// Decrypt any byte range of a stored object, one authenticated block at a
/// time: Python's `EncryptedObjectReader`.
pub struct EncryptedObjectReader<R> {
    handle: R,
    cipher: Aes256Gcm,
    header: EncryptedHeader,
    associated_data: Vec<u8>,
    block_count: u64,
    plaintext_size: u64,
}

impl<R> std::fmt::Debug for EncryptedObjectReader<R> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EncryptedObjectReader")
            .field("header", &self.header)
            .field("block_count", &self.block_count)
            .field("plaintext_size", &self.plaintext_size)
            .finish_non_exhaustive()
    }
}

impl<R: Read + Seek> EncryptedObjectReader<R> {
    /// Blocks in the file.
    #[must_use]
    pub fn block_count(&self) -> u64 {
        self.block_count
    }

    /// Bytes the object holds once decrypted.
    #[must_use]
    pub fn plaintext_size(&self) -> u64 {
        self.plaintext_size
    }

    /// Read and authenticate one block, which counts as the last one when
    /// it is the last in the file: a file cut at a block boundary fails here.
    ///
    /// # Errors
    ///
    /// [`StorageError::Integrity`] `"authentication"` when the tag does not
    /// verify, `"format"` when the block is cut short; [`StorageError::Io`]
    /// when the read fails.
    pub fn read_block(&mut self, index: u64) -> Result<Vec<u8>, StorageError> {
        self.handle.seek(SeekFrom::Start(
            self.header.raw.len() as u64 + index * SEALED_BLOCK_BYTES,
        ))?;
        let sealed: Vec<u8> = read_up_to(&mut self.handle, SEALED_BLOCK_SIZE)?;
        let last: bool = index + 1 == self.block_count;
        if sealed.len() < LOCAL_ENCRYPTION_TAG_BYTES
            || (!last && sealed.len() as u64 != SEALED_BLOCK_BYTES)
        {
            return Err(StorageError::integrity("format"));
        }
        let nonce: [u8; 12] = nonce(self.header.nonce_prefix, index, last)?;
        self.cipher
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &sealed,
                    aad: &self.associated_data,
                },
            )
            .map_err(|_| StorageError::integrity("authentication"))
    }

    /// The plaintext of `[offset, offset + length)`, block by block; `None`
    /// reads to the end, and a range past the end yields what exists.
    ///
    /// Only the blocks that overlap the range are read. An empty range still
    /// authenticates the last block, so an empty or tampered object is never
    /// served as "nothing".
    #[must_use]
    pub fn iter_range(self, offset: u64, length: Option<u64>) -> RangeBlocks<R> {
        let end: u64 = length
            .map_or(self.plaintext_size, |length| offset.saturating_add(length))
            .min(self.plaintext_size);
        let block: u64 = LOCAL_ENCRYPTION_BLOCK_SIZE as u64;
        let (next, last, check_only): (u64, u64, bool) = if offset >= end {
            let last_block: u64 = self.block_count.saturating_sub(1);
            (last_block, last_block, true)
        } else {
            (offset / block, (end - 1) / block, false)
        };
        RangeBlocks {
            reader: self,
            offset,
            end,
            next,
            last,
            check_only,
            done: false,
        }
    }
}

/// The blocks of a range, from [`EncryptedObjectReader::iter_range`]. Each
/// item is yielded only after its block authenticated.
#[derive(Debug)]
pub struct RangeBlocks<R> {
    reader: EncryptedObjectReader<R>,
    offset: u64,
    end: u64,
    next: u64,
    last: u64,
    check_only: bool,
    done: bool,
}

impl<R: Read + Seek> Iterator for RangeBlocks<R> {
    type Item = Result<Vec<u8>, StorageError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.next > self.last {
            return None;
        }
        let index: u64 = self.next;
        self.next += 1;
        let block: Vec<u8> = match self.reader.read_block(index) {
            Ok(block) => block,
            Err(error) => {
                self.done = true;
                return Some(Err(error));
            }
        };
        if self.check_only {
            self.done = true;
            return None;
        }
        let start: u64 = index * LOCAL_ENCRYPTION_BLOCK_SIZE as u64;
        let from: usize = usize::try_from(self.offset.saturating_sub(start)).unwrap_or(usize::MAX);
        let to: usize = usize::try_from(self.end - start)
            .unwrap_or(usize::MAX)
            .min(block.len());
        Some(Ok(block
            .get(from..to)
            .map(<[u8]>::to_vec)
            .unwrap_or_default()))
    }
}
