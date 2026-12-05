//! Attachments carried in memory, and the content type guessed from a
//! file name.

use std::fmt;
use std::path::Path;

use crate::email::mimetypes::TYPES_MAP;
use crate::python::repr_str;

/// Content type of an attachment whose type cannot be guessed from its
/// name.
pub const DEFAULT_ATTACHMENT_CONTENT_TYPE: &str = "application/octet-stream";

/// Characters refused in an attachment filename, in code-point order.
///
/// Line breaks would be a header injection; `/` and `\` make the name a
/// path a careless client may resolve against its download folder.
const FORBIDDEN_FILENAME_CHARACTERS: [char; 5] = ['\0', '\n', '\r', '/', '\\'];

/// Why an attachment was refused. The messages are the Python
/// `ValueError`'s.
#[derive(Debug)]
pub enum AttachmentError {
    /// The filename is empty or carries a forbidden character.
    InvalidFilename(String),
    /// The explicit content type is not a bare `type/subtype`.
    InvalidContentType(String),
    /// The file could not be read ([`EmailAttachment::from_path`]).
    Io(std::io::Error),
}

impl fmt::Display for AttachmentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFilename(message) | Self::InvalidContentType(message) => {
                formatter.write_str(message)
            }
            Self::Io(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for AttachmentError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

/// A file attached from memory: the Python `EmailAttachment`.
///
/// Build it with [`new`](Self::new), which validates as the Python
/// dataclass does, or read it from disk with
/// [`from_path`](Self::from_path).
///
/// ```
/// use tempest_rust_sdk::email::EmailAttachment;
///
/// let pdf = EmailAttachment::new("invoice.pdf", b"%PDF-1.4".to_vec(), None).unwrap();
/// assert_eq!(pdf.resolved_content_type(), "application/pdf");
/// assert!(EmailAttachment::new("../etc/passwd", Vec::new(), None).is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailAttachment {
    filename: String,
    content: Vec<u8>,
    content_type: Option<String>,
}

impl EmailAttachment {
    /// An attachment named `filename` with `content`.
    ///
    /// `content_type` is a bare `type/subtype` (`"application/pdf"`), or
    /// `None` to guess it from `filename` (see
    /// [`resolved_content_type`](Self::resolved_content_type)).
    ///
    /// # Errors
    ///
    /// [`AttachmentError::InvalidFilename`] when `filename` is empty or
    /// carries a line break, NUL, `/` or `\`;
    /// [`AttachmentError::InvalidContentType`] when `content_type` has
    /// parameters, spaces or anything but RFC 2045 token characters around
    /// one `/`.
    pub fn new(
        filename: impl Into<String>,
        content: Vec<u8>,
        content_type: Option<String>,
    ) -> Result<Self, AttachmentError> {
        let filename: String = filename.into();
        if filename.is_empty() {
            return Err(AttachmentError::InvalidFilename(
                "Attachment filename must not be empty".to_owned(),
            ));
        }
        let forbidden: Vec<String> = FORBIDDEN_FILENAME_CHARACTERS
            .iter()
            .filter(|character| filename.contains(**character))
            .map(|character| repr_str(&character.to_string()))
            .collect();
        if !forbidden.is_empty() {
            return Err(AttachmentError::InvalidFilename(format!(
                "Attachment filename {} contains forbidden characters: [{}]",
                repr_str(&filename),
                forbidden.join(", ")
            )));
        }
        if let Some(value) = &content_type
            && !is_bare_content_type(value)
        {
            return Err(AttachmentError::InvalidContentType(format!(
                "Attachment content_type {} is not a bare 'type/subtype' such as 'application/pdf'",
                repr_str(value)
            )));
        }
        Ok(Self {
            filename,
            content,
            content_type,
        })
    }

    /// Read a file from disk. Its name becomes the filename and drives the
    /// content-type guess.
    ///
    /// # Errors
    ///
    /// [`AttachmentError::Io`] when the file cannot be read, or the
    /// [`new`](Self::new) errors for its name.
    pub fn from_path(path: impl AsRef<Path>) -> Result<Self, AttachmentError> {
        let path: &Path = path.as_ref();
        let filename: String = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let content: Vec<u8> = std::fs::read(path).map_err(AttachmentError::Io)?;
        Self::new(filename, content, None)
    }

    /// The name the recipient sees.
    #[must_use]
    pub fn filename(&self) -> &str {
        &self.filename
    }

    /// The file's bytes.
    #[must_use]
    pub fn content(&self) -> &[u8] {
        &self.content
    }

    /// The explicit content type, if one was given.
    #[must_use]
    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    /// The content type the message is sent with: the explicit one, or the
    /// one guessed from the filename.
    ///
    /// The guess is Python's `mimetypes.guess_type` on its built-in table.
    /// An unknown extension, and a compression suffix (`report.tar.gz`,
    /// `data.csv.gz`), give `application/octet-stream`: for those Python
    /// describes the decompressed content, which is not what the bytes are.
    #[must_use]
    pub fn resolved_content_type(&self) -> String {
        self.content_type
            .clone()
            .unwrap_or_else(|| guess_content_type(&self.filename).to_owned())
    }
}

/// Whether `value` is RFC 2045 token characters, one `/`, token characters.
fn is_bare_content_type(value: &str) -> bool {
    fn token(part: &str) -> bool {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
    }
    value
        .split_once('/')
        .is_some_and(|(kind, subtype)| token(kind) && token(subtype))
}

/// The content type for `filename`, or [`DEFAULT_ATTACHMENT_CONTENT_TYPE`].
fn guess_content_type(filename: &str) -> &'static str {
    guess_type(filename).unwrap_or(DEFAULT_ATTACHMENT_CONTENT_TYPE)
}

/// `mimetypes.guess_type(url, strict=True)`, reduced to what the
/// attachment keeps.
///
/// Python expands `.tgz`-style suffixes (`suffix_map`), strips a
/// compression suffix (`.gz`, `.Z`, `.bz2`, `.xz`, `.br`) and reports it
/// apart, and the SDK then falls back to `application/octet-stream`. Every
/// expansion ends in a compression suffix and no compression suffix is in
/// the strict table, so looking the last suffix up gives the same answer:
/// both steps are left out. A name with a URL scheme of two or more characters
/// (`ab:c.pdf`) is guessed from its path, as `urllib.parse.urlsplit` cuts
/// it; a `data:` name is `text/plain` when it has a comma.
fn guess_type(url: &str) -> Option<&'static str> {
    let trimmed: String = url
        .trim_start_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\r' | '\n'))
        .collect();
    if let Some((scheme, rest)) = trimmed.split_once(':')
        && scheme.len() > 1
        && scheme.starts_with(|character: char| character.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character))
    {
        if scheme.eq_ignore_ascii_case("data") {
            return rest.contains(',').then_some("text/plain");
        }
        let path: &str = rest.split(['?', '#']).next().unwrap_or_default();
        return guess_file_type(path);
    }
    guess_file_type(url)
}

/// `MimeTypes._guess_file_type` with `posixpath.splitext`, the extension
/// looked up without case.
fn guess_file_type(path: &str) -> Option<&'static str> {
    let lower: String = splitext(path).to_lowercase();
    TYPES_MAP
        .iter()
        .find(|(suffix, _)| *suffix == lower)
        .map(|(_, content_type)| *content_type)
}

/// The extension of `posixpath.splitext`: leading dots of the last
/// component are not an extension.
fn splitext(path: &str) -> &str {
    let start: usize = path.rfind('/').map_or(0, |index| index + 1);
    let name: &str = &path[start..];
    match name.rfind('.') {
        Some(dot) if name[..dot].bytes().any(|byte| byte != b'.') => &name[dot..],
        _ => "",
    }
}
