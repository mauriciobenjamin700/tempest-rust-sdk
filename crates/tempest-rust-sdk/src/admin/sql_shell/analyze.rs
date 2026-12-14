//! The statement analyser: Python's `analyze_sql`, `_classify`,
//! `_pragma_capability`, `_tables_of` and `check_policy`, over
//! `sqlparser` instead of `sqlglot`.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use sqlparser::ast::{ObjectName, Query, SetExpr, Statement, ValueWithSpan, Visit, Visitor};
use sqlparser::dialect::{Dialect, GenericDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect};
use sqlparser::parser::Parser;

use super::{SqlCapability, SqlDialect, SqlShellError, SqlShellPolicy, SqlStatement};

/// `SQLite` pragmas that only report, whatever argument they get: Python's
/// `_INTROSPECTION_PRAGMAS`.
pub const INTROSPECTION_PRAGMAS: [&str; 16] = [
    "collation_list",
    "compile_options",
    "database_list",
    "foreign_key_check",
    "foreign_key_list",
    "function_list",
    "index_info",
    "index_list",
    "index_xinfo",
    "integrity_check",
    "module_list",
    "pragma_list",
    "quick_check",
    "table_info",
    "table_list",
    "table_xinfo",
];

/// `SQLite` pragmas that act even when written bare: Python's
/// `_ACTION_PRAGMAS`.
pub const ACTION_PRAGMAS: [&str; 4] = [
    "incremental_vacuum",
    "optimize",
    "shrink_memory",
    "wal_checkpoint",
];

/// The `sqlparser` dialect of `dialect`; `None` is the generic one, as
/// `sqlglot.parse(read=None)`.
fn parser_dialect(dialect: Option<SqlDialect>) -> Box<dyn Dialect> {
    match dialect {
        None => Box::new(GenericDialect {}),
        Some(SqlDialect::Sqlite) => Box::new(SQLiteDialect {}),
        Some(SqlDialect::Postgres) => Box::new(PostgreSqlDialect {}),
        Some(SqlDialect::Mysql) => Box::new(MySqlDialect {}),
    }
}

/// The unqualified, lowercased name of `name`: sqlglot's `Table.name`.
fn last_part(name: &ObjectName) -> Option<String> {
    name.0
        .last()
        .and_then(|part| part.as_ident())
        .map(|ident| ident.value.to_lowercase())
        .filter(|value| !value.is_empty())
}

/// Python's `_pragma_capability`: `Read` for an introspection pragma and
/// for a bare setting read that is not an action, `Admin` for every
/// assignment and action.
fn pragma_capability(name: &ObjectName, value: Option<&ValueWithSpan>) -> SqlCapability {
    let pragma: String = last_part(name).unwrap_or_default();
    if INTROSPECTION_PRAGMAS.contains(&pragma.as_str()) {
        return SqlCapability::Read;
    }
    if value.is_none() && !pragma.is_empty() && !ACTION_PRAGMAS.contains(&pragma.as_str()) {
        return SqlCapability::Read;
    }
    SqlCapability::Admin
}

/// What one statement node does by itself, before looking inside it:
/// Python's `_EXPRESSION_CAPABILITY`, with `Admin` for anything unknown.
///
/// `EXPLAIN` and `SHOW` read only under `mysql`, as in Python: sqlglot 30
/// parses them into a typed node only there and falls back to an
/// unclassified `Command` elsewhere. A bare `VALUES` and `MySQL`'s
/// `REPLACE INTO` are `Admin` for the same reason.
fn own_capability(statement: &Statement, dialect: Option<SqlDialect>) -> SqlCapability {
    let mysql: bool = dialect == Some(SqlDialect::Mysql);
    match statement {
        Statement::Query(query) => {
            if matches!(query.body.as_ref(), SetExpr::Values(_)) {
                SqlCapability::Admin
            } else {
                SqlCapability::Read
            }
        }
        Statement::ExplainTable { .. } => SqlCapability::Read,
        Statement::Explain {
            analyze, statement, ..
        } if mysql => {
            if *analyze {
                classify(statement, dialect).0
            } else {
                SqlCapability::Read
            }
        }
        Statement::ShowTables { .. }
        | Statement::ShowColumns { .. }
        | Statement::ShowDatabases { .. }
        | Statement::ShowVariables { .. }
        | Statement::ShowCreate { .. }
        | Statement::ShowStatus { .. }
            if mysql =>
        {
            SqlCapability::Read
        }
        Statement::Pragma { name, value, .. } => pragma_capability(name, value.as_ref()),
        Statement::Insert(insert) if insert.replace_into => SqlCapability::Admin,
        Statement::Insert(_) => SqlCapability::Insert,
        Statement::Update(_) | Statement::Merge(_) => SqlCapability::Update,
        Statement::Delete(_) => SqlCapability::Delete,
        Statement::Drop { .. } | Statement::DropFunction(_) | Statement::Truncate(_) => {
            SqlCapability::Drop
        }
        Statement::CreateTable(_)
        | Statement::CreateView(_)
        | Statement::CreateIndex(_)
        | Statement::CreateVirtualTable { .. }
        | Statement::CreateSchema { .. }
        | Statement::CreateDatabase { .. }
        | Statement::CreateFunction(_)
        | Statement::CreateTrigger(_)
        | Statement::CreateSequence { .. }
        | Statement::CreateType { .. }
        | Statement::AlterTable(_)
        | Statement::AlterIndex { .. }
        | Statement::AlterView(_)
        | Statement::Comment { .. } => SqlCapability::Ddl,
        _ => SqlCapability::Admin,
    }
}

/// Whether the statement that decides a capability carries a `WHERE`.
fn has_where(statement: &Statement) -> bool {
    match statement {
        Statement::Update(update) => update.selection.is_some(),
        Statement::Delete(delete) => delete.selection.is_some(),
        Statement::Query(query) => match query.body.as_ref() {
            SetExpr::Select(select) => select.selection.is_some(),
            _ => false,
        },
        _ => false,
    }
}

/// Walks one statement: the most privileged node, the tables and the CTE
/// names.
struct Walk {
    dialect: Option<SqlDialect>,
    capability: SqlCapability,
    has_where: bool,
    tables: BTreeSet<String>,
    aliases: BTreeSet<String>,
}

impl Visitor for Walk {
    type Break = ();

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        if let Some(with) = &query.with {
            for cte in &with.cte_tables {
                self.aliases.insert(cte.alias.name.value.to_lowercase());
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<()> {
        if let Some(name) = last_part(relation) {
            self.tables.insert(name);
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_statement(&mut self, statement: &Statement) -> ControlFlow<()> {
        let dropped: Vec<&ObjectName> = match statement {
            Statement::Drop { names, table, .. } => names.iter().chain(table).collect(),
            Statement::Truncate(truncate) => truncate
                .table_names
                .iter()
                .map(|target| &target.name)
                .collect(),
            _ => Vec::new(),
        };
        self.tables
            .extend(dropped.into_iter().filter_map(last_part));
        let found: SqlCapability = own_capability(statement, self.dialect);
        if found != SqlCapability::Read && found > self.capability {
            self.capability = found;
            self.has_where = has_where(statement);
        }
        ControlFlow::Continue(())
    }
}

/// Python's `_classify`: the most privileged capability `statement`
/// contains, and whether the node it came from has a `WHERE`.
///
/// The top-level node is not enough: a data-modifying CTE reads at the
/// top and writes inside, and `MySQL`'s `EXPLAIN ANALYZE` runs what it
/// explains. The walk finds the write, so the missing-`WHERE` rule
/// judges it rather than the `SELECT` around it.
fn classify(statement: &Statement, dialect: Option<SqlDialect>) -> (SqlCapability, bool) {
    let walk: Walk = walk(statement, dialect);
    (walk.capability, walk.has_where)
}

fn walk(statement: &Statement, dialect: Option<SqlDialect>) -> Walk {
    let mut walk = Walk {
        dialect,
        capability: own_capability(statement, dialect),
        has_where: has_where(statement),
        tables: BTreeSet::new(),
        aliases: BTreeSet::new(),
    };
    let opaque: bool = match statement {
        Statement::Pragma { .. } => true,
        Statement::Explain { .. } => dialect != Some(SqlDialect::Mysql),
        _ => false,
    };
    if !opaque {
        let _ = statement.visit(&mut walk);
    }
    walk
}

/// `PRAGMA name(arg)` / `PRAGMA name = arg` with a bare identifier
/// argument rewritten as a string literal, which `SQLite` reads the same
/// and `sqlparser` accepts: it parses only literal pragma values, where
/// sqlglot also takes `table_info(orders)`.
fn quote_pragma_argument(text: &str) -> Option<String> {
    let body: &str = text.trim_end_matches(|c: char| c == ';' || c.is_whitespace());
    if !body.get(..6)?.eq_ignore_ascii_case("pragma") {
        return None;
    }
    let (head, argument, tail) = if let Some(open) = body.strip_suffix(')') {
        let start: usize = open.rfind('(')?;
        (&open[..=start], &open[start + 1..], ")")
    } else {
        let start: usize = body.rfind('=')?;
        (&body[..=start], &body[start + 1..], "")
    };
    let argument: &str = argument.trim();
    let identifier: bool = argument
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && argument
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_');
    identifier.then(|| format!("{head}'{argument}'{tail}"))
}

/// Python's `analyze_sql`: parse `sql` and describe each statement.
///
/// # Errors
///
/// [`SqlShellError::Failed`] with `no statement given` for blank input,
/// and with `could not parse SQL: ...` when the SQL does not parse: a
/// statement the analyser cannot read is one the policy cannot judge.
pub fn analyze_sql(
    sql: &str,
    dialect: Option<SqlDialect>,
) -> Result<Vec<SqlStatement>, SqlShellError> {
    let text: &str = crate::python::strip(sql);
    if text.is_empty() {
        return Err(SqlShellError::Failed("no statement given".to_owned()));
    }
    let parser: Box<dyn Dialect> = parser_dialect(dialect);
    let parsed: Vec<Statement> = Parser::parse_sql(parser.as_ref(), text)
        .or_else(|error| {
            quote_pragma_argument(text)
                .and_then(|quoted| Parser::parse_sql(parser.as_ref(), &quoted).ok())
                .ok_or(error)
        })
        .map_err(|error| SqlShellError::Failed(format!("could not parse SQL: {error}")))?;
    if parsed.is_empty() {
        return Err(SqlShellError::Failed("no statement given".to_owned()));
    }
    Ok(parsed
        .iter()
        .map(|statement| {
            let walk: Walk = walk(statement, dialect);
            let tables: Vec<String> = walk
                .tables
                .iter()
                .filter(|name| !walk.aliases.contains(*name))
                .cloned()
                .collect();
            SqlStatement {
                sql: statement.to_string(),
                capability: walk.capability,
                tables,
                has_where: walk.has_where,
                returns_rows: walk.capability == SqlCapability::Read,
            }
        })
        .collect())
}

/// Python's `check_policy`: why `statements` are refused, `None` to
/// allow. Checks count, then capability, then tables, then the `WHERE`
/// rule, so the message names the most fundamental problem.
#[must_use]
pub fn check_policy(statements: &[SqlStatement], policy: &SqlShellPolicy) -> Option<String> {
    if statements.len() > policy.max_statements {
        return Some(format!(
            "{} statements submitted; the policy allows {}",
            statements.len(),
            policy.max_statements
        ));
    }
    for statement in statements {
        if !policy.capabilities.contains(&statement.capability) {
            let mut allowed: Vec<&str> = policy
                .capabilities
                .iter()
                .map(|capability| capability.as_str())
                .collect();
            allowed.sort_unstable();
            let allowed: String = if allowed.is_empty() {
                "nothing".to_owned()
            } else {
                allowed.join(", ")
            };
            return Some(format!(
                "{} is not permitted; this console may: {allowed}",
                statement.capability.as_str()
            ));
        }
        for table in &statement.tables {
            if !policy.table_allowed(table) {
                return Some(format!(
                    "table {} is not accessible from this console",
                    crate::python::repr_str(table)
                ));
            }
        }
        if policy.require_where
            && matches!(
                statement.capability,
                SqlCapability::Update | SqlCapability::Delete
            )
            && !statement.has_where
        {
            return Some(format!(
                "{} without a WHERE clause is refused; add one, or disable require_where in the policy",
                statement.capability.as_str()
            ));
        }
    }
    None
}
