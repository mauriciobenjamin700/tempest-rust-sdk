//! Token-bucket rules and per-plan quotas for [`RateLimitMiddleware`]:
//! the port of `tempest_fastapi_sdk.api.middlewares.quota`.
//!
//! The sliding window answers "did this key exceed N requests in the last
//! W seconds?". A paid API needs two more shapes:
//!
//! - **burst tolerance**: a token bucket ([`RateLimitRule::burst`]) splits
//!   the sustained rate (tokens refilled per second) from the burst it
//!   absorbs (the bucket's capacity);
//! - **tiered quotas**: `free` gets 60/min, `pro` 600/min plus a daily
//!   ceiling. Several limits on one request, picked per principal and
//!   checked **together**: a request refused by the daily ceiling does not
//!   spend a token of the per-minute bucket.
//!
//! [`RateLimitRule`] is one limit, [`QuotaStore`] decides a whole list
//! atomically and [`RateLimitPolicy`] picks the list for the request. Wire
//! them through [`RateLimitOptions::policy`] and
//! [`RateLimitOptions::quota_store`].
//!
//! [`RateLimitMiddleware`]: super::RateLimitMiddleware
//! [`RateLimitOptions::policy`]: super::RateLimitOptions::policy
//! [`RateLimitOptions::quota_store`]: super::RateLimitOptions::quota_store

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use axum::http::request::Parts;

use super::keys::{JwtDecoder, RateLimitKeyFn, bearer_token};
use super::store::RateLimitConfigError;
use crate::core::{BoxError, BoxFuture, Clock, monotonic_clock};
use crate::python;

/// Operations between sweeps of idle keys in [`MemoryQuotaStore`]: keeps
/// the map bounded by the active keys without an O(keys) pass per request.
const GC_EVERY: u64 = 1000;

/// `value` in Python's `{:g}` format: six significant digits, trailing
/// zeros dropped, exponent outside `1e-4 ..< 1e6`.
fn format_g(value: f64) -> String {
    if value == 0.0 {
        return "0".to_owned();
    }
    let scientific: String = format!("{value:.5e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let trim = |text: &str| -> String {
        if text.contains('.') {
            text.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            text.to_owned()
        }
    };
    if (-4..6).contains(&exponent) {
        let decimals: usize = usize::try_from(5 - exponent).unwrap_or(0);
        trim(&format!("{value:.decimals$}"))
    } else {
        let sign: char = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim(mantissa), exponent.abs())
    }
}

/// One limit: a sliding window, or a token bucket when `burst` is set.
#[derive(Debug, Clone, PartialEq)]
pub struct RateLimitRule {
    max_requests: u64,
    window_seconds: f64,
    burst: Option<u64>,
    scope: String,
}

impl RateLimitRule {
    /// `max_requests` per `window_seconds`. With `burst`, a token bucket of
    /// that capacity refilled at `max_requests / window_seconds` tokens a
    /// second. `scope` names the counter; empty derives it from the numbers
    /// ([`effective_scope`](Self::effective_scope)).
    ///
    /// # Errors
    ///
    /// [`RateLimitConfigError`] with Python's message when `max_requests`
    /// is under one, the window is not positive or `burst` is zero.
    pub fn new(
        max_requests: u64,
        window_seconds: f64,
        burst: Option<u64>,
        scope: &str,
    ) -> Result<Self, RateLimitConfigError> {
        if max_requests < 1 {
            return Err(RateLimitConfigError("max_requests must be >= 1".to_owned()));
        }
        if window_seconds.is_nan() || window_seconds <= 0.0 {
            return Err(RateLimitConfigError(
                "window_seconds must be > 0".to_owned(),
            ));
        }
        if burst == Some(0) {
            return Err(RateLimitConfigError(
                "burst must be >= 1 when set".to_owned(),
            ));
        }
        Ok(Self {
            max_requests,
            window_seconds,
            burst,
            scope: scope.to_owned(),
        })
    }

    /// Requests per window (the sustained rate of a bucket).
    #[must_use]
    pub const fn max_requests(&self) -> u64 {
        self.max_requests
    }

    /// The window, in seconds.
    #[must_use]
    pub const fn window_seconds(&self) -> f64 {
        self.window_seconds
    }

    /// The bucket capacity, `None` for a sliding window.
    #[must_use]
    pub const fn burst(&self) -> Option<u64> {
        self.burst
    }

    /// Whether the rule is a token bucket.
    #[must_use]
    pub const fn is_bucket(&self) -> bool {
        self.burst.is_some()
    }

    /// The most requests the rule admits at once: the burst, else the
    /// window's ceiling.
    #[must_use]
    pub fn capacity(&self) -> u64 {
        self.burst.unwrap_or(self.max_requests)
    }

    /// Tokens refilled per second.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "Python divides the int as a float"
    )]
    pub fn refill_per_second(&self) -> f64 {
        self.max_requests as f64 / self.window_seconds
    }

    /// The counter's name: `scope`, or `"<max>/<window>s"` plus `"+b<burst>"`
    /// for a bucket (`"60/60s"`, `"10/1s+b20"`).
    #[must_use]
    pub fn effective_scope(&self) -> String {
        if !self.scope.is_empty() {
            return self.scope.clone();
        }
        let label: String = format!("{}/{}s", self.max_requests, format_g(self.window_seconds));
        match self.burst {
            Some(burst) => format!("{label}+b{burst}"),
            None => label,
        }
    }
}

/// The decision on one request: the binding rule's numbers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuotaResult {
    /// The request fits every rule.
    pub allowed: bool,
    /// `max_requests` of the binding rule.
    pub limit: u64,
    /// Requests left under the binding rule; `0` when refused.
    pub remaining: u64,
    /// Seconds until the binding rule is fully reset.
    pub reset_seconds: u64,
    /// Seconds to wait before retrying; `0` when allowed.
    pub retry_after: u64,
    /// The binding rule's [`effective_scope`](RateLimitRule::effective_scope).
    pub scope: String,
}

/// A backend that decides a list of rules for one key atomically: either
/// every rule spends, or none does.
pub trait QuotaStore: Send + Sync {
    /// Consume one request of `key` against every rule of `rules`.
    fn consume<'a>(
        &'a self,
        key: &'a str,
        rules: &'a [RateLimitRule],
    ) -> BoxFuture<'a, Result<QuotaResult, BoxError>>;
}

/// The error of a [`QuotaStore`] asked about no rule.
pub(crate) fn no_rules() -> BoxError {
    Box::new(RateLimitConfigError("rules must not be empty".to_owned()))
}

/// `value` rounded up to whole seconds, at least zero: Python's
/// `math.ceil` of a non-negative duration.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a ceiling of a non-negative number of seconds"
)]
pub(crate) fn ceil_u64(value: f64) -> u64 {
    value.ceil().max(0.0) as u64
}

/// One rule's verdict: ok, remaining, reset, retry, and the refilled
/// tokens of a bucket.
struct Verdict {
    ok: bool,
    remaining: u64,
    reset: u64,
    retry: u64,
    tokens: f64,
}

/// A sliding window's verdict, its log pruned to the window.
fn window_state(hits: &mut VecDeque<f64>, now: f64, rule: &RateLimitRule) -> Verdict {
    let cutoff: f64 = now - rule.window_seconds;
    while hits.front().is_some_and(|hit| *hit < cutoff) {
        hits.pop_front();
    }
    let reset: u64 = hits.front().map_or_else(
        || ceil_u64(rule.window_seconds),
        |oldest| ceil_u64(oldest + rule.window_seconds - now).max(1),
    );
    let used: u64 = hits.len() as u64;
    if used >= rule.max_requests {
        return Verdict {
            ok: false,
            remaining: 0,
            reset,
            retry: reset,
            tokens: 0.0,
        };
    }
    Verdict {
        ok: true,
        remaining: rule.max_requests - used - 1,
        reset,
        retry: 0,
        tokens: 0.0,
    }
}

/// A token bucket's verdict.
#[expect(clippy::cast_precision_loss, reason = "Python's float(capacity)")]
fn bucket_state(tokens: f64, updated_at: f64, now: f64, rule: &RateLimitRule) -> Verdict {
    let capacity: f64 = rule.capacity() as f64;
    let rate: f64 = rule.refill_per_second();
    let refilled: f64 = capacity.min(tokens + (now - updated_at).max(0.0) * rate);
    let reset: u64 = ceil_u64((capacity - refilled) / rate);
    if refilled < 1.0 {
        let retry: u64 = ceil_u64((1.0 - refilled) / rate).max(1);
        return Verdict {
            ok: false,
            remaining: 0,
            reset: reset.max(retry),
            retry,
            tokens: refilled,
        };
    }
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "Python's int() of a token count of at least zero"
    )]
    let remaining: u64 = (refilled - 1.0) as u64;
    Verdict {
        ok: true,
        remaining,
        reset,
        retry: 0,
        tokens: refilled,
    }
}

/// The result of a decided list: the tightest rule when allowed (fewest
/// remaining, then longest reset), the longest wait when refused.
fn binding(rules: &[RateLimitRule], verdicts: &[Verdict], allowed: bool) -> QuotaResult {
    if allowed {
        let mut pick: usize = 0;
        for (index, verdict) in verdicts.iter().enumerate().skip(1) {
            let best: &Verdict = &verdicts[pick];
            if (verdict.remaining, std::cmp::Reverse(verdict.reset))
                < (best.remaining, std::cmp::Reverse(best.reset))
            {
                pick = index;
            }
        }
        return QuotaResult {
            allowed: true,
            limit: rules[pick].max_requests,
            remaining: verdicts[pick].remaining,
            reset_seconds: verdicts[pick].reset,
            retry_after: 0,
            scope: rules[pick].effective_scope(),
        };
    }
    let mut pick: Option<usize> = None;
    for (index, verdict) in verdicts.iter().enumerate() {
        if verdict.retry > 0 && pick.is_none_or(|best| verdict.retry > verdicts[best].retry) {
            pick = Some(index);
        }
    }
    let pick: usize = pick.unwrap_or(0);
    QuotaResult {
        allowed: false,
        limit: rules[pick].max_requests,
        remaining: 0,
        reset_seconds: verdicts[pick].reset,
        retry_after: verdicts[pick].retry,
        scope: rules[pick].effective_scope(),
    }
}

#[derive(Default)]
struct MemoryState {
    windows: HashMap<String, VecDeque<f64>>,
    buckets: HashMap<String, (f64, f64)>,
    expires_at: HashMap<String, f64>,
    ops: u64,
}

impl MemoryState {
    fn sweep(&mut self, now: f64) {
        let expired: Vec<String> = self
            .expires_at
            .iter()
            .filter(|(_, expires)| **expires <= now)
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            self.expires_at.remove(&key);
            self.windows.remove(&key);
            self.buckets.remove(&key);
        }
    }
}

/// An in-process [`QuotaStore`]: correct for one worker. With several
/// replicas use [`RedisQuotaStore`](crate::api::RedisQuotaStore).
pub struct MemoryQuotaStore {
    clock: Clock,
    state: Mutex<MemoryState>,
}

impl fmt::Debug for MemoryQuotaStore {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MemoryQuotaStore")
            .finish_non_exhaustive()
    }
}

impl Default for MemoryQuotaStore {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryQuotaStore {
    /// An empty store on the monotonic clock.
    #[must_use]
    pub fn new() -> Self {
        Self::with_clock(monotonic_clock())
    }

    /// An empty store reading the time from `clock`.
    #[must_use]
    pub fn with_clock(clock: Clock) -> Self {
        Self {
            clock,
            state: Mutex::new(MemoryState::default()),
        }
    }

    /// Decide `rules` for `key` now, spending only when all allow.
    #[expect(clippy::cast_precision_loss, reason = "Python's float(capacity)")]
    fn decide(&self, key: &str, rules: &[RateLimitRule]) -> QuotaResult {
        let now: f64 = (self.clock)();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.ops += 1;
        if state.ops.is_multiple_of(GC_EVERY) {
            state.sweep(now);
        }
        let mut verdicts: Vec<Verdict> = Vec::with_capacity(rules.len());
        let mut rule_keys: Vec<String> = Vec::with_capacity(rules.len());
        for rule in rules {
            let rule_key: String = format!("{key}|{}", rule.effective_scope());
            let verdict: Verdict = if rule.is_bucket() {
                let (tokens, updated_at) = state
                    .buckets
                    .get(&rule_key)
                    .copied()
                    .unwrap_or((rule.capacity() as f64, now));
                bucket_state(tokens, updated_at, now, rule)
            } else {
                window_state(
                    state.windows.entry(rule_key.clone()).or_default(),
                    now,
                    rule,
                )
            };
            verdicts.push(verdict);
            rule_keys.push(rule_key);
        }
        let allowed: bool = verdicts.iter().all(|verdict| verdict.ok);
        if allowed {
            for ((rule, rule_key), verdict) in rules.iter().zip(&rule_keys).zip(&verdicts) {
                if rule.is_bucket() {
                    let left: f64 = verdict.tokens - 1.0;
                    state.buckets.insert(rule_key.clone(), (left, now));
                    let expires: f64 =
                        now + (rule.capacity() as f64 - left) / rule.refill_per_second();
                    state.expires_at.insert(rule_key.clone(), expires);
                } else {
                    state
                        .windows
                        .entry(rule_key.clone())
                        .or_default()
                        .push_back(now);
                    state
                        .expires_at
                        .insert(rule_key.clone(), now + rule.window_seconds);
                }
            }
        }
        drop(state);
        binding(rules, &verdicts, allowed)
    }
}

impl QuotaStore for MemoryQuotaStore {
    fn consume<'a>(
        &'a self,
        key: &'a str,
        rules: &'a [RateLimitRule],
    ) -> BoxFuture<'a, Result<QuotaResult, BoxError>> {
        Box::pin(async move {
            if rules.is_empty() {
                return Err(no_rules());
            }
            Ok(self.decide(key, rules))
        })
    }
}

/// Picks the rules that apply to a request.
pub trait RateLimitPolicy: Send + Sync {
    /// The rules for the request whose head is `parts`.
    fn rules_for(&self, parts: &Parts) -> Vec<RateLimitRule>;
}

/// Resolves the plan name of a request; `None` falls back to the default.
pub type PlanResolver = Arc<dyn Fn(&Parts) -> Option<String> + Send + Sync>;

/// One list of rules per plan, picked by a resolver: Python's
/// `PlanRateLimitPolicy`.
#[derive(Clone)]
pub struct PlanRateLimitPolicy {
    plans: Vec<(String, Vec<RateLimitRule>)>,
    resolve: PlanResolver,
    default_plan: String,
}

impl fmt::Debug for PlanRateLimitPolicy {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PlanRateLimitPolicy")
            .field("plans", &self.plans)
            .field("default_plan", &self.default_plan)
            .finish_non_exhaustive()
    }
}

impl PlanRateLimitPolicy {
    /// A policy over `plans` (name and rules, in order). A request whose
    /// plan `resolve` cannot name, or names unknown, gets `default_plan`.
    ///
    /// # Errors
    ///
    /// [`RateLimitConfigError`] with Python's message: no plan, an unknown
    /// default, or a plan without rules.
    pub fn new(
        plans: Vec<(String, Vec<RateLimitRule>)>,
        resolve: PlanResolver,
        default_plan: &str,
    ) -> Result<Self, RateLimitConfigError> {
        if plans.is_empty() {
            return Err(RateLimitConfigError("plans must not be empty".to_owned()));
        }
        if !plans.iter().any(|(name, _)| name == default_plan) {
            return Err(RateLimitConfigError(format!(
                "default_plan {} is not a plan name",
                python::repr_str(default_plan)
            )));
        }
        if let Some((name, _)) = plans.iter().find(|(_, rules)| rules.is_empty()) {
            return Err(RateLimitConfigError(format!(
                "plan {} must declare at least one rule",
                python::repr_str(name)
            )));
        }
        Ok(Self {
            plans,
            resolve,
            default_plan: default_plan.to_owned(),
        })
    }

    /// The plan of the request.
    #[must_use]
    pub fn plan_for(&self, parts: &Parts) -> String {
        match (self.resolve)(parts) {
            Some(name) if self.plans.iter().any(|(plan, _)| *plan == name) => name,
            _ => self.default_plan.clone(),
        }
    }
}

impl RateLimitPolicy for PlanRateLimitPolicy {
    fn rules_for(&self, parts: &Parts) -> Vec<RateLimitRule> {
        let plan: String = self.plan_for(parts);
        self.plans
            .iter()
            .find(|(name, _)| *name == plan)
            .map(|(_, rules)| rules.clone())
            .unwrap_or_default()
    }
}

/// The same rules for every request: Python's `StaticRateLimitPolicy`.
#[derive(Debug, Clone)]
pub struct StaticRateLimitPolicy {
    rules: Vec<RateLimitRule>,
}

impl StaticRateLimitPolicy {
    /// A policy applying `rules`.
    ///
    /// # Errors
    ///
    /// [`RateLimitConfigError`] when `rules` is empty.
    pub fn new(rules: Vec<RateLimitRule>) -> Result<Self, RateLimitConfigError> {
        if rules.is_empty() {
            return Err(RateLimitConfigError("rules must not be empty".to_owned()));
        }
        Ok(Self { rules })
    }
}

impl RateLimitPolicy for StaticRateLimitPolicy {
    fn rules_for(&self, _parts: &Parts) -> Vec<RateLimitRule> {
        self.rules.clone()
    }
}

/// The plan from a claim of the bearer JWT, as Python's `str()` of it;
/// `None` without a token, with an invalid one or without the claim.
#[must_use]
pub fn plan_by_jwt_claim(jwt: Arc<dyn JwtDecoder>, claim: &str) -> PlanResolver {
    let claim: String = claim.to_owned();
    Arc::new(move |parts| {
        let claims = jwt.decode_or_none(&bearer_token(parts)?)?;
        match claims.get(&claim) {
            None | Some(serde_json::Value::Null) => None,
            Some(value) => Some(python::str_value(value)),
        }
    })
}

/// The plan from a header, stripped.
#[must_use]
pub fn plan_by_header(header_name: &str) -> PlanResolver {
    let header_name: String = header_name.to_owned();
    Arc::new(move |parts| {
        let value: &axum::http::HeaderValue = parts.headers.get(header_name.as_str())?;
        let text: String = python::latin1(value.as_bytes());
        (!text.is_empty()).then(|| python::strip(&text).to_owned())
    })
}

/// A key prefixed with the request's plan, `"<plan>:<key>"`, so moving a
/// principal to another plan starts fresh counters.
#[must_use]
pub fn key_by_plan_principal(
    policy: Arc<PlanRateLimitPolicy>,
    key_func: RateLimitKeyFn,
) -> RateLimitKeyFn {
    Arc::new(move |parts| format!("{}:{}", policy.plan_for(parts), key_func(parts)))
}

#[cfg(test)]
mod tests {
    use super::format_g;

    #[test]
    fn floats_format_like_python_g() {
        assert_eq!(format_g(60.0), "60");
        assert_eq!(format_g(0.5), "0.5");
        assert_eq!(format_g(86400.0), "86400");
        assert_eq!(format_g(1_000_000.0), "1e+06");
        assert_eq!(format_g(1.5e-5), "1.5e-05");
        assert_eq!(format_g(123_456.7), "123457");
    }
}
