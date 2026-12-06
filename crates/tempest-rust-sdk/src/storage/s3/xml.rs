//! The XML of the S3 API: a small element tree over `quick-xml`, the
//! lookups `minio.xml` makes (`find`, `findall`, `findtext`), and the two
//! bodies the client sends.

use quick_xml::Reader;
use quick_xml::escape::partial_escape;
use quick_xml::events::Event;

use crate::storage::error::StorageError;

/// One element: its local name (namespace dropped, as `minio` looks
/// elements up in the S3 namespace), its text and its children.
#[derive(Debug, Default)]
pub(crate) struct Element {
    pub(crate) name: String,
    pub(crate) text: String,
    pub(crate) children: Vec<Element>,
}

impl Element {
    /// The first child named `name`: `minio.xml.find`.
    pub(crate) fn find(&self, name: &str) -> Option<&Element> {
        self.children.iter().find(|child| child.name == name)
    }

    /// Every child named `name`: `minio.xml.findall`.
    pub(crate) fn findall<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
        self.children.iter().filter(move |child| child.name == name)
    }

    /// The text of the first child named `name`: `minio.xml.findtext`.
    pub(crate) fn findtext(&self, name: &str) -> Option<String> {
        self.find(name).map(|child| child.text.clone())
    }
}

fn malformed(error: impl std::fmt::Display) -> StorageError {
    StorageError::Io(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("malformed XML from the store: {error}"),
    ))
}

fn local_name(raw: &str) -> String {
    raw.rsplit(':').next().unwrap_or(raw).to_owned()
}

/// Parse `body` into its root element.
///
/// # Errors
///
/// [`StorageError::Io`] (`InvalidData`) when the body is not well-formed
/// XML or has no root.
pub(crate) fn parse(body: &str) -> Result<Element, StorageError> {
    let mut reader: Reader<&[u8]> = Reader::from_str(body);
    let mut stack: Vec<Element> = Vec::new();
    loop {
        match reader.read_event().map_err(malformed)? {
            Event::Start(start) => stack.push(Element {
                name: local_name(start.name().as_ref()),
                ..Element::default()
            }),
            Event::Empty(start) => {
                let element: Element = Element {
                    name: local_name(start.name().as_ref()),
                    ..Element::default()
                };
                match stack.last_mut() {
                    Some(parent) => parent.children.push(element),
                    None => return Ok(element),
                }
            }
            Event::End(_) => {
                let element: Element =
                    stack.pop().ok_or_else(|| malformed("unbalanced end tag"))?;
                match stack.last_mut() {
                    Some(parent) => parent.children.push(element),
                    None => return Ok(element),
                }
            }
            Event::Text(text) => {
                if let Some(current) = stack.last_mut() {
                    current.text.push_str(&text.xml10_content());
                }
            }
            Event::CData(data) => {
                if let Some(current) = stack.last_mut() {
                    current.text.push_str(&data.into_inner());
                }
            }
            Event::GeneralRef(reference) => {
                let resolved: Option<char> = if reference.is_char_ref() {
                    reference.resolve_char_ref().map_err(malformed)?
                } else {
                    match reference.as_ref() {
                        "lt" => Some('<'),
                        "gt" => Some('>'),
                        "amp" => Some('&'),
                        "apos" => Some('\''),
                        "quot" => Some('"'),
                        _ => return Err(malformed("unknown entity")),
                    }
                };
                if let (Some(current), Some(character)) = (stack.last_mut(), resolved) {
                    current.text.push(character);
                }
            }
            Event::Eof => return Err(malformed("no root element")),
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => {}
        }
    }
}

/// The `<Delete>` body of `DeleteObjects` in quiet mode: `minio`'s
/// `DeleteRequest(objects, quiet=True)`, escaped as `ElementTree` escapes
/// text (`&`, `<`, `>` only).
pub(crate) fn delete_request(keys: &[String]) -> String {
    let mut body: String = String::from("<Delete><Quiet>true</Quiet>");
    for key in keys {
        body.push_str("<Object><Key>");
        body.push_str(&partial_escape(key.as_str()));
        body.push_str("</Key></Object>");
    }
    body.push_str("</Delete>");
    body
}

/// The `<CompleteMultipartUpload>` body listing every part's `ETag`.
pub(crate) fn complete_multipart(parts: &[(u32, String)]) -> String {
    let mut body: String = String::from("<CompleteMultipartUpload>");
    for (number, etag) in parts {
        body.push_str("<Part><PartNumber>");
        body.push_str(&number.to_string());
        body.push_str("</PartNumber><ETag>\"");
        body.push_str(&partial_escape(etag.as_str()));
        body.push_str("\"</ETag></Part>");
    }
    body.push_str("</CompleteMultipartUpload>");
    body
}
