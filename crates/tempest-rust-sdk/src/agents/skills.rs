//! Capabilities an agent loads when it needs them.
//!
//! The prompt carries one line per [`Skill`]; the instructions and the
//! skill's tools arrive when the model calls `load_skill`. An agent can so
//! have many capabilities under a short prompt.

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::schemas::ToolResult;
use super::tools::{AgentContext, AgentTool, AgentToolError, sorted_names};
use crate::genai::ToolError;
use crate::python::{repr_str, splitlines, str_value, strip};

/// The tool an agent calls to open a skill.
pub const LOAD_SKILL_TOOL: &str = "load_skill";

/// The file name [`discover_skills`] looks for in each directory.
const SKILL_FILE: &str = "SKILL.md";

/// A capability with instructions and tools of its own.
#[derive(Debug, Clone, Default)]
pub struct Skill {
    /// What the model loads it by. It is in every prompt: keep it short.
    pub name: String,
    /// When it applies, in one line: all the model sees before loading.
    pub description: String,
    /// The full guidance.
    pub instructions: String,
    /// Tools hidden until the skill is loaded.
    pub tools: Vec<AgentTool>,
}

impl Skill {
    /// The entry in the system prompt: `- name: description`.
    #[must_use]
    pub fn summary(&self) -> String {
        format!("- {}: {}", self.name, self.description)
    }

    /// What the model receives when it loads the skill.
    #[must_use]
    pub fn body(&self) -> String {
        let mut parts: Vec<String> =
            vec![format!("# Skill: {}", self.name), self.description.clone()];
        if !self.instructions.is_empty() {
            parts.push(self.instructions.clone());
        }
        if !self.tools.is_empty() {
            let names: Vec<&str> = self.tools.iter().map(|tool| tool.name.as_str()).collect();
            parts.push(format!("Tools now available: {}.", names.join(", ")));
        }
        parts.join("\n\n")
    }
}

/// The tool that opens one of `skills`. An [`Agent`](super::Agent) with
/// skills already has it, as [`LOAD_SKILL_TOOL`].
///
/// Loading a skill twice says so instead of repeating it.
#[must_use]
pub fn load_skill_tool(skills: &[Skill], name: &str) -> AgentTool {
    let skills: Vec<Skill> = skills.to_vec();
    AgentTool::new(
        name,
        "Load a skill's full instructions before doing work that needs it. Load only what the \
         task requires.",
        json!({
            "type": "object",
            "properties": {
                "name": {"type": "string", "description": "The skill to load."},
            },
            "required": ["name"],
        }),
        move |arguments, context| {
            let opened: Result<ToolResult, ToolError> = open(&skills, &arguments, &context);
            std::future::ready(opened)
        },
    )
}

fn open(
    skills: &[Skill],
    arguments: &Map<String, Value>,
    context: &AgentContext,
) -> Result<ToolResult, ToolError> {
    let wanted: String = arguments.get("name").map(str_value).unwrap_or_default();
    let wanted: &str = strip(&wanted);
    let skill: &Skill = skills
        .iter()
        .rev()
        .find(|skill| skill.name == wanted)
        .ok_or_else(|| {
            AgentToolError::new(format!(
                "no skill named {}; available: {}",
                repr_str(wanted),
                sorted_names(skills.iter().map(|skill| skill.name.as_str()))
            ))
        })?;
    Ok(if context.open_skill(wanted) {
        ToolResult::new(&skill.body())
    } else {
        ToolResult::new(&format!("Skill '{wanted}' is already loaded."))
    })
}

/// The block of the system prompt that lists `skills`; empty when there
/// are none.
#[must_use]
pub fn skills_prompt(skills: &[Skill], tool_name: &str) -> String {
    if skills.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = skills.iter().map(Skill::summary).collect();
    format!(
        "\n\nYou have skills available. Each is a set of instructions and tools you can load \
         with the '{tool_name}' tool when the task needs it:\n{}\nLoad a skill before doing work \
         that falls under it. Do not load skills you do not need.",
        lines.join("\n")
    )
}

/// The skills loaded in this run, by name. What a delegated child loaded is
/// not here.
#[must_use]
pub fn loaded_skills(context: &AgentContext) -> BTreeSet<String> {
    context.opened_skills()
}

/// Why a skill file was not read.
#[derive(Debug)]
#[non_exhaustive]
pub enum SkillFileError {
    /// The file or the directory could not be read, or is not UTF-8.
    Io(std::io::Error),
    /// The file does not start with `---`.
    MissingFrontmatter(PathBuf),
    /// Nothing closes the frontmatter.
    UnterminatedFrontmatter(PathBuf),
    /// There is no `name`, and no directory to take one from.
    MissingName(PathBuf),
}

impl fmt::Display for SkillFileError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(formatter),
            Self::MissingFrontmatter(path) => write!(
                formatter,
                "{}: expected YAML frontmatter starting with '---'",
                path.display()
            ),
            Self::UnterminatedFrontmatter(path) => write!(
                formatter,
                "{}: frontmatter is not terminated with '---'",
                path.display()
            ),
            Self::MissingName(path) => {
                write!(formatter, "{}: frontmatter has no 'name'", path.display())
            }
        }
    }
}

impl std::error::Error for SkillFileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<std::io::Error> for SkillFileError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// The frontmatter and the body of `text`, whose first line is `---`. The
/// closing `---` is a line of its own: one inside a value does not end the
/// block.
fn split_frontmatter(text: &str) -> Option<(&str, &str)> {
    let start: usize = text.find('\n')? + 1;
    let mut position: usize = start;
    for line in text[start..].split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some((&text[start..position], &text[position + line.len()..]));
        }
        position += line.len();
    }
    None
}

/// Read a skill from Markdown with a frontmatter of `name` and
/// `description`, the format of Claude Code. The body becomes the
/// instructions.
///
/// A file cannot carry tools: push them into [`Skill::tools`] afterwards.
/// It reads the disk: call it at start-up.
///
/// # Errors
///
/// [`SkillFileError`].
pub fn skill_from_markdown(path: impl AsRef<Path>) -> Result<Skill, SkillFileError> {
    let path: &Path = path.as_ref();
    let text: String = std::fs::read_to_string(path)?;
    let first: &str = text.lines().next().unwrap_or_default();
    if first.trim_end() != "---" {
        return Err(SkillFileError::MissingFrontmatter(path.to_owned()));
    }
    let (front, body) = split_frontmatter(&text)
        .ok_or_else(|| SkillFileError::UnterminatedFrontmatter(path.to_owned()))?;
    let field = |wanted: &str| -> Option<String> {
        splitlines(front)
            .into_iter()
            .filter_map(|line| line.split_once(':'))
            .filter(|(key, _)| strip(key) == wanted)
            .map(|(_, value)| strip(value).trim_matches(['\'', '"']).to_owned())
            .next_back()
            .filter(|value| !value.is_empty())
    };
    let name: String = field("name")
        .or_else(|| {
            path.parent()
                .and_then(Path::file_name)
                .map(|directory| directory.to_string_lossy().into_owned())
        })
        .ok_or_else(|| SkillFileError::MissingName(path.to_owned()))?;
    Ok(Skill {
        name,
        description: field("description").unwrap_or_default(),
        instructions: strip(body).to_owned(),
        tools: Vec::new(),
    })
}

/// Every `<directory>/*/SKILL.md`, sorted by name. A directory that does
/// not exist has none.
///
/// # Errors
///
/// [`SkillFileError`], on the first file that cannot be read.
pub fn discover_skills(directory: impl AsRef<Path>) -> Result<Vec<Skill>, SkillFileError> {
    let directory: &Path = directory.as_ref();
    if !directory.is_dir() {
        return Ok(Vec::new());
    }
    let mut files: Vec<PathBuf> = Vec::new();
    for entry in std::fs::read_dir(directory)? {
        let file: PathBuf = entry?.path().join(SKILL_FILE);
        if file.is_file() {
            files.push(file);
        }
    }
    files.sort();
    let mut skills: Vec<Skill> = files
        .iter()
        .map(skill_from_markdown)
        .collect::<Result<Vec<Skill>, SkillFileError>>()?;
    skills.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(skills)
}
