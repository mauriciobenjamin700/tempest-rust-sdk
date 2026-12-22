//! The CI guard of a [`SubjectGraph`]: the port of
//! `tempest_fastapi_sdk.testing.privacy`.

use crate::privacy::SubjectGraph;
use crate::python::repr_str;

/// Fail when the schema would break the erasure of a data subject.
///
/// Call it from a test, so a foreign key added without `ON DELETE CASCADE`
/// toward a table of the subject's closure (or an unjustified `SET NULL`)
/// fails there instead of failing the first erasure request in production.
///
/// # Panics
///
/// When [`SubjectGraph::violations`] is not empty, listing every line of it.
#[track_caller]
pub fn assert_subject_graph_valid(graph: &SubjectGraph) {
    let problems: Vec<String> = graph.violations();
    let lines: Vec<String> = problems
        .iter()
        .map(|problem| format!("  - {problem}"))
        .collect();
    assert!(
        problems.is_empty(),
        "subject graph rooted at {} has {} erasure violation(s):\n{}",
        repr_str(&graph.root().name),
        problems.len(),
        lines.join("\n")
    );
}
