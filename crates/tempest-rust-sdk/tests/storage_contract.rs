//! Contract tests: the local object store and its encrypted format are the
//! Python ones.
//!
//! `tests/fixtures/storage.json` is recorded by
//! `scripts/python_storage_fixtures.py`: files sealed with a fixed nonce
//! prefix (the Rust encryptor must write the same bytes), the integrity
//! reason of every damaged file, and `LocalObjectStorageClient` calls on a
//! temporary directory. The HTTP routes are in `storage_http_contract.rs`.

#![cfg(feature = "storage")]

mod storage_support;

use std::io::Cursor;
use std::path::{Path, PathBuf};

use chrono::TimeDelta;
use indexmap::IndexMap;
use serde_json::{Value, json};
use storage_support::{
    FIXTURES_NOW, Scratch, cipher, fixtures, hex, md5_hex, pattern, prefix, seal, set_mtime,
    sha256_hex, unhex,
};
use tempest_rust_sdk::storage::{
    EncryptedHeader, LOCAL_ENCRYPTION_BLOCK_SIZE, LOCAL_ENCRYPTION_TAG_BYTES, LocalObjectCipher,
    LocalObjectStorageClient, LocalStorageOptions, PresignedGetOptions, PresignedPost,
    PresignedPostOptions, PresignedPutOptions, PutObjectOptions, StorageError, StreamOptions,
    block_layout,
};

fn open_range(
    ring: &LocalObjectCipher,
    data: &[u8],
    object_name: &str,
    offset: u64,
    length: Option<u64>,
) -> Value {
    let mut handle: Cursor<Vec<u8>> = Cursor::new(data.to_vec());
    let outcome: Result<Option<Vec<u8>>, StorageError> = (|| {
        let Some(header) = EncryptedHeader::read(&mut handle)? else {
            return Ok(None);
        };
        let mut plain: Vec<u8> = Vec::new();
        for block in ring
            .reader(handle, header, data.len() as u64, object_name)?
            .iter_range(offset, length)
        {
            plain.extend_from_slice(&block?);
        }
        Ok(Some(plain))
    })();
    match outcome {
        Ok(None) => json!({"plaintext": null}),
        Ok(Some(plain)) => json!({"sha256": sha256_hex(&plain), "size": plain.len()}),
        Err(StorageError::Integrity(exception)) => json!({"reason": exception.reason}),
        Err(other) => panic!("unexpected error: {other}"),
    }
}

fn tampered(data: &[u8], header_len: usize) -> Vec<(&'static str, Vec<u8>)> {
    let sealed: usize = LOCAL_ENCRYPTION_BLOCK_SIZE + LOCAL_ENCRYPTION_TAG_BYTES;
    let body: &[u8] = &data[header_len..];
    let blocks: Vec<&[u8]> = body.chunks(sealed).collect();
    let head: &[u8] = &data[..header_len];
    let flip = |index: usize, mask: u8| -> Vec<u8> {
        let mut copy: Vec<u8> = data.to_vec();
        copy[index] ^= mask;
        copy
    };
    let splice = |start: usize, end: usize, with: &[u8]| -> Vec<u8> {
        [&data[..start], with, &data[end..]].concat()
    };
    vec![
        ("flip_first_block", flip(header_len + 5, 1)),
        ("flip_first_tag", flip(header_len + sealed - 1, 0x80)),
        ("flip_nonce_prefix", flip(header_len - 1, 1)),
        (
            "swap_blocks",
            [head, blocks[1], blocks[0], blocks[2]].concat(),
        ),
        ("drop_last_block", [head, blocks[0], blocks[1]].concat()),
        ("cut_inside_tag", data[..data.len() - 3].to_vec()),
        ("cut_to_tag", data[..header_len + 2 * sealed + 10].to_vec()),
        ("header_only", head.to_vec()),
        ("bad_version", splice(8, 9, b"\x02")),
        ("zero_key_id", splice(9, 10, b"\x00")),
        ("short_header", data[..12].to_vec()),
        ("magic_only", data[..8].to_vec()),
        ("unknown_key", splice(10, 12, b"zz")),
        ("bad_utf8_key_id", splice(10, 12, b"\xff\xfe")),
    ]
}

#[test]
fn sealed_files_are_the_python_bytes() {
    let crypto: Value = fixtures()["crypto"].clone();
    let ring: LocalObjectCipher = cipher(&crypto);
    let mut failures: Vec<String> = Vec::new();
    for case in crypto["sealed"].as_array().expect("sealed") {
        let size: usize = usize::try_from(case["size"].as_u64().expect("size")).expect("usize");
        let chunk: usize = usize::try_from(case["chunk"].as_u64().expect("chunk")).expect("usize");
        let data: Vec<u8> = seal(
            &ring,
            case["object_name"].as_str().expect("name"),
            &pattern(size, 7),
            chunk,
        );
        let mut actual: Value = json!({
            "file_size": data.len(),
            "sha256": sha256_hex(&data),
            "md5": md5_hex(&data),
            "head": hex(&data[..data.len().min(48)]),
        });
        let mut wanted: Value = json!({
            "file_size": case["file_size"],
            "sha256": case["sha256"],
            "md5": case["md5"],
            "head": case["head"],
        });
        if let Some(file) = case.get("file") {
            actual["file"] = json!(hex(&data));
            wanted["file"] = file.clone();
        }
        if actual != wanted {
            failures.push(format!("size {size}: rust {actual} python {wanted}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn ranges_and_damaged_files_match_python() {
    let crypto: Value = fixtures()["crypto"].clone();
    let ring: LocalObjectCipher = cipher(&crypto);
    let last: &Value = crypto["sealed"]
        .as_array()
        .and_then(|cases| cases.last())
        .expect("largest");
    let size: usize = usize::try_from(last["size"].as_u64().expect("size")).expect("usize");
    let chunk: usize = usize::try_from(last["chunk"].as_u64().expect("chunk")).expect("usize");
    let largest: Vec<u8> = seal(&ring, "uploads/docs/report.bin", &pattern(size, 7), chunk);
    let mut failures: Vec<String> = Vec::new();
    for case in crypto["ranges"].as_array().expect("ranges") {
        let actual: Value = open_range(
            &ring,
            &largest,
            "uploads/docs/report.bin",
            case["offset"].as_u64().expect("offset"),
            case["length"].as_u64(),
        );
        let mut wanted: Value = case.clone();
        wanted.as_object_mut().expect("object").remove("offset");
        wanted.as_object_mut().expect("object").remove("length");
        if actual != wanted {
            failures.push(format!("range {case}: rust {actual}"));
        }
    }
    let header_len: usize =
        usize::try_from(crypto["header_len"].as_u64().expect("header_len")).expect("usize");
    let renamed: Vec<u8> = unhex(crypto["renamed_file"].as_str().expect("renamed"));
    let mut cases: Vec<(&str, Value)> = tampered(&largest, header_len)
        .into_iter()
        .map(|(name, data)| {
            (
                name,
                open_range(&ring, &data, "uploads/docs/report.bin", 0, None),
            )
        })
        .collect();
    cases.push((
        "renamed_object",
        open_range(&ring, &renamed, "uploads/b.txt", 0, None),
    ));
    cases.push((
        "plaintext",
        open_range(&ring, b"just text", "uploads/a.txt", 0, None),
    ));
    let old_ring: LocalObjectCipher = LocalObjectCipher::new(&IndexMap::from([(
        "k1".to_owned(),
        unhex(crypto["keys"]["k1"].as_str().expect("k1")),
    )]))
    .expect("ring");
    cases.push((
        "read_with_old_key_only",
        open_range(&old_ring, &renamed, "uploads/a.txt", 0, None),
    ));
    for ((name, actual), wanted) in cases
        .iter()
        .zip(crypto["tamper"].as_array().expect("tamper"))
    {
        let mut expected: Value = wanted.clone();
        assert_eq!(expected["case"], *name, "case order");
        expected.as_object_mut().expect("object").remove("case");
        if *actual != expected {
            failures.push(format!("{name}: rust {actual} python {expected}"));
        }
    }
    for case in crypto["layouts"].as_array().expect("layouts") {
        let actual: Value = match block_layout(case["ciphertext"].as_u64().expect("size")) {
            Ok((blocks, plaintext)) => {
                json!({"ciphertext": case["ciphertext"], "blocks": blocks, "plaintext": plaintext})
            }
            Err(StorageError::Integrity(exception)) => {
                json!({"ciphertext": case["ciphertext"], "reason": exception.reason})
            }
            Err(other) => panic!("{other}"),
        };
        if actual != *case {
            failures.push(format!("layout {case}: rust {actual}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn key_ring_errors_match_python() {
    for case in fixtures()["crypto"]["key_errors"]
        .as_array()
        .expect("key_errors")
    {
        let keys: IndexMap<String, Vec<u8>> = case["keys"]
            .as_object()
            .expect("keys")
            .iter()
            .map(|(id, size)| {
                let length: usize = usize::try_from(size.as_u64().expect("size")).expect("usize");
                (id.clone(), vec![0; length])
            })
            .collect();
        let actual: Value = match LocalObjectCipher::new(&keys) {
            Ok(_) => json!({"keys": case["keys"], "ok": true}),
            Err(message) => json!({"keys": case["keys"], "error": message}),
        };
        assert_eq!(actual, *case);
    }
}

fn outcome<T: Into<Value>>(result: Result<T, StorageError>) -> Value {
    match result {
        Ok(value) => json!({"ok": value.into()}),
        Err(error) => {
            let kind: &str = match &error {
                StorageError::Invalid(_) => "ValueError",
                StorageError::NotFound(_) => "LocalObjectNotFoundError",
                StorageError::Refused(_) => "StorageException",
                StorageError::Unavailable(_) => "StorageUnavailableException",
                StorageError::ObjectNotFound(_) => "StorageObjectNotFoundException",
                StorageError::Disabled(_) => "IntegrationDisabledException",
                StorageError::Integrity(_) => "StorageIntegrityException",
                StorageError::TooLarge(_) => "FileTooLargeException",
                StorageError::SubjectErasure(_) => "SubjectErasureError",
                StorageError::Io(_) => "OSError",
            };
            json!({"error": kind, "message": error.to_string()})
        }
    }
}

fn post_value(post: &PresignedPost) -> Value {
    json!({"url": post.url, "max_bytes": post.max_bytes, "fields": post.fields})
}

fn options_of(case: &Value) -> (String, String, LocalStorageOptions) {
    let options: &Value = &case["options"];
    let mut built: LocalStorageOptions = LocalStorageOptions::default();
    if let Some(prefix) = options["route_prefix"].as_str() {
        prefix.clone_into(&mut built.route_prefix);
    }
    if let Some(bytes) = options["max_upload_bytes"].as_u64() {
        built.max_upload_bytes = bytes;
    }
    if let Some(enabled) = options["enabled"].as_bool() {
        built.enabled = enabled;
    }
    if let Some(bucket) = options["default_bucket"].as_str() {
        bucket.clone_into(&mut built.default_bucket);
    }
    (
        options["public_url"]
            .as_str()
            .unwrap_or("https://api.example.com")
            .to_owned(),
        options["signing_secret"]
            .as_str()
            .unwrap_or("s3cret")
            .to_owned(),
        built,
    )
}

/// One recorded `put_object`: key, bytes, content type and metadata.
type Put = (
    &'static str,
    Vec<u8>,
    &'static str,
    Vec<(&'static str, &'static str)>,
);

fn tree(root: &Path) -> (Vec<String>, Vec<String>) {
    let (mut files, mut dirs): (Vec<String>, Vec<String>) = (Vec::new(), Vec::new());
    let mut pending: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).expect("read_dir") {
            let path: PathBuf = entry.expect("entry").path();
            let relative: String = path
                .strip_prefix(root)
                .expect("inside")
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                dirs.push(relative);
                pending.push(path);
            } else {
                files.push(relative);
            }
        }
    }
    files.sort();
    dirs.sort();
    (files, dirs)
}

#[tokio::test(flavor = "multi_thread")]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario, in the fixture's order"
)]
async fn client_calls_match_python() {
    let recorded: Value = fixtures()["client"].clone();
    let scratch: Scratch = Scratch::new("client");
    for case in recorded["ctor"].as_array().expect("ctor") {
        let (url, secret, options) = options_of(case);
        let actual: Value = outcome(
            LocalObjectStorageClient::new(scratch.path().join("ctor"), &url, &secret, options).map(
                |client| json!({"public_url": client.public_url(), "route_prefix": client.route_prefix()}),
            ),
        );
        let mut wanted: Value = case.clone();
        wanted.as_object_mut().expect("object").remove("options");
        assert_eq!(actual, wanted, "{case}");
    }
    let client: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path().join("store"),
        "https://api.example.com",
        "s3cret",
        LocalStorageOptions::default(),
    )
    .expect("client")
    .with_clock(std::sync::Arc::new(|| FIXTURES_NOW));
    for case in recorded["keys"].as_array().expect("keys") {
        let key: &str = case["key"].as_str().expect("key");
        let mut actual: Value =
            outcome(LocalObjectStorageClient::check_key(key).map(str::to_owned));
        actual["key"] = json!(key);
        assert_eq!(actual, *case);
    }
    for case in recorded["buckets"].as_array().expect("buckets") {
        let bucket: &str = case["bucket"].as_str().expect("bucket");
        let mut actual: Value = outcome(
            client
                .object_path("a", Some(bucket))
                .map(|_| bucket.to_owned()),
        );
        actual["bucket"] = json!(bucket);
        assert_eq!(actual, *case);
    }
    let puts: [Put; 5] = [
        (
            "docs/a.txt",
            b"hello world".to_vec(),
            "text/plain",
            vec![("owner", "ana"), ("ç", "ã")],
        ),
        (
            "docs/sub/b.bin",
            pattern(70000, 7),
            "application/octet-stream",
            vec![],
        ),
        ("img.png", pattern(10, 3), "image/png", vec![]),
        ("empty.bin", Vec::new(), "application/x-empty", vec![]),
        ("z/ç é.txt", "olá".as_bytes().to_vec(), "text/plain", vec![]),
    ];
    for ((key, data, content_type, metadata), wanted) in puts
        .into_iter()
        .zip(recorded["puts"].as_array().expect("puts"))
    {
        let etag: String = client
            .put_object(
                key,
                data,
                PutObjectOptions {
                    content_type: content_type.to_owned(),
                    metadata: metadata
                        .into_iter()
                        .map(|(name, value)| (name.to_owned(), value.to_owned()))
                        .collect(),
                    ..PutObjectOptions::default()
                },
            )
            .await
            .expect("put");
        set_mtime(&client.object_path(key, None).expect("path"));
        let meta: String = std::fs::read_to_string(
            scratch
                .path()
                .join("store/meta/uploads")
                .join(format!("{key}.meta.json")),
        )
        .expect("meta");
        assert_eq!(
            json!({"key": key, "etag": etag, "meta_file": meta}),
            *wanted
        );
    }
    client
        .put_object(
            "o.txt",
            b"other".to_vec(),
            PutObjectOptions {
                bucket: Some("other".to_owned()),
                ..PutObjectOptions::default()
            },
        )
        .await
        .expect("put");
    set_mtime(&client.object_path("o.txt", Some("other")).expect("path"));
    for wanted in recorded["stats"].as_array().expect("stats") {
        let key: &str = wanted["key"].as_str().expect("key");
        let actual: Value = match client.stat_object(key, None).await {
            Ok(stat) => json!({
                "key": key,
                "bucket": stat.bucket,
                "size": stat.size,
                "etag": stat.etag,
                "content_type": stat.content_type,
                "metadata": stat.metadata,
                "last_modified": stat.last_modified.map(|instant| instant.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()),
            }),
            Err(error) => {
                let mut value: Value = outcome::<Value>(Err(error));
                value["key"] = json!(key);
                value
            }
        };
        assert_eq!(actual, *wanted);
    }
    for wanted in recorded["listings"].as_array().expect("listings") {
        let keys: Vec<String> = client
            .list_objects(
                wanted["prefix"].as_str().expect("prefix"),
                None,
                wanted["recursive"].as_bool().expect("recursive"),
            )
            .await
            .expect("list");
        assert_eq!(
            keys,
            wanted["keys"]
                .as_array()
                .expect("keys")
                .iter()
                .map(|key| key.as_str().expect("key").to_owned())
                .collect::<Vec<String>>(),
            "{wanted}"
        );
    }
    for wanted in recorded["ranges"].as_array().expect("ranges") {
        let Some(offset) = wanted["offset"].as_u64() else {
            continue;
        };
        let result: Result<Value, StorageError> = async {
            let mut stream = client
                .stream_object(
                    "docs/a.txt",
                    StreamOptions {
                        chunk_size: 4,
                        offset,
                        length: wanted["length"].as_u64(),
                        ..StreamOptions::default()
                    },
                )
                .await?;
            let mut chunks: Vec<String> = Vec::new();
            while let Some(chunk) = stream.next_chunk().await {
                chunks.push(String::from_utf8(chunk?.to_vec()).expect("utf-8"));
            }
            Ok(json!(chunks.join("|")))
        }
        .await;
        let mut actual: Value = outcome(result);
        actual["offset"] = wanted["offset"].clone();
        actual["length"] = wanted["length"].clone();
        assert_eq!(actual, *wanted);
    }
    assert_eq!(
        json!(client.list_buckets().await.expect("buckets")),
        recorded["list_buckets"]
    );
    let removal = client
        .remove_objects(
            ["img.png", "img.png", "../x", "missing", "docs/sub/b.bin"],
            None,
        )
        .await
        .expect("remove");
    let removal: Vec<Value> = removal
        .into_iter()
        .map(|error| json!({"key": error.key, "code": error.code, "message": error.message}))
        .collect();
    assert_eq!(json!(removal), recorded["remove_objects"]);
    let (objects, dirs) = tree(&scratch.path().join("store"));
    assert_eq!(
        json!({"objects": objects, "dirs": dirs}),
        recorded["after_remove"]
    );
    let links: &Value = &recorded["links"];
    let get =
        |key: &str, options: PresignedGetOptions| outcome(client.presigned_get_url(key, options));
    let checks: Vec<(&str, Value)> = vec![
        ("get", get("docs/a.txt", PresignedGetOptions::default())),
        (
            "get_overrides",
            get(
                "docs/a b.txt",
                PresignedGetOptions {
                    filename: Some("r é.pdf".to_owned()),
                    media_type: Some("application/pdf".to_owned()),
                    as_attachment: Some(false),
                    expires: TimeDelta::minutes(5),
                    ..PresignedGetOptions::default()
                },
            ),
        ),
        (
            "get_attachment",
            get(
                "a.txt",
                PresignedGetOptions {
                    bucket: Some("other".to_owned()),
                    as_attachment: Some(true),
                    ..PresignedGetOptions::default()
                },
            ),
        ),
        (
            "get_bad_media",
            get(
                "a.txt",
                PresignedGetOptions {
                    media_type: Some("text/html; charset=x".to_owned()),
                    ..PresignedGetOptions::default()
                },
            ),
        ),
        (
            "get_too_long",
            get(
                "a.txt",
                PresignedGetOptions {
                    expires: TimeDelta::days(7) + TimeDelta::seconds(1),
                    ..PresignedGetOptions::default()
                },
            ),
        ),
        (
            "get_seven_days",
            get(
                "a.txt",
                PresignedGetOptions {
                    expires: TimeDelta::days(7),
                    ..PresignedGetOptions::default()
                },
            ),
        ),
        (
            "get_zero",
            get(
                "a.txt",
                PresignedGetOptions {
                    expires: TimeDelta::zero(),
                    ..PresignedGetOptions::default()
                },
            ),
        ),
        (
            "get_bad_key",
            get("../a.txt", PresignedGetOptions::default()),
        ),
        (
            "put",
            outcome(client.presigned_put_url("up/new.txt", &PresignedPutOptions::default())),
        ),
    ];
    for (name, actual) in checks {
        assert_eq!(actual, links[name], "{name}");
    }
    let post = |key: &str, max_bytes: u64, options: PresignedPostOptions| {
        outcome(
            client
                .presigned_post_policy(key, max_bytes, options)
                .map(|post| post_value(&post)),
        )
    };
    let typed = |content_type: &str, min_bytes: u64| PresignedPostOptions {
        content_type: Some(content_type.to_owned()),
        min_bytes,
        ..PresignedPostOptions::default()
    };
    let posts: Vec<(&str, Value)> = vec![
        ("post", post("up/form.txt", 20, typed("text/plain", 2))),
        (
            "post_free",
            post("up/free.txt", 10, PresignedPostOptions::default()),
        ),
        (
            "post_inverted",
            post(
                "a",
                1,
                PresignedPostOptions {
                    min_bytes: 2,
                    ..PresignedPostOptions::default()
                },
            ),
        ),
        ("post_zero", post("a", 0, PresignedPostOptions::default())),
        (
            "post_over_cap",
            post("a", 25 * 1024 * 1024 + 1, PresignedPostOptions::default()),
        ),
        ("post_bad_type", post("a", 1, typed("text/", 0))),
    ];
    for (name, actual) in posts {
        assert_eq!(actual, links[name], "{name}");
    }
    let disabled: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path().join("off"),
        "https://x.io",
        "",
        LocalStorageOptions {
            enabled: false,
            ..LocalStorageOptions::default()
        },
    )
    .expect("disabled");
    assert_eq!(
        outcome(disabled.stat_object("a", None).await.map(|_| json!(null))),
        recorded["disabled"]
    );
    assert_eq!(
        json!(scratch.path().join("off").exists()),
        recorded["disabled_dir_created"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn encryption_migrations_round_trip() {
    let crypto: Value = fixtures()["crypto"].clone();
    let scratch: Scratch = Scratch::new("migrations");
    let keys: IndexMap<String, Vec<u8>> = IndexMap::from([(
        "k1".to_owned(),
        unhex(crypto["keys"]["k1"].as_str().expect("k1")),
    )]);
    let plain: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path(),
        "https://x.io",
        "s",
        LocalStorageOptions::default(),
    )
    .expect("plain");
    plain
        .put_object("a.txt", pattern(70000, 1), PutObjectOptions::default())
        .await
        .expect("put");
    let first: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path(),
        "https://x.io",
        "s",
        LocalStorageOptions {
            encryption_keys: keys.clone(),
            ..LocalStorageOptions::default()
        },
    )
    .expect("encrypted");
    assert_eq!(first.encrypt_existing("", None).await.expect("encrypt"), 1);
    assert_eq!(first.encrypt_existing("", None).await.expect("again"), 0);
    let mut rotated_keys: IndexMap<String, Vec<u8>> = IndexMap::from([(
        "k2".to_owned(),
        unhex(crypto["keys"]["k2"].as_str().expect("k2")),
    )]);
    rotated_keys.extend(keys);
    let rotated: LocalObjectStorageClient = LocalObjectStorageClient::new(
        scratch.path(),
        "https://x.io",
        "s",
        LocalStorageOptions {
            encryption_keys: rotated_keys,
            ..LocalStorageOptions::default()
        },
    )
    .expect("rotated");
    assert_eq!(rotated.reencrypt("", None).await.expect("rotate"), 1);
    assert_eq!(rotated.reencrypt("", None).await.expect("again"), 0);
    let stat = rotated.stat_object("a.txt", None).await.expect("stat");
    assert_eq!(stat.size, 70000);
    let body: Vec<u8> = rotated
        .stream_object("a.txt", StreamOptions::default())
        .await
        .expect("stream")
        .read_all()
        .await
        .expect("read");
    assert_eq!(body, pattern(70000, 1));
    let stored: Vec<u8> =
        std::fs::read(rotated.object_path("a.txt", None).expect("path")).expect("file");
    assert!(stored.starts_with(&EncryptedHeader::build("k2", prefix(&crypto)).raw[..12]));
    assert!(matches!(
        first.stream_object("a.txt", StreamOptions::default()).await,
        Err(StorageError::Integrity(exception)) if exception.reason == "unknown_key"
    ));
}
