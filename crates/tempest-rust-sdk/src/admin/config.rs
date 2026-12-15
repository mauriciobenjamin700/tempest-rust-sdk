//! Per-model panel configuration: the port of
//! `tempest_fastapi_sdk.admin.config.AdminModel`.

use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

use sea_orm::{ActiveModelBehavior, ActiveModelTrait, IntoActiveModel};

use indexmap::IndexMap;

use super::actions::{AdminAction, AdminCreateHandler};
use super::audit::AdminAuditLog;
use super::entity::{AdminColumn, AdminEntity, AdminRow, EntityAdapter};
use super::forms::FormValues;
use super::inline::AdminInline;
use super::lens::AdminLens;
use super::m2m::AdminManyToMany;
use super::related::AdminRelatedCount;
use super::upload::UploadStorage;
use super::zone::DisplayZone;
use crate::auth::PasswordPolicy;
use crate::db::FILTER_OPERATORS;
use crate::db::TempestModel;

/// How a list counts its rows: Python's `AdminCountStrategyEnum`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AdminCountStrategy {
    /// `SELECT COUNT(*)` on every page.
    #[default]
    Exact,
    /// The planner's estimate on PostgreSQL, exact elsewhere.
    Estimate,
    /// No count: the list fetches one extra row to know a next page exists.
    None,
}

/// A misconfigured [`AdminModel`]: Python's `ValueError` from the
/// constructor, with its message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminConfigError(pub String);

impl fmt::Display for AdminConfigError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for AdminConfigError {}

/// A rule over one row's edit submission: Python's `EditValidator`.
///
/// Called with the stored row and the posted form; a non-empty
/// `{field: message}` refuses the save with those errors. For a rule that
/// depends on the row's state, such as a value that cannot change once
/// the row is final. On a multipart edit submission, any `upload_fields`
/// entry maps to the uploaded file's non-empty filename (and is absent
/// when no file was chosen), mirroring Starlette's `UploadFile.filename`.
#[derive(Clone)]
pub struct AdminEditValidator(Arc<EditRule>);

/// The closure behind an [`AdminEditValidator`].
type EditRule = dyn Fn(&AdminRow, &FormValues) -> IndexMap<String, String> + Send + Sync;

/// The closure behind an [`AdminReadonlyFieldsFor`].
type RowLock = dyn Fn(&AdminRow) -> Vec<String> + Send + Sync;

impl AdminEditValidator {
    /// Wrap `rule`.
    pub fn new(
        rule: impl Fn(&AdminRow, &FormValues) -> IndexMap<String, String> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(rule))
    }

    /// The errors `rule` finds in `form` for `row`.
    #[must_use]
    pub fn check(&self, row: &AdminRow, form: &FormValues) -> IndexMap<String, String> {
        (self.0)(row, form)
    }
}

impl fmt::Debug for AdminEditValidator {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AdminEditValidator(..)")
    }
}

/// The columns locked on one row's edit form, on top of
/// `readonly_fields`: Python's `ReadonlyFieldsFor`.
#[derive(Clone)]
pub struct AdminReadonlyFieldsFor(Arc<RowLock>);

impl AdminReadonlyFieldsFor {
    /// Wrap `lock`.
    pub fn new(lock: impl Fn(&AdminRow) -> Vec<String> + Send + Sync + 'static) -> Self {
        Self(Arc::new(lock))
    }

    /// The columns `lock` locks for `row`.
    #[must_use]
    pub fn locked(&self, row: &AdminRow) -> Vec<String> {
        (self.0)(row)
    }
}

impl fmt::Debug for AdminReadonlyFieldsFor {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("AdminReadonlyFieldsFor(..)")
    }
}

/// The options of [`AdminModel::new`]: Python's keyword arguments.
#[derive(Debug, Clone)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Python's keyword arguments, one flag per permission"
)]
pub struct AdminModelOptions {
    /// Columns of the list, in order; `None` lists every visible column.
    pub list_display: Option<Vec<String>>,
    /// Columns the list filters on.
    pub list_filter: Vec<String>,
    /// Columns the search box matches.
    pub search_fields: Vec<String>,
    /// Columns shown but never edited.
    pub readonly_fields: Vec<String>,
    /// Default order, `-` prefixed for descending; `None` is newest first.
    pub ordering: Option<String>,
    /// Rows per list page; below 1 reads as 1.
    pub page_size: i64,
    /// The column that names a row in URLs.
    pub identity_field: String,
    /// Singular label; derived from the model name when `None`.
    pub verbose_name: Option<String>,
    /// Plural label; derived from the singular when `None`.
    pub verbose_name_plural: Option<String>,
    /// Whether the column "+ New" form exists. Forced `false` by
    /// [`create_handler`](Self::create_handler), which replaces it.
    pub can_create: bool,
    /// Whether rows can be edited.
    pub can_edit: bool,
    /// Whether the CSV import page exists (it also needs `can_create`).
    /// Python's `can_import`.
    pub can_import: bool,
    /// Whether rows can be deleted.
    pub can_delete: bool,
    /// Whether the bulk activate/deactivate actions exist.
    pub can_toggle_active: bool,
    /// Columns never shown nor edited.
    pub exclude_fields: Vec<String>,
    /// Foreign-key columns rendered as HTMX autocomplete inputs instead of
    /// pre-loaded `<select>` dropdowns.
    pub autocomplete_fields: Vec<String>,
    /// How the list counts its rows.
    pub count_strategy: AdminCountStrategy,
    /// Related child models listed on the detail page.
    pub inlines: Vec<AdminInline>,
    /// Many-to-many relations edited as multi-selects on the forms.
    pub m2m_fields: Vec<AdminManyToMany>,
    /// IANA zone the panel reads and writes this model's datetimes in;
    /// the site's when `None`, UTC when neither sets one.
    pub display_timezone: Option<String>,
    /// Custom bulk actions, offered after the built-in ones.
    pub actions: Vec<AdminAction>,
    /// Columns rendered as a `<select>` of fixed `(value, label)` pairs,
    /// in order, although the column is plain text: Python's `choices`.
    /// The form shows the select, a submitted value outside the list is a
    /// field error, and a column also in `list_filter` gets the same
    /// select as its filter.
    pub choices: Vec<(String, Vec<(String, String)>)>,
    /// Checked on an edit submission with the stored row and the posted
    /// form; its errors refuse the save.
    pub validate_edit: Option<AdminEditValidator>,
    /// Called with the stored row when its edit form is drawn and when it
    /// is submitted; the columns it returns are locked for that row like
    /// `readonly_fields`: left out of the form, a posted value ignored.
    /// It covers the row's own edit form, not an inline formset.
    pub readonly_fields_for: Option<AdminReadonlyFieldsFor>,
    /// Show a "Duplicate" button on the detail page that opens the create
    /// form filled with the row's values, minus the identity, the unique,
    /// secret and audit columns. Needs `can_create`.
    pub can_duplicate: bool,
    /// List columns counting the child rows that reference each row
    /// ([`AdminRelatedCount`]), one `GROUP BY` query per page.
    pub related_counts: Vec<AdminRelatedCount>,
    /// Named list presets rendered as tabs above the list
    /// ([`AdminLens`]), each applying its filters and ordering through
    /// `?lens=<slug>`.
    pub lenses: Vec<AdminLens>,
    /// Columns the list's selection can set on every checked row at once
    /// ("Edit field"), validated like the edit form and written with one
    /// `UPDATE` rolled back when a row leaves the scope. Needs `can_edit`.
    pub bulk_edit_fields: Vec<String>,
    /// Columns that take a plaintext password in the form and store its
    /// bcrypt hash; hidden from every read surface.
    pub password_fields: Vec<String>,
    /// Policy the plaintext must pass; `None` is
    /// [`PasswordPolicy::default`].
    pub password_policy: Option<PasswordPolicy>,
    /// The audit table the detail page reads the row's change timeline
    /// from, and the restore form its previous values; the service writes
    /// it through its own audited repository. Python's `audit_model`.
    pub audit_model: Option<AdminAuditLog>,
    /// A create flow driven by a schema and a handler instead of the
    /// columns: "+ New" opens the schema's form. Python's `create_handler`.
    pub create_handler: Option<AdminCreateHandler>,
    /// String columns drawn as file inputs; the file goes to
    /// `upload_storage` and the column stores the returned key. Python's
    /// `upload_fields`.
    pub upload_fields: Vec<String>,
    /// Where the files of `upload_fields` go; required with them.
    pub upload_storage: Option<Arc<dyn UploadStorage>>,
    /// The MIME types an upload field takes
    /// (`{"receipt_key": ["application/pdf"]}`); a field left out takes
    /// any file. Python's `upload_accept`.
    pub upload_accept: IndexMap<String, Vec<String>>,
}

impl Default for AdminModelOptions {
    fn default() -> Self {
        Self {
            list_display: None,
            list_filter: Vec::new(),
            search_fields: Vec::new(),
            readonly_fields: Vec::new(),
            ordering: None,
            page_size: 25,
            identity_field: "id".to_owned(),
            verbose_name: None,
            verbose_name_plural: None,
            can_create: true,
            can_import: false,
            can_edit: true,
            can_delete: true,
            can_toggle_active: true,
            exclude_fields: Vec::new(),
            autocomplete_fields: Vec::new(),
            count_strategy: AdminCountStrategy::Exact,
            inlines: Vec::new(),
            m2m_fields: Vec::new(),
            display_timezone: None,
            actions: Vec::new(),
            choices: Vec::new(),
            validate_edit: None,
            readonly_fields_for: None,
            can_duplicate: false,
            related_counts: Vec::new(),
            lenses: Vec::new(),
            bulk_edit_fields: Vec::new(),
            password_fields: Vec::new(),
            password_policy: None,
            audit_model: None,
            create_handler: None,
            upload_fields: Vec::new(),
            upload_storage: None,
            upload_accept: IndexMap::new(),
        }
    }
}

/// One model registered in the panel: Python's `AdminModel`.
///
/// ```
/// # mod product {
/// #     use sea_orm::entity::prelude::*;
/// #     #[tempest_rust_sdk::db::model(name = "ProductModel")]
/// #     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
/// #     #[sea_orm(table_name = "products")]
/// #     pub struct Model { pub name: String }
/// #     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
/// #     pub enum Relation {}
/// # }
/// use tempest_rust_sdk::admin::{AdminModel, AdminModelOptions};
///
/// let admin = AdminModel::new::<product::Entity>(AdminModelOptions {
///     search_fields: vec!["name".to_owned()],
///     ..AdminModelOptions::default()
/// })
/// .expect("valid options");
/// assert_eq!(admin.get_verbose_name_plural(), "Products");
/// assert_eq!(admin.get_slug(), "products");
/// ```
#[derive(Clone)]
pub struct AdminModel {
    entity: Arc<dyn AdminEntity>,
    /// The options it was built with.
    pub options: AdminModelOptions,
    order_key: Option<String>,
    order_ascending: bool,
    display_zone: Option<DisplayZone>,
}

impl fmt::Debug for AdminModel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminModel")
            .field("model", &self.entity.model_name())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

/// `CamelCase` to `Title Case`: Python's `_humanize`.
fn humanize_class(value: &str) -> String {
    let mut out: String = String::with_capacity(value.len() + 4);
    let mut last: Option<char> = None;
    for character in value.replace('_', " ").chars() {
        if character.is_uppercase()
            && last.is_some_and(|previous| !previous.is_whitespace() && !previous.is_uppercase())
        {
            out.push(' ');
        }
        out.push(character);
        last = Some(character);
    }
    python_title(out.trim())
}

/// Python's `str.title()`: each run of letters starts upper, the rest lower.
pub(crate) fn python_title(value: &str) -> String {
    let mut out: String = String::with_capacity(value.len());
    let mut previous_cased: bool = false;
    for character in value.chars() {
        if previous_cased {
            out.extend(character.to_lowercase());
        } else {
            out.extend(character.to_uppercase());
        }
        previous_cased = character.is_alphabetic();
    }
    out
}

/// The English plural of a label: Python's `_pluralize_name`.
fn pluralize_name(name: &str) -> String {
    let lower: String = name.to_lowercase();
    let mut letters = lower.chars().rev();
    let last: Option<char> = letters.next();
    let before: Option<char> = letters.next();
    if last == Some('y') && before.is_some_and(|letter| !"aeiou".contains(letter)) {
        let mut stem: String = name.to_owned();
        stem.pop();
        return format!("{stem}ies");
    }
    if ["s", "x", "z", "ch", "sh"]
        .iter()
        .any(|end| lower.ends_with(end))
    {
        return format!("{name}es");
    }
    format!("{name}s")
}

/// Python's `_check_exclude_fields` for an audited model: a hidden column
/// the audit would still store by value is refused.
///
/// # Errors
///
/// [`AdminConfigError`] naming the unredacted columns.
fn check_audit_redaction(
    options: &AdminModelOptions,
    excluded: &BTreeSet<&str>,
    redacted: &BTreeSet<&'static str>,
    name: &str,
) -> Result<(), AdminConfigError> {
    let Some(audit) = &options.audit_model else {
        return Ok(());
    };
    let unredacted: Vec<&str> = excluded.difference(redacted).copied().collect();
    if unredacted.is_empty() {
        return Ok(());
    }
    Err(AdminConfigError(format!(
        "AdminModel `exclude_fields` hides {} on a model audited into {}, which would still store the value. List the columns in {name}.__audit_redact__ so the audit records the change without it.",
        unredacted.join(", "),
        audit.model_name()
    )))
}

/// Refuse the form options that contradict the model: `password_fields`
/// on an unknown column or with `can_import`, `can_duplicate` without
/// `can_create`, and
/// `choices` on an unknown column or without values.
///
/// # Errors
///
/// [`AdminConfigError`] with the Python message of the first problem.
fn check_form_options(
    options: &AdminModelOptions,
    known: &BTreeSet<&str>,
    name: &str,
) -> Result<(), AdminConfigError> {
    let mut unknown: Vec<&str> = options
        .password_fields
        .iter()
        .map(String::as_str)
        .filter(|field| !known.contains(field))
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(AdminConfigError(format!(
            "AdminModel `password_fields` names columns {name} does not have: {}",
            unknown.join(", ")
        )));
    }
    if !options.password_fields.is_empty() && options.can_import {
        return Err(AdminConfigError(
            "AdminModel cannot combine `password_fields` with `can_import=True`: hashing a plaintext column read from a file is a separate decision, and the importer would post rows with no password at all. Import without the password column and set it per row, or set can_import=False.".to_owned(),
        ));
    }
    if options.can_duplicate && !options.can_create {
        return Err(AdminConfigError(format!(
            "AdminModel for {name}: `can_duplicate` opens the column create form, so it needs can_create=True and no create_handler."
        )));
    }
    for (key, pairs) in &options.choices {
        if !known.contains(key.as_str()) {
            return Err(AdminConfigError(format!(
                "AdminModel `choices` names {}, which is not a column of {name}",
                crate::python::repr_str(key)
            )));
        }
        if pairs.is_empty() {
            return Err(AdminConfigError(
                "AdminModel `choices` entries need at least one value".to_owned(),
            ));
        }
    }
    Ok(())
}

/// Refuse a related count whose column does not point at this table, or
/// two counts on the same column: Python's `_check_related_counts`.
///
/// # Errors
///
/// [`AdminConfigError`] with the Python message of the first problem.
fn check_related_counts(
    options: &AdminModelOptions,
    table: &str,
    name: &str,
) -> Result<(), AdminConfigError> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for related in &options.related_counts {
        if related.target().table != table {
            return Err(AdminConfigError(format!(
                "RelatedCount {}.{} references {}, not {} of {name}",
                related.model_name(),
                related.fk_field(),
                crate::python::repr_str(&related.target().table),
                crate::python::repr_str(table)
            )));
        }
        if !seen.insert(related.key()) {
            return Err(AdminConfigError(format!(
                "AdminModel `related_counts` names {}.{} twice",
                related.model_name(),
                related.fk_field()
            )));
        }
    }
    Ok(())
}

/// Refuse a lens filter key the repository would refuse on every request:
/// Python's lens branch of `_check_filter_keys`.
///
/// The `start_in` / `end_in` range keys are repository sugar, not
/// columns, so a lens may carry them unchecked.
///
/// # Errors
///
/// [`AdminConfigError`] naming the lens and its unknown keys, sorted.
fn check_lenses(
    options: &AdminModelOptions,
    known: &BTreeSet<&str>,
    name: &str,
) -> Result<(), AdminConfigError> {
    for lens in &options.lenses {
        let mut unknown: Vec<&str> = lens
            .filters
            .keys()
            .map(String::as_str)
            .filter(|key| !matches!(*key, "start_in" | "end_in"))
            .filter(|key| {
                let (base, operator) = key
                    .rsplit_once("__")
                    .map_or((*key, None), |(base, operator)| (base, Some(operator)));
                operator.is_some_and(|operator| !FILTER_OPERATORS.contains(&operator))
                    || !known.contains(base)
            })
            .collect();
        unknown.sort_unstable();
        if !unknown.is_empty() {
            return Err(AdminConfigError(format!(
                "AdminModel lens {} filters on keys {name} cannot resolve: {}",
                crate::python::repr_str(&lens.name),
                unknown.join(", ")
            )));
        }
    }
    Ok(())
}

/// Refuse `upload_fields` without a storage and an `upload_accept` entry
/// for a field that is not an upload.
fn check_uploads(options: &AdminModelOptions) -> Result<(), AdminConfigError> {
    if !options.upload_fields.is_empty() && options.upload_storage.is_none() {
        return Err(AdminConfigError(
            "AdminModel `upload_fields` requires an `upload_storage` (e.g. LocalUploadStorage / S3UploadStorage).".to_owned(),
        ));
    }
    let mut stray: Vec<&str> = options
        .upload_accept
        .keys()
        .map(String::as_str)
        .filter(|field| !options.upload_fields.iter().any(|upload| upload == field))
        .collect();
    stray.sort_unstable();
    if stray.is_empty() {
        return Ok(());
    }
    Err(AdminConfigError(format!(
        "AdminModel `upload_accept` names fields that are not `upload_fields`: {}",
        stray.join(", ")
    )))
}

impl AdminModel {
    /// Register the `SeaORM` entity `E` with `options`.
    ///
    /// # Errors
    ///
    /// [`AdminConfigError`] when `list_filter` or `search_fields` name a
    /// field `E` cannot filter on, `exclude_fields` a column it does not
    /// have.
    pub fn new<E>(options: AdminModelOptions) -> Result<Self, AdminConfigError>
    where
        E: TempestModel + 'static,
        E::Model: IntoActiveModel<E::ActiveModel> + Send + Sync,
        E::ActiveModel: ActiveModelTrait<Entity = E> + ActiveModelBehavior + Send,
    {
        Self::from_entity(Arc::new(EntityAdapter::<E>::new()), options)
    }

    /// Register any [`AdminEntity`] with `options`.
    ///
    /// # Errors
    ///
    /// As [`new`](Self::new).
    pub fn from_entity(
        entity: Arc<dyn AdminEntity>,
        mut options: AdminModelOptions,
    ) -> Result<Self, AdminConfigError> {
        if options.create_handler.is_some() {
            options.can_create = false;
        }
        let known: BTreeSet<&str> = entity
            .columns()
            .iter()
            .map(|column| column.name.as_str())
            .collect();
        let name: &str = entity.model_name();
        for (option, fields) in [
            ("list_filter", &options.list_filter),
            ("search_fields", &options.search_fields),
        ] {
            let mut unknown: Vec<&str> = fields
                .iter()
                .map(String::as_str)
                .filter(|field| !known.contains(field))
                .collect();
            unknown.sort_unstable();
            if !unknown.is_empty() {
                return Err(AdminConfigError(format!(
                    "AdminModel `{option}` names fields {name} cannot filter on: {}",
                    unknown.join(", ")
                )));
            }
        }
        let mut unknown: Vec<&str> = options
            .exclude_fields
            .iter()
            .map(String::as_str)
            .filter(|field| !known.contains(field))
            .collect();
        unknown.sort_unstable();
        if !unknown.is_empty() {
            return Err(AdminConfigError(format!(
                "AdminModel `exclude_fields` names columns {name} does not have: {}",
                unknown.join(", ")
            )));
        }
        check_form_options(&options, &known, name)?;
        check_related_counts(&options, &entity.table_name(), name)?;
        check_lenses(&options, &known, name)?;
        let excluded: BTreeSet<&str> = options.exclude_fields.iter().map(String::as_str).collect();
        let mut autocomplete_clash: Vec<&str> = options
            .autocomplete_fields
            .iter()
            .map(String::as_str)
            .filter(|field| excluded.contains(field))
            .collect();
        autocomplete_clash.sort_unstable();
        autocomplete_clash.dedup();
        if !autocomplete_clash.is_empty() {
            return Err(AdminConfigError(format!(
                "AdminModel `exclude_fields` hides {}, which `autocomplete_fields` on {name} also names. Drop it from one of the two.",
                autocomplete_clash.join(", ")
            )));
        }
        check_audit_redaction(&options, &excluded, &entity.audit_redacted(), name)?;
        let (order_key, order_ascending) = match options.ordering.as_deref() {
            None => (None, true),
            Some(descending) if descending.starts_with('-') => {
                (Some(descending[1..].to_owned()), false)
            }
            Some(ascending) => (Some(ascending.to_owned()), true),
        };
        let mut action_names: BTreeSet<&str> = BTreeSet::new();
        for action in &options.actions {
            if !action_names.insert(action.name.as_str()) {
                return Err(AdminConfigError(format!(
                    "Duplicate admin action name {} on {name}",
                    crate::python::repr_str(&action.name)
                )));
            }
        }
        check_uploads(&options)?;
        let display_zone: Option<DisplayZone> = match options.display_timezone.as_deref() {
            None => None,
            Some(zone) => Some(DisplayZone::resolve(zone).ok_or_else(|| {
                AdminConfigError(format!(
                    "AdminModel `display_timezone` {} is not a zone this host's tz database knows",
                    crate::python::repr_str(zone)
                ))
            })?),
        };
        let admin: Self = Self {
            entity,
            options,
            order_key,
            order_ascending,
            display_zone,
        };
        admin.check_bulk_edit_fields()?;
        Ok(admin)
    }

    /// The fixed `(value, label)` pairs of `name`, when `choices` lists it.
    #[must_use]
    pub fn choices_for(&self, name: &str) -> Option<&[(String, String)]> {
        self.options
            .choices
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, pairs)| pairs.as_slice())
    }

    /// The custom action `name`: Python's `get_action`.
    #[must_use]
    pub fn get_action(&self, name: &str) -> Option<&AdminAction> {
        self.options
            .actions
            .iter()
            .find(|action| action.name == name)
    }

    /// The zone datetimes are shown and read in, `None` for UTC.
    pub(crate) const fn display_zone(&self) -> Option<&DisplayZone> {
        self.display_zone.as_ref()
    }

    /// Take the site's zone when the model declares none: the inheritance
    /// of Python's `AdminSite.register`.
    pub(crate) fn inherit_display_zone(&mut self, zone: &DisplayZone) {
        if self.display_zone.is_none() {
            self.options.display_timezone = Some(zone.name.clone());
            self.display_zone = Some(zone.clone());
        }
    }

    /// The reads and writes of the model.
    #[must_use]
    pub fn entity(&self) -> &dyn AdminEntity {
        self.entity.as_ref()
    }

    /// Refuse a `bulk_edit_fields` entry the edit form would not take:
    /// Python's `_check_bulk_edit_fields`.
    fn check_bulk_edit_fields(&self) -> Result<(), AdminConfigError> {
        if self.options.bulk_edit_fields.is_empty() {
            return Ok(());
        }
        let name: &str = self.entity.model_name();
        if !self.options.can_edit {
            return Err(AdminConfigError(format!(
                "AdminModel for {name}: `bulk_edit_fields` needs can_edit=True"
            )));
        }
        let editable: Vec<String> = self.editable_field_names(false);
        let mut refused: Vec<&str> = self
            .options
            .bulk_edit_fields
            .iter()
            .filter(|field| {
                !editable.contains(field)
                    || self.options.upload_fields.contains(field)
                    || self.options.password_fields.contains(field)
            })
            .map(String::as_str)
            .collect();
        refused.sort_unstable();
        if refused.is_empty() {
            return Ok(());
        }
        Err(AdminConfigError(format!(
            "AdminModel `bulk_edit_fields` names {}, which {name}'s edit form does not take as a plain column (not editable, an upload or a password field)",
            refused.join(", ")
        )))
    }

    /// The policy a `password_fields` plaintext must pass.
    #[must_use]
    pub fn password_policy(&self) -> PasswordPolicy {
        self.options.password_policy.unwrap_or_default()
    }

    /// The lens whose [`slug`](AdminLens::slug) is `slug`: Python's
    /// `get_lens`.
    #[must_use]
    pub fn get_lens(&self, slug: &str) -> Option<&AdminLens> {
        self.options.lenses.iter().find(|lens| lens.slug() == slug)
    }

    /// The default order column, `None` for newest first.
    #[must_use]
    pub fn order_key(&self) -> Option<&str> {
        self.order_key.as_deref()
    }

    /// Direction of [`order_key`](Self::order_key).
    #[must_use]
    pub const fn order_ascending(&self) -> bool {
        self.order_ascending
    }

    /// Singular label: Python's `get_verbose_name`.
    #[must_use]
    pub fn get_verbose_name(&self) -> String {
        self.options
            .verbose_name
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| {
                let class: &str = self.entity.model_name();
                humanize_class(class.strip_suffix("Model").unwrap_or(class))
            })
    }

    /// Plural label: Python's `get_verbose_name_plural`.
    #[must_use]
    pub fn get_verbose_name_plural(&self) -> String {
        self.options
            .verbose_name_plural
            .clone()
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| pluralize_name(&self.get_verbose_name()))
    }

    /// The URL slug, the table name: Python's `get_slug`.
    #[must_use]
    pub fn get_slug(&self) -> String {
        self.entity.table_name()
    }

    /// Every column name, in Python's mapper order.
    #[must_use]
    pub fn column_names(&self) -> Vec<String> {
        self.entity
            .columns()
            .iter()
            .map(|column| column.name.clone())
            .collect()
    }

    /// The column `name`.
    #[must_use]
    pub fn column(&self, name: &str) -> Option<&AdminColumn> {
        self.entity
            .columns()
            .iter()
            .find(|column| column.name == name)
    }

    /// Columns never shown: Python's `hidden_field_names`.
    #[must_use]
    pub fn hidden_field_names(&self) -> BTreeSet<String> {
        let mut hidden: BTreeSet<String> = BTreeSet::from(["hashed_password".to_owned()]);
        hidden.extend(
            self.entity
                .secret_columns()
                .iter()
                .map(|name| (*name).to_owned()),
        );
        hidden.extend(self.options.password_fields.iter().cloned());
        hidden.extend(self.options.exclude_fields.iter().cloned());
        hidden
    }

    /// The list's columns: Python's `resolved_list_display`.
    #[must_use]
    pub fn resolved_list_display(&self) -> Vec<String> {
        let hidden: BTreeSet<String> = self.hidden_field_names();
        self.options
            .list_display
            .clone()
            .unwrap_or_else(|| self.column_names())
            .into_iter()
            .filter(|name| !hidden.contains(name))
            .collect()
    }

    /// Secret columns a create form must still fill (not null, no
    /// default): Python's `insertable_secret_names`.
    fn insertable_secret_names(&self) -> BTreeSet<String> {
        self.entity
            .secret_columns()
            .iter()
            .filter(|name| {
                !self
                    .options
                    .exclude_fields
                    .iter()
                    .any(|excluded| excluded == *name)
            })
            .filter(|name| {
                self.column(name)
                    .is_some_and(|column| !column.is_optional())
            })
            .map(|name| (*name).to_owned())
            .collect()
    }

    /// The columns a form edits: Python's `editable_field_names`. A create
    /// form (`creating`) also fills the secrets the row cannot go without.
    #[must_use]
    pub fn editable_field_names(&self, creating: bool) -> Vec<String> {
        self.editable_names(creating, &self.options.readonly_fields)
    }

    /// The columns locked on `row`'s edit form: Python's
    /// `readonly_field_names_for`, `readonly_fields` plus what
    /// `readonly_fields_for` returns for it.
    #[must_use]
    pub fn readonly_field_names_for(&self, row: &AdminRow) -> Vec<String> {
        let mut names: Vec<String> = self.options.readonly_fields.clone();
        if let Some(lock) = &self.options.readonly_fields_for {
            for name in lock.locked(row) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    /// The columns `row`'s edit form edits: Python's
    /// `editable_field_names(instance=row)`.
    #[must_use]
    pub fn editable_field_names_for(&self, row: &AdminRow) -> Vec<String> {
        self.editable_names(false, &self.readonly_field_names_for(row))
    }

    fn editable_names(&self, creating: bool, locked: &[String]) -> Vec<String> {
        let mut secrets: BTreeSet<String> = self
            .entity
            .secret_columns()
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        if creating {
            for insertable in self.insertable_secret_names() {
                secrets.remove(&insertable);
            }
        }
        let mut skip: BTreeSet<String> = locked.iter().cloned().collect();
        skip.extend(
            ["id", "created_at", "updated_at", "hashed_password"]
                .iter()
                .map(|name| (*name).to_owned()),
        );
        skip.extend(secrets);
        for password in &self.options.password_fields {
            skip.remove(password);
        }
        skip.extend(self.options.exclude_fields.iter().cloned());
        self.column_names()
            .into_iter()
            .filter(|name| !skip.contains(name))
            .collect()
    }

    /// The columns the list sorts by: Python's `_sortable_columns`.
    #[must_use]
    pub fn sortable_columns(&self) -> Vec<String> {
        let real: Vec<String> = self.column_names();
        self.resolved_list_display()
            .into_iter()
            .filter(|name| real.contains(name))
            .collect()
    }

    /// Whether "+ New" exists, the column form or the `create_handler`:
    /// Python's `creates`.
    #[must_use]
    pub const fn creates(&self) -> bool {
        self.options.can_create || self.options.create_handler.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{humanize_class, pluralize_name};

    #[test]
    fn class_names_read_as_python_labels() {
        assert_eq!(humanize_class("ContractProduct"), "Contract Product");
        assert_eq!(humanize_class("HTTPLog"), "Httplog");
        assert_eq!(pluralize_name("Category"), "Categories");
        assert_eq!(pluralize_name("Day"), "Days");
        assert_eq!(pluralize_name("Box"), "Boxes");
    }
}
