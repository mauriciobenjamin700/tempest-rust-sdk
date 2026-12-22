//! What a server answered, as an agent reads it: Python's
//! `MCPToolset._translate`.

use axum::body::Bytes;
use reqwest::Url;
use rmcp::model::{CallToolResult, ContentBlock, ResourceContents};

use crate::agents::{AgentArtifact, AgentContext, AgentToolError, ToolResult};
use crate::encoding::decode_base64_validated;
use crate::python::{dumps, repr_str};
use crate::schemas::link_headers::unquote;

/// The longest name an artifact gets, before what makes it unique.
const MAX_STEM_CHARS: usize = 100;

/// The extension of a media type.
fn extension(media_type: &str) -> &'static str {
    match media_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "audio/wav" | "audio/x-wav" => "wav",
        "audio/mpeg" => "mp3",
        "audio/ogg" => "ogg",
        "application/pdf" => "pdf",
        "application/json" => "json",
        "text/plain" => "txt",
        _ => "bin",
    }
}

/// `report.pdf` as `("report", ".pdf")`; a name without an extension, or
/// that is nothing but one, keeps it all: Python's `PurePosixPath`.
fn split_suffix(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 && dot + 1 < name.len() => name.split_at(dot),
        _ => (name, ""),
    }
}

/// `name` as a plain file name. The server chose it, so what would lead a
/// caller that saves the artifact out of its directory is replaced.
fn plain(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|character| {
            if matches!(character, '/' | '\\' | ':') || character.is_control() {
                '_'
            } else {
                character
            }
        })
        .take(MAX_STEM_CHARS)
        .collect();
    if name.chars().all(|character| character == '.') {
        return "artifact".to_owned();
    }
    name
}

/// The last part of the path of a URI, decoded.
fn file_name(uri: &str) -> Option<String> {
    let path: String = unquote(Url::parse(uri).ok()?.path());
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

struct Translation<'a> {
    tool: &'a str,
    context: &'a AgentContext,
    lines: Vec<String>,
    artifacts: Vec<AgentArtifact>,
}

impl Translation<'_> {
    /// Keep a binary part as an artifact, under a name the run does not
    /// have, and return the name.
    fn keep(
        &mut self,
        name: &str,
        media_type: &str,
        data: &str,
        description: &str,
    ) -> Result<String, AgentToolError> {
        let name: String = plain(name);
        let (stem, suffix) = split_suffix(&name);
        let suffix: String = if suffix.is_empty() {
            format!(".{}", extension(media_type))
        } else {
            suffix.to_owned()
        };
        let mut candidate: String = format!("{stem}{suffix}");
        let mut counter: usize = 0;
        while self.context.artifact(&candidate).is_some()
            || self
                .artifacts
                .iter()
                .any(|artifact| artifact.name == candidate)
        {
            counter += 1;
            candidate = format!("{stem}-{counter}{suffix}");
        }
        let data: Vec<u8> = decode_base64_validated(data)
            .ok_or_else(|| AgentToolError::new("the MCP server sent invalid base64 content"))?;
        self.artifacts.push(
            AgentArtifact::new(&candidate, media_type, Bytes::from(data))
                .with_description(description),
        );
        Ok(candidate)
    }

    fn media(&mut self, kind: &str, media_type: &str, data: &str) -> Result<(), AgentToolError> {
        let tool: &str = self.tool;
        let name: String = self.keep(
            tool,
            media_type,
            data,
            &format!("{kind} from MCP tool {tool}"),
        )?;
        self.lines.push(format!("Saved {kind} as {name}."));
        Ok(())
    }

    fn resource(&mut self, resource: &ResourceContents) -> Result<(), AgentToolError> {
        match resource {
            ResourceContents::TextResourceContents { text, .. } => self.lines.push(text.clone()),
            ResourceContents::BlobResourceContents {
                uri,
                mime_type,
                blob,
                ..
            } => {
                let tool: &str = self.tool;
                let name: String = self.keep(
                    &file_name(uri).unwrap_or_else(|| tool.to_owned()),
                    mime_type.as_deref().unwrap_or("application/octet-stream"),
                    blob,
                    &format!("resource {uri} from MCP tool {tool}"),
                )?;
                self.lines.push(format!("Saved {uri} as {name}."));
            }
            _ => {}
        }
        Ok(())
    }
}

/// The text and the artifacts of a result.
///
/// # Errors
///
/// The text of a result the server marked as an error, and a binary part
/// that is not base64.
pub(super) fn translate(
    tool: &str,
    result: &CallToolResult,
    context: &AgentContext,
) -> Result<ToolResult, AgentToolError> {
    let mut translation: Translation<'_> = Translation {
        tool,
        context,
        lines: Vec::new(),
        artifacts: Vec::new(),
    };
    for block in &result.content {
        match block {
            ContentBlock::Text(text) => translation.lines.push(text.text.clone()),
            ContentBlock::Image(image) => {
                translation.media("image", &image.mime_type, &image.data)?;
            }
            ContentBlock::Audio(audio) => {
                translation.media("audio", &audio.mime_type, &audio.data)?;
            }
            ContentBlock::Resource(embedded) => translation.resource(&embedded.resource)?,
            ContentBlock::ResourceLink(link) => {
                translation.lines.push(format!("Resource: {}", link.uri));
            }
            _ => {}
        }
    }
    if let (true, Some(structured)) = (translation.lines.is_empty(), &result.structured_content) {
        translation.lines.push(dumps(structured));
    }
    let text: String = translation.lines.join("\n");
    if result.is_error == Some(true) {
        return Err(AgentToolError::new(if text.is_empty() {
            format!("the MCP tool {} failed", repr_str(tool))
        } else {
            text
        }));
    }
    let mut answer: ToolResult = ToolResult::from(text);
    answer.artifacts = translation.artifacts;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::{file_name, plain, split_suffix};

    #[test]
    fn a_name_never_leaves_its_directory() {
        assert_eq!(plain("../../etc/passwd"), ".._.._etc_passwd");
        assert_eq!(plain("..\\x\n"), ".._x_");
        assert_eq!(plain(".."), "artifact");
        assert_eq!(plain(""), "artifact");
        assert_eq!(
            file_name("file:///a/%2e%2e%2Fb%5Cc.txt").as_deref(),
            Some("b\\c.txt")
        );
        assert_eq!(file_name("https://h.test/"), None);
    }

    #[test]
    fn a_suffix_is_what_follows_the_last_dot() {
        assert_eq!(split_suffix("a.tar.gz"), ("a.tar", ".gz"));
        assert_eq!(split_suffix(".env"), (".env", ""));
        assert_eq!(split_suffix("a."), ("a.", ""));
    }
}
