//! Custom admin actions: user-defined bulk operations on the selected rows,
//! the port of `tempest_fastapi_sdk.admin.actions`.
//!
//! The panel ships activate, deactivate and delete. Anything else ("send
//! a welcome email", "mark as shipped") is an [`AdminAction`] registered
//! with `AdminModelOptions::actions`: an async handler that receives the
//! selected ids and a database transaction, and returns an optional
//! [`AdminActionResult`] whose message is flashed on the list. One built
//! with [`AdminAction::with_schema`] first asks the operator for input on
//! a form generated from a [`Schema`](crate::schemas::Schema).

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use sea_orm::DatabaseTransaction;

use indexmap::IndexMap;

use super::forms::FormValues;
use super::schema_form::parse_schema_submission;
use super::value::AdminValue;
use crate::core::UuidFactory;
use crate::exceptions::AppError;
use crate::schemas::input::{SchemaField, SchemaFields};

/// What a custom action handler returns: an optional result, or an error
/// that rolls the transaction back.
pub type AdminActionOutcome = Result<Option<AdminActionResult>, AppError>;

/// The future an [`AdminActionHandler`] returns.
pub type AdminActionFuture = Pin<Box<dyn Future<Output = AdminActionOutcome> + Send>>;

/// The async function behind a custom action: Python's `ActionHandler`.
pub type AdminActionHandler = Arc<dyn Fn(AdminActionContext) -> AdminActionFuture + Send + Sync>;

/// Everything a custom action handler needs: Python's
/// `AdminActionContext`.
///
/// The handler runs inside [`txn`](Self::txn). The panel commits it when
/// the handler returns `Ok` and rolls it back on `Err`; a handler that
/// keeps a clone of the `Arc` past its future cannot be committed, and the
/// panel answers `500` after rolling back.
#[derive(Clone)]
pub struct AdminActionContext {
    /// Identity values of the selected rows the operator may reach.
    pub ids: Vec<AdminValue>,
    /// The transaction to change rows in.
    pub txn: Arc<DatabaseTransaction>,
    /// Identifier of the signed-in admin principal.
    pub principal_id: String,
    /// The panel's clock when the action started: the `updated_at` a write
    /// stamps, as the repository's `utcnow` does in Python.
    pub now: DateTime<Utc>,
    /// Mints row ids the way the panel does (the router's
    /// `uuid_factory`), so a handler's inserts follow the same source.
    pub uuid_factory: UuidFactory,
}

impl fmt::Debug for AdminActionContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminActionContext")
            .field("ids", &self.ids)
            .field("principal_id", &self.principal_id)
            .field("now", &self.now)
            .finish_non_exhaustive()
    }
}

/// A value the operator must see exactly once, such as a new API key:
/// Python's `AdminSecret`. `Debug` leaves the value out.
#[derive(Clone, PartialEq, Eq)]
pub struct AdminSecret {
    /// What the value is (`"API key for ana@example.com"`).
    pub label: String,
    /// The secret itself, in plaintext.
    pub value: String,
}

impl fmt::Debug for AdminSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminSecret")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

/// The outcome of a custom action: Python's `AdminActionResult`.
///
/// Without [`secrets`](Self::secrets) the message is flashed on the list
/// through the redirect's query string. With them, the action's own `POST`
/// answers a page that shows the message and each secret once, sent with
/// `Cache-Control: no-store` and `Referrer-Policy: no-referrer`, after the
/// transaction is committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminActionResult {
    /// Human-readable result shown to the operator.
    pub message: String,
    /// Banner style: `success`, `error` or `warning`.
    pub category: String,
    /// Values to reveal once.
    pub secrets: Vec<AdminSecret>,
}

impl AdminActionResult {
    /// A `success` result with `message` and no secrets.
    ///
    /// ```
    /// use tempest_rust_sdk::admin::AdminActionResult;
    ///
    /// let result = AdminActionResult::new("Sent 3 emails.");
    /// assert_eq!(result.category, "success");
    /// ```
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            category: "success".to_owned(),
            secrets: Vec::new(),
        }
    }

    /// The same result with banner style `category`.
    #[must_use]
    pub fn with_category(mut self, category: impl Into<String>) -> Self {
        self.category = category.into();
        self
    }

    /// The same result revealing `secrets` once.
    #[must_use]
    pub fn with_secrets(mut self, secrets: Vec<AdminSecret>) -> Self {
        self.secrets = secrets;
        self
    }
}

/// A registered custom action: Python's `AdminAction` built by the
/// `admin_action` decorator.
#[derive(Clone)]
pub struct AdminAction {
    /// Stable identifier, the submitted form value; unique per model.
    pub name: String,
    /// Text of the bulk-action menu entry.
    pub label: String,
    /// Marks the action destructive: a stronger confirm prompt.
    pub dangerous: bool,
    handler: Handler,
}

/// A validated input, type-erased until the handler takes it back.
pub(crate) type ActionInput = Box<dyn Any + Send>;

/// What validating a submitted input form gives: the input, or field name
/// to message.
pub(crate) type ParsedInput = Result<Result<ActionInput, IndexMap<String, String>>, AppError>;

/// The handler behind an action: Python's `ActionHandler`, or the
/// `SchemaActionHandler` of one declared with `schema=`.
#[derive(Clone)]
enum Handler {
    Plain(AdminActionHandler),
    Input(SchemaHandler),
}

/// A handler that takes a validated schema first: Python's
/// `SchemaActionHandler` and `CreateHandlerFunc`, with the schema type
/// erased behind its fields, its parse and a downcast.
#[derive(Clone)]
pub(crate) struct SchemaHandler {
    fields: fn() -> Vec<SchemaField>,
    parse: fn(&[SchemaField], &FormValues) -> ParsedInput,
    run: Arc<dyn Fn(ActionInput, AdminActionContext) -> AdminActionFuture + Send + Sync>,
}

impl SchemaHandler {
    /// Erase `S` from `handler`.
    fn new<S, F, Fut>(handler: F) -> Self
    where
        S: SchemaFields + Send + 'static,
        F: Fn(S, AdminActionContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = AdminActionOutcome> + Send + 'static,
    {
        let run = move |input: ActionInput, context: AdminActionContext| -> AdminActionFuture {
            match input.downcast::<S>() {
                Ok(input) => Box::pin(handler(*input, context)),
                Err(_) => Box::pin(async { Err(AppError::default()) }),
            }
        };
        Self {
            fields: S::fields,
            parse: parse_boxed::<S>,
            run: Arc::new(run),
        }
    }

    /// The schema's fields.
    pub(crate) fn fields(&self) -> Vec<SchemaField> {
        (self.fields)()
    }

    /// Validate a submitted form against the schema.
    pub(crate) fn parse(&self, form: &FormValues) -> ParsedInput {
        (self.parse)(&self.fields(), form)
    }

    /// Run the handler on a validated input.
    pub(crate) fn call(
        &self,
        input: ActionInput,
        context: AdminActionContext,
    ) -> AdminActionFuture {
        (self.run)(input, context)
    }
}

/// A create flow driven by a schema and a handler instead of the columns:
/// Python's `AdminCreateHandler`, set as `AdminModelOptions::create_handler`.
///
/// Some rows are born from a service rather than typed in (an API key
/// minted and shown once). The list's "+ New" opens a form generated from
/// the schema; on a valid submission the panel calls the handler with an
/// [`AdminActionContext`] whose `ids` is empty, and answers as a custom
/// action does: the flash, or the secrets once. An `Err` re-renders the
/// form with its message.
#[derive(Clone)]
pub struct AdminCreateHandler {
    /// Text of the "+ New" button and the form heading; `None` uses
    /// `New <verbose name>`.
    pub label: Option<String>,
    handler: SchemaHandler,
}

impl fmt::Debug for AdminCreateHandler {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminCreateHandler")
            .field("label", &self.label)
            .finish_non_exhaustive()
    }
}

impl AdminCreateHandler {
    /// The create flow asking for an `S` and running `handler` on it.
    ///
    /// ```
    /// use tempest_rust_sdk::Schema;
    /// use tempest_rust_sdk::admin::{AdminActionResult, AdminCreateHandler, AdminSecret};
    ///
    /// #[derive(Schema)]
    /// struct NewKey {
    ///     name: String,
    /// }
    ///
    /// let handler = AdminCreateHandler::new(|input: NewKey, _ctx| async move {
    ///     let secret = AdminSecret {
    ///         label: input.name,
    ///         value: "sk-123".to_owned(),
    ///     };
    ///     Ok(Some(AdminActionResult::new("Key created.").with_secrets(vec![secret])))
    /// })
    /// .with_label("New key");
    /// assert_eq!(handler.input_fields().len(), 1);
    /// ```
    pub fn new<S, F, Fut>(handler: F) -> Self
    where
        S: SchemaFields + Send + 'static,
        F: Fn(S, AdminActionContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = AdminActionOutcome> + Send + 'static,
    {
        Self {
            label: None,
            handler: SchemaHandler::new(handler),
        }
    }

    /// The same flow with `label` on the button and the heading.
    #[must_use]
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// The fields of the form.
    #[must_use]
    pub fn input_fields(&self) -> Vec<SchemaField> {
        self.handler.fields()
    }

    /// The type-erased handler.
    pub(crate) const fn schema_handler(&self) -> &SchemaHandler {
        &self.handler
    }
}

/// [`parse_schema_submission`] with the result boxed.
fn parse_boxed<S: SchemaFields + Send + 'static>(
    fields: &[SchemaField],
    form: &FormValues,
) -> ParsedInput {
    Ok(parse_schema_submission::<S>(fields, form)?.map(|data| Box::new(data) as ActionInput))
}

impl fmt::Debug for AdminAction {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AdminAction")
            .field("name", &self.name)
            .field("label", &self.label)
            .field("dangerous", &self.dangerous)
            .finish_non_exhaustive()
    }
}

impl AdminAction {
    /// The action `name`, shown as `label`, running `handler`.
    ///
    /// ```
    /// use tempest_rust_sdk::admin::{AdminAction, AdminActionResult};
    ///
    /// let action = AdminAction::new("archive", "Archive", |ctx| async move {
    ///     Ok(Some(AdminActionResult::new(format!("Archived {}.", ctx.ids.len()))))
    /// });
    /// assert_eq!(action.name, "archive");
    /// ```
    pub fn new<F, Fut>(name: impl Into<String>, label: impl Into<String>, handler: F) -> Self
    where
        F: Fn(AdminActionContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = AdminActionOutcome> + Send + 'static,
    {
        Self {
            name: name.into(),
            label: label.into(),
            dangerous: false,
            handler: Handler::Plain(Arc::new(move |context| Box::pin(handler(context)))),
        }
    }

    /// The action `name`, shown as `label`, that asks for an `S` first:
    /// Python's `admin_action(schema=...)`.
    ///
    /// Picking it on the list opens a form generated from `S` with the
    /// selection carried along; `handler` runs only on a valid submission.
    /// An invalid one re-renders the form with `400`, and an `Err` from
    /// the handler rolls back and re-renders it with the message. The form
    /// carries a single-use nonce, so resubmitting it does not run the
    /// action again.
    ///
    /// ```
    /// use tempest_rust_sdk::Schema;
    /// use tempest_rust_sdk::admin::{AdminAction, AdminActionResult};
    ///
    /// #[derive(Schema)]
    /// struct Reason {
    ///     #[schema(title = "Why", min_length = 3)]
    ///     reason: String,
    /// }
    ///
    /// let action = AdminAction::with_schema("refund", "Refund", |input: Reason, ctx| async move {
    ///     Ok(Some(AdminActionResult::new(format!("{}: {}", ctx.ids.len(), input.reason))))
    /// });
    /// assert!(action.input_fields().is_some());
    /// ```
    pub fn with_schema<S, F, Fut>(
        name: impl Into<String>,
        label: impl Into<String>,
        handler: F,
    ) -> Self
    where
        S: SchemaFields + Send + 'static,
        F: Fn(S, AdminActionContext) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = AdminActionOutcome> + Send + 'static,
    {
        Self {
            name: name.into(),
            label: label.into(),
            dangerous: false,
            handler: Handler::Input(SchemaHandler::new(handler)),
        }
    }

    /// The fields of the input form, or `None` for an action that runs
    /// straight from the list.
    #[must_use]
    pub fn input_fields(&self) -> Option<Vec<SchemaField>> {
        match &self.handler {
            Handler::Plain(_) => None,
            Handler::Input(handler) => Some(handler.fields()),
        }
    }

    /// Validate a submitted input form; `None` for an action without one.
    pub(crate) fn parse_input(&self, form: &FormValues) -> Option<ParsedInput> {
        match &self.handler {
            Handler::Plain(_) => None,
            Handler::Input(handler) => Some(handler.parse(form)),
        }
    }

    /// The same action flagged destructive.
    #[must_use]
    pub const fn dangerous(mut self) -> Self {
        self.dangerous = true;
        self
    }

    /// Run the handler on `context`, with the validated `input` of an
    /// action declared with a schema.
    pub(crate) fn call(
        &self,
        input: Option<ActionInput>,
        context: AdminActionContext,
    ) -> AdminActionFuture {
        match (&self.handler, input) {
            (Handler::Plain(handler), _) => handler(context),
            (Handler::Input(handler), Some(input)) => handler.call(input, context),
            (Handler::Input(_), None) => Box::pin(async { Err(AppError::default()) }),
        }
    }
}

/// Decides whether `principal` may see and run the custom `action` of
/// `admin`: Python's `AdminActionPolicy`. With one, a custom action needs
/// `View` and the policy's approval; without, `Edit` on the model.
pub type AdminActionPolicy<P> =
    Arc<dyn Fn(&P, &super::config::AdminModel, &AdminAction) -> bool + Send + Sync>;
