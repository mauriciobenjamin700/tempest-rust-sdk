//! Apify answered from memory: the port of `testing/fakes/apify.py`.

use std::collections::{HashMap, VecDeque};

use serde_json::{Map, Value};

use super::control::{Shared, Steering, steerable};
use crate::integrations::scraping::apify::{
    ApifyClientProtocol, ApifyError, ApifyFuture, ApifyItem, normalize_actor_id,
};

/// One actor run the fake accepted.
#[derive(Debug, Clone, PartialEq)]
pub struct ApifyActorCall {
    /// The actor id, normalized to `owner~name`.
    pub actor_id: String,
    /// The input of the run.
    pub run_input: Map<String, Value>,
    /// The timeout of the call, in seconds, when it gave one.
    pub timeout: Option<f64>,
}

#[derive(Default)]
struct State {
    steering: Steering<ApifyError>,
    recorded_calls: Vec<ApifyActorCall>,
    default_queue: VecDeque<Vec<ApifyItem>>,
    actor_queues: HashMap<String, VecDeque<Vec<ApifyItem>>>,
    actor_items: HashMap<String, Vec<ApifyItem>>,
    actor_errors: HashMap<String, ApifyError>,
}

/// An [`ApifyClientProtocol`] with canned datasets.
///
/// A run answers, in this order: the error set for the actor, the oldest
/// batch queued for it, the items set for it, the oldest batch queued for
/// any actor, and `[]`.
///
/// ```
/// use serde_json::{Map, json};
/// use tempest_rust_sdk::integrations::scraping::apify::{ApifyClientProtocol, ApifyItem};
/// use tempest_rust_sdk::testing::fakes::FakeApifyClient;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let fake = FakeApifyClient::default();
/// let profile: ApifyItem = Map::from_iter([("username".to_owned(), json!("ana"))]);
/// fake.enqueue_items(vec![profile.clone()], None)?;
/// let items = fake.run_actor_sync_items("apify/profiles", &Map::new(), None).await?;
/// assert_eq!(items, [profile]);
/// assert_eq!(fake.recorded_calls()[0].actor_id, "apify~profiles");
/// # Ok::<(), tempest_rust_sdk::integrations::scraping::apify::ApifyError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone, Default)]
pub struct FakeApifyClient {
    state: Shared<State>,
}

steerable!(FakeApifyClient, ApifyError);

impl FakeApifyClient {
    /// Queue the items of one run, of `actor_id` or of any actor.
    ///
    /// # Errors
    ///
    /// [`ApifyError::Invalid`] when the actor id is malformed.
    pub fn enqueue_items(
        &self,
        items: Vec<ApifyItem>,
        actor_id: Option<&str>,
    ) -> Result<(), ApifyError> {
        let actor_id: Option<String> = actor_id.map(normalize_actor_id).transpose()?;
        let mut state = self.state.lock();
        match actor_id {
            Some(actor_id) => state.actor_queues.entry(actor_id).or_default(),
            None => &mut state.default_queue,
        }
        .push_back(items);
        Ok(())
    }

    /// Answer `items` to every run of `actor_id` that has nothing queued.
    ///
    /// # Errors
    ///
    /// [`ApifyError::Invalid`] when the actor id is malformed.
    pub fn set_actor_items(&self, actor_id: &str, items: Vec<ApifyItem>) -> Result<(), ApifyError> {
        let actor_id: String = normalize_actor_id(actor_id)?;
        self.state.lock().actor_items.insert(actor_id, items);
        Ok(())
    }

    /// Fail every run of `actor_id` with `error`; `None` clears it.
    ///
    /// # Errors
    ///
    /// [`ApifyError::Invalid`] when the actor id is malformed.
    pub fn set_actor_error(
        &self,
        actor_id: &str,
        error: Option<ApifyError>,
    ) -> Result<(), ApifyError> {
        let actor_id: String = normalize_actor_id(actor_id)?;
        let errors: &mut HashMap<String, ApifyError> = &mut self.state.lock().actor_errors;
        match error {
            Some(error) => errors.insert(actor_id, error),
            None => errors.remove(&actor_id),
        };
        Ok(())
    }

    /// The runs whose arguments were accepted, in order.
    #[must_use]
    pub fn recorded_calls(&self) -> Vec<ApifyActorCall> {
        self.state.lock().recorded_calls.clone()
    }

    fn run(
        &self,
        actor_id: &str,
        run_input: &Map<String, Value>,
        timeout: Option<f64>,
    ) -> Result<Vec<ApifyItem>, ApifyError> {
        let mut state = self.state.lock();
        state.steering.record("run_actor_sync_items")?;
        let actor_id: String = normalize_actor_id(actor_id)?;
        if timeout.is_some_and(|seconds| seconds <= 0.0) {
            return Err(ApifyError::Invalid("timeout must be positive".to_owned()));
        }
        state.recorded_calls.push(ApifyActorCall {
            actor_id: actor_id.clone(),
            run_input: run_input.clone(),
            timeout,
        });
        if let Some(error) = state.actor_errors.get(&actor_id) {
            return Err(error.clone());
        }
        let queued: Option<Vec<ApifyItem>> = state
            .actor_queues
            .get_mut(&actor_id)
            .and_then(VecDeque::pop_front)
            .or_else(|| state.actor_items.get(&actor_id).cloned());
        Ok(queued
            .or_else(|| state.default_queue.pop_front())
            .unwrap_or_default())
    }
}

impl ApifyClientProtocol for FakeApifyClient {
    fn run_actor_sync_items<'a>(
        &'a self,
        actor_id: &'a str,
        run_input: &'a Map<String, Value>,
        timeout: Option<f64>,
    ) -> ApifyFuture<'a> {
        Box::pin(async move { self.run(actor_id, run_input, timeout) })
    }
}
