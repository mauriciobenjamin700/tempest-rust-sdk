//! Admin actions that simulate Mercado Pago moves on a service's charges:
//! the port of `tempest_fastapi_sdk.admin.mercado_pago_simulation`.
//!
//! A developer or QA marks pending rows and clicks "Simular pagamento": the
//! order moves on the simulator and the signed webhook reaches the service's
//! own route, which confirms the purchase as in production.
//!
//! A [`MercadoPagoSimulator`] cannot be built outside `ENV=development` and
//! `ENV=test`, so the actions cannot exist in production either.

use std::collections::{HashMap, HashSet};
use std::fmt;

use sea_orm::{ColumnTrait, ModelTrait, QueryFilter};
use uuid::Uuid;

use super::actions::{AdminAction, AdminActionContext, AdminActionResult};
use super::column::admin_value;
use super::config::AdminConfigError;
use super::value::AdminValue;
use crate::db::TempestModel;
use crate::db::repository::column_named;
use crate::exceptions::AppError;
use crate::integrations::payment::adapters::{MercadoPagoSimulationError, MercadoPagoSimulator};
use crate::python::repr_str;
use crate::testing::fakes::MercadoPagoTransition;

/// The moves offered when the caller names none.
pub const DEFAULT_SIMULATION_TRANSITIONS: [MercadoPagoTransition; 3] = [
    MercadoPagoTransition::Pay,
    MercadoPagoTransition::Expire,
    MercadoPagoTransition::Refund,
];

/// Label of each move in the panel's action menu.
pub const SIMULATION_ACTION_LABELS: [(MercadoPagoTransition, &str); 6] = [
    (MercadoPagoTransition::Pay, "Simular pagamento"),
    (MercadoPagoTransition::Expire, "Simular expiração"),
    (MercadoPagoTransition::Fail, "Simular falha"),
    (MercadoPagoTransition::Cancel, "Simular cancelamento"),
    (MercadoPagoTransition::Capture, "Simular captura"),
    (MercadoPagoTransition::Refund, "Simular estorno"),
];

/// Moves the panel confirms with the destructive prompt.
pub const DANGEROUS_TRANSITIONS: [MercadoPagoTransition; 1] = [MercadoPagoTransition::Refund];

/// Prefix of each action's name; the move follows
/// (`simulate_mercado_pago_pay`).
pub const SIMULATION_ACTION_PREFIX: &str = "simulate_mercado_pago_";

/// The keyword arguments of [`mercado_pago_simulation_actions`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MercadoPagoSimulationActionsOptions {
    /// The column holding the order's `external_reference`, the reference
    /// the service sent on create, or the order id. `correlation_id` by
    /// default.
    pub reference_field: String,
    /// The moves to offer, in menu order.
    pub transitions: Vec<MercadoPagoTransition>,
    /// Menu labels by move, over [`SIMULATION_ACTION_LABELS`].
    pub labels: Vec<(MercadoPagoTransition, String)>,
}

impl Default for MercadoPagoSimulationActionsOptions {
    fn default() -> Self {
        Self {
            reference_field: "correlation_id".to_owned(),
            transitions: DEFAULT_SIMULATION_TRANSITIONS.to_vec(),
            labels: Vec::new(),
        }
    }
}

/// The references of the selected rows, in the order they were selected.
async fn references<E: TempestModel>(
    ctx: &AdminActionContext,
    column: E::Column,
) -> Result<Vec<String>, AppError> {
    let ids: Vec<Uuid> = ctx
        .ids
        .iter()
        .filter_map(|id| match id {
            AdminValue::Uuid(id) => Some(*id),
            _ => None,
        })
        .collect();
    let id_column: E::Column = <E as TempestModel>::id_column();
    let rows: Vec<E::Model> = E::find()
        .filter(id_column.is_in(ids.clone()))
        .all(ctx.txn.as_ref())
        .await
        .map_err(AppError::from)?;
    let by_id: HashMap<String, String> = rows
        .iter()
        .map(|row| {
            let text = |column: E::Column| admin_value(row.get(column)).python_str();
            (text(id_column), text(column))
        })
        .collect();
    Ok(ids
        .iter()
        .filter_map(|id| by_id.get(&id.to_string()).cloned())
        .collect())
}

/// What each row gave, as the operator reads it.
#[derive(Default)]
struct Report {
    delivered: Vec<String>,
    problems: Vec<String>,
}

impl Report {
    fn into_result(self, label: &str) -> AdminActionResult {
        let mut message: String = format!("{label}: {} entregue(s)", self.delivered.len());
        if !self.delivered.is_empty() {
            message.push_str(" — ");
            message.push_str(&self.delivered.join(", "));
        }
        if self.problems.is_empty() {
            message.push('.');
            return AdminActionResult::new(message);
        }
        message.push_str("; falharam — ");
        message.push_str(&self.problems.join("; "));
        AdminActionResult::new(message).with_category("error")
    }
}

/// Move the rows one at a time: a failure on one does not stop the others.
async fn simulate(
    simulator: &MercadoPagoSimulator,
    transition: MercadoPagoTransition,
    references: &[String],
) -> Report {
    let mut report: Report = Report::default();
    for reference in references {
        let problem: String = match simulator.apply(reference, transition, None).await {
            Ok(result) if (200..300).contains(&result.delivery.status_code) => {
                let status = result
                    .order
                    .get("status")
                    .and_then(|status| status.as_str());
                report
                    .delivered
                    .push(format!("{reference} ({})", status.unwrap_or("None")));
                continue;
            }
            Ok(result) => format!("webhook respondeu {}", result.delivery.status_code),
            Err(MercadoPagoSimulationError::UnknownOrder(_)) => {
                "pedido não encontrado no simulador".to_owned()
            }
            Err(MercadoPagoSimulationError::Refused(error)) => error,
            Err(error) => {
                tracing::warn!(%error, reference, "simulation failed");
                format!("simulador indisponível ({error})")
            }
        };
        report.problems.push(format!("{reference}: {problem}"));
    }
    report
}

/// One admin action per Mercado Pago move, for the
/// [`AdminModel`](super::AdminModel) of the service's charge table: Python's
/// `mercado_pago_simulation_actions`.
///
/// Each action reads the reference column of every selected row and calls
/// [`MercadoPagoSimulator::apply`] with it. "Simular estorno" is
/// [`dangerous`](AdminAction::dangerous).
///
/// The webhook is delivered while the panel's transaction is open. The
/// action only reads in it, but a pool of one connection leaves none for the
/// webhook route, and the delivery waits for it until the pool gives up:
/// give the service at least two.
///
/// # Errors
///
/// [`AdminConfigError`] when the simulator has no target, a move is
/// repeated, or `E` has no such column.
pub fn mercado_pago_simulation_actions<E>(
    simulator: &MercadoPagoSimulator,
    options: &MercadoPagoSimulationActionsOptions,
) -> Result<Vec<AdminAction>, AdminConfigError>
where
    E: TempestModel,
{
    if !simulator.has_target() {
        return Err(invalid(
            "the admin actions need a simulator that delivers on its own: build it with a `target`",
        ));
    }
    let transitions: &[MercadoPagoTransition] = &options.transitions;
    let mut seen: HashSet<&str> = HashSet::new();
    if !transitions.iter().all(|move_| seen.insert(move_.value())) {
        let named: Vec<String> = transitions
            .iter()
            .map(|transition| repr_str(transition.value()))
            .collect();
        return Err(invalid(format_args!(
            "repeated move in [{}]",
            named.join(", ")
        )));
    }
    let column: E::Column = column_named::<E>(&options.reference_field).ok_or_else(|| {
        invalid(format_args!(
            "{} has no column {}",
            E::MODEL_NAME,
            repr_str(&options.reference_field)
        ))
    })?;
    Ok(transitions
        .iter()
        .map(|transition| action::<E>(simulator, *transition, column, label(*transition, options)))
        .collect())
}

fn invalid(message: impl fmt::Display) -> AdminConfigError {
    AdminConfigError(message.to_string())
}

fn label(
    transition: MercadoPagoTransition,
    options: &MercadoPagoSimulationActionsOptions,
) -> String {
    let given: Option<&String> = options
        .labels
        .iter()
        .find(|(named, _)| *named == transition)
        .map(|(_, label)| label);
    given.cloned().unwrap_or_else(|| {
        SIMULATION_ACTION_LABELS
            .iter()
            .find(|(named, _)| *named == transition)
            .map_or_else(
                || transition.value().to_owned(),
                |(_, label)| (*label).to_owned(),
            )
    })
}

fn action<E: TempestModel>(
    simulator: &MercadoPagoSimulator,
    transition: MercadoPagoTransition,
    column: E::Column,
    label: String,
) -> AdminAction {
    let simulator: MercadoPagoSimulator = simulator.clone();
    let name: String = format!("{SIMULATION_ACTION_PREFIX}{}", transition.value());
    let title: String = label.clone();
    let action: AdminAction = AdminAction::new(name, title, move |ctx| {
        let simulator: MercadoPagoSimulator = simulator.clone();
        let label: String = label.clone();
        async move {
            let references: Vec<String> = references::<E>(&ctx, column).await?;
            let report: Report = simulate(&simulator, transition, &references).await;
            Ok(Some(report.into_result(&label)))
        }
    });
    if DANGEROUS_TRANSITIONS.contains(&transition) {
        action.dangerous()
    } else {
        action
    }
}
