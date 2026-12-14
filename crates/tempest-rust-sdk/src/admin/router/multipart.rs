//! A `multipart/form-data` body read whole, as Starlette's
//! `MultiPartParser` hands it to a route: every part with a `filename` is
//! an upload, every other part a text field.

/// One uploaded file: Starlette's `UploadFile`, read whole.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct UploadedFile {
    /// The form field the file came in.
    pub(crate) name: String,
    /// The name the browser sent.
    pub(crate) filename: String,
    /// The part's `Content-Type`, when it sent one.
    pub(crate) content_type: Option<String>,
    /// The bytes.
    pub(crate) bytes: Vec<u8>,
}

/// The `boundary` of a `multipart/form-data` content type, or `None` for
/// any other body.
pub(crate) fn boundary(content_type: &str) -> Option<String> {
    let (kind, params) = content_type.split_once(';')?;
    if !kind.trim().eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    params.split(';').find_map(|param| {
        let (key, value) = param.trim().split_once('=')?;
        key.trim()
            .eq_ignore_ascii_case("boundary")
            .then(|| value.trim().trim_matches('"').to_owned())
            .filter(|value| !value.is_empty())
    })
}

/// A `name="value"` parameter of a `Content-Disposition` header.
fn disposition_param(header: &str, key: &str) -> Option<String> {
    header.split(';').skip(1).find_map(|param| {
        let (name, value) = param.trim().split_once('=')?;
        name.trim()
            .eq_ignore_ascii_case(key)
            .then(|| value.trim().trim_matches('"').to_owned())
    })
}

/// The position of `needle` in `haystack` from `from`.
fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack
        .get(from..)?
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|index| index + from)
}

/// Split `body` on `boundary` into text fields and uploads, in order. A
/// malformed part is skipped.
pub(crate) fn parse(body: &[u8], boundary: &str) -> (Vec<(String, String)>, Vec<UploadedFile>) {
    let delimiter: Vec<u8> = format!("--{boundary}").into_bytes();
    let mut fields: Vec<(String, String)> = Vec::new();
    let mut files: Vec<UploadedFile> = Vec::new();
    let Some(mut cursor) = find(body, &delimiter, 0) else {
        return (fields, files);
    };
    loop {
        let start: usize = cursor + delimiter.len();
        if body.get(start..start + 2) == Some(b"--") {
            break;
        }
        let Some(headers_end) = find(body, b"\r\n\r\n", start) else {
            break;
        };
        let content_start: usize = headers_end + 4;
        let Some(next) = find(
            body,
            &[b"\r\n", delimiter.as_slice()].concat(),
            content_start,
        ) else {
            break;
        };
        let headers: String = String::from_utf8_lossy(&body[start..headers_end]).into_owned();
        let header = |wanted: &str| {
            headers.split("\r\n").find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case(wanted)
                    .then(|| value.trim().to_owned())
            })
        };
        let disposition: Option<String> = header("content-disposition");
        let content: &[u8] = &body[content_start..next];
        if let Some(disposition) = disposition.as_deref()
            && let Some(name) = disposition_param(disposition, "name")
        {
            match disposition_param(disposition, "filename") {
                Some(filename) => files.push(UploadedFile {
                    name,
                    filename,
                    content_type: header("content-type"),
                    bytes: content.to_vec(),
                }),
                None => fields.push((name, String::from_utf8_lossy(content).into_owned())),
            }
        }
        cursor = next + 2;
    }
    (fields, files)
}

#[cfg(test)]
mod tests {
    use super::{UploadedFile, boundary, parse};

    #[test]
    fn a_body_splits_into_fields_and_files() {
        let body: &[u8] = b"--XyZ\r\nContent-Disposition: form-data; name=\"csrf_token\"\r\n\r\nabc\r\n--XyZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"rows.csv\"\r\nContent-Type: text/csv\r\n\r\ntitle\r\nA\r\n\r\n--XyZ--\r\n";
        let (fields, files) = parse(body, "XyZ");
        assert_eq!(fields, [("csrf_token".to_owned(), "abc".to_owned())]);
        assert_eq!(
            files,
            [UploadedFile {
                name: "file".to_owned(),
                filename: "rows.csv".to_owned(),
                content_type: Some("text/csv".to_owned()),
                bytes: b"title\r\nA\r\n".to_vec(),
            }]
        );
        assert_eq!(
            boundary("multipart/form-data; boundary=XyZ").as_deref(),
            Some("XyZ")
        );
        assert_eq!(boundary("application/x-www-form-urlencoded"), None);
    }
}
