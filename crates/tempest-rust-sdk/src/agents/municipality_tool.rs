//! The tool that finds Brazilian municipalities: the `geo` half of Python's
//! `agents.search_tools`.

use serde_json::json;

use super::builtin::{lookup, present};
use super::tools::{AgentTool, AgentToolError};
use crate::genai::ToolError;
use crate::geo::{
    FindMunicipalitiesInTextOptions, Municipality, MunicipalityMatch, SearchMunicipalitiesOptions,
    find_municipalities_in_text, search_municipalities,
};
use crate::locations::UfEnum;
use crate::python::{repr_float, repr_str, strip};
use crate::text::CutoffError;

/// The keyword arguments of [`municipality_search_tool`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MunicipalitySearchToolOptions {
    /// The name the model calls: `find_brazilian_city`.
    pub name: String,
    /// What it does, for the model.
    pub description: String,
    /// Most municipalities returned. Default 5.
    pub limit: usize,
}

impl Default for MunicipalitySearchToolOptions {
    fn default() -> Self {
        Self {
            name: "find_brazilian_city".to_owned(),
            description: "Find the Brazilian city (municipality) a text mentions, with its state, \
                          IBGE code and coordinates. Pass the user's sentence as it was written, \
                          or just the city name; pass 'uf' when the state is known. When several \
                          cities share the name and no state is given, all are returned and you \
                          should ask the user which one."
                .to_owned(),
            limit: 5,
        }
    }
}

/// The municipalities `text` mentions, in `state` when there is one; when
/// the sentence names none, those whose name looks like the whole text.
fn find(
    text: &str,
    state: Option<UfEnum>,
    limit: usize,
) -> Result<Vec<MunicipalityMatch>, CutoffError> {
    let mentioned: Vec<MunicipalityMatch> = find_municipalities_in_text(
        text,
        FindMunicipalitiesInTextOptions {
            limit: None,
            ..FindMunicipalitiesInTextOptions::default()
        },
    )?
    .into_iter()
    .filter(|found| state.is_none_or(|state| found.municipality.uf == state))
    .take(limit)
    .collect();
    if !mentioned.is_empty() {
        return Ok(mentioned);
    }
    search_municipalities(
        text,
        SearchMunicipalitiesOptions {
            uf: state,
            limit: Some(limit),
            ..SearchMunicipalitiesOptions::default()
        },
    )
}

fn line(found: &MunicipalityMatch) -> String {
    let city: &Municipality = found.municipality;
    let confirmed: &str = if found.uf_confirmed {
        "state confirmed"
    } else {
        "state not given"
    };
    format!(
        "{}/{} — IBGE {}, lat {}, lon {} (score {:.2}, {confirmed})",
        city.name,
        city.uf,
        city.ibge_code,
        repr_float(city.coordinate.latitude),
        repr_float(city.coordinate.longitude),
        found.score,
    )
}

/// A tool that finds Brazilian municipalities in a text. Offline: no model
/// and no network. Needs `geo`. The text has at most 2000 characters.
///
/// The state filters what the sentence mentions, so `uf: "SC"` with "vou
/// pra floripa semana que vem" finds Florianópolis.
#[must_use]
pub fn municipality_search_tool(options: MunicipalitySearchToolOptions) -> AgentTool {
    let limit: usize = options.limit;
    AgentTool::new(
        options.name,
        options.description,
        json!({
            "type": "object",
            "properties": {
                "text": {
                    "type": "string",
                    "description": "The user's sentence, or the city name.",
                },
                "uf": {
                    "type": "string",
                    "description": "Two-letter state, when known (e.g. SP).",
                },
            },
            "required": ["text"],
        }),
        move |arguments, _context| async move {
            let text: String = lookup(&arguments, "text")?;
            let asked: String = present(&arguments, "uf")
                .map(|uf| strip(&uf).to_uppercase())
                .unwrap_or_default();
            let state: Option<UfEnum> = UfEnum::from_value(&asked);
            if state.is_none() && !asked.is_empty() {
                return Err(AgentToolError::new(format!(
                    "'uf' must be a Brazilian state: {}",
                    repr_str(&asked)
                ))
                .into());
            }
            let nothing: String =
                format!("No Brazilian municipality found in {}.", repr_str(&text));
            let found: Vec<MunicipalityMatch> =
                tokio::task::spawn_blocking(move || find(&text, state, limit)).await??;
            Ok::<String, ToolError>(if found.is_empty() {
                nothing
            } else {
                found.iter().map(line).collect::<Vec<String>>().join("\n")
            })
        },
    )
}
