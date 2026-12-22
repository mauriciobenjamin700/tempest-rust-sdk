//! `LinkedIn` answered from memory: the port of `testing/fakes/linkedin.py`.

use std::collections::HashMap;

use axum::body::Bytes;
use serde_json::{Value, json};

use super::control::{Shared, Steering, steerable};
use super::http::{FakeAnswer, FakeHttpFailure, FakeRequest, Outcome, fake_http_client};
use crate::integrations::social::linkedin::{
    LINKEDIN_RESTLI_ID_HEADER, LinkedInClient, LinkedInClientOptions, LinkedInPostCreateSchema,
};
use crate::schemas::Schema;
use crate::schemas::link_headers::unquote;

const BASE_URL: &str = "http://linkedin.fake";
const UPLOAD_PATH: &str = "/upload/";

/// One post the fake published.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedLinkedInPost {
    /// `urn:li:share:fake-<n>`, counted from 1.
    pub post_urn: String,
    /// What was posted.
    pub payload: LinkedInPostCreateSchema,
}

/// One image the fake received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UploadedLinkedInImage {
    /// `urn:li:image:fake-<n>`, counted from 1.
    pub image_urn: String,
    /// Who owns it.
    pub owner_urn: String,
    /// The bytes.
    pub data: Bytes,
    /// Their MIME type.
    pub content_type: String,
}

#[derive(Default)]
struct State {
    steering: Steering<FakeHttpFailure>,
    published_posts: Vec<PublishedLinkedInPost>,
    uploaded_images: Vec<UploadedLinkedInImage>,
    deleted_posts: Vec<String>,
    uploads: u32,
    pending: HashMap<String, String>,
}

/// A member's feed, behind a real [`LinkedInClient`].
///
/// ```
/// use tempest_rust_sdk::integrations::social::linkedin::PublishPostOptions;
/// use tempest_rust_sdk::testing::fakes::FakeLinkedInClient;
///
/// # tokio::runtime::Runtime::new().unwrap().block_on(async {
/// let fake = FakeLinkedInClient::default();
/// let post = fake
///     .client()
///     .publish_post("urn:li:person:abc", "Hello", PublishPostOptions::default())
///     .await?;
/// assert_eq!(post.post_urn, "urn:li:share:fake-1");
/// assert_eq!(fake.published_posts()[0].payload.commentary, "Hello");
/// # Ok::<(), tempest_rust_sdk::integrations::social::linkedin::LinkedInError>(())
/// # }).unwrap();
/// ```
#[derive(Debug, Clone)]
pub struct FakeLinkedInClient {
    state: Shared<State>,
    client: LinkedInClient,
}

steerable!(FakeLinkedInClient, FakeHttpFailure);

impl Default for FakeLinkedInClient {
    fn default() -> Self {
        let state: Shared<State> = Shared::default();
        let served: Shared<State> = state.clone();
        let client: LinkedInClient = LinkedInClient::new(
            fake_http_client(BASE_URL, move |request| served.lock().answer(request)),
            LinkedInClientOptions::default(),
        );
        Self { state, client }
    }
}

impl FakeLinkedInClient {
    /// The client to give to the application.
    #[must_use]
    pub fn client(&self) -> LinkedInClient {
        self.client.clone()
    }

    /// The posts published, in order; a deleted one stays.
    #[must_use]
    pub fn published_posts(&self) -> Vec<PublishedLinkedInPost> {
        self.state.lock().published_posts.clone()
    }

    /// The images uploaded, in order.
    #[must_use]
    pub fn uploaded_images(&self) -> Vec<UploadedLinkedInImage> {
        self.state.lock().uploaded_images.clone()
    }

    /// The URNs deleted, in order.
    #[must_use]
    pub fn deleted_posts(&self) -> Vec<String> {
        self.state.lock().deleted_posts.clone()
    }
}

/// The post a wire payload describes: the inverse of
/// `LinkedInPostCreateSchema::to_linkedin_payload`.
fn posted(wire: &Value) -> Option<LinkedInPostCreateSchema> {
    let media: &Value = &wire["content"]["media"];
    LinkedInPostCreateSchema::model_validate(&json!({
        "author_urn": wire["author"],
        "commentary": wire["commentary"],
        "visibility": wire["visibility"],
        "distribution": wire["distribution"]["feedDistribution"],
        "lifecycle_state": wire["lifecycleState"],
        "article": wire["content"]["article"],
        "media_urn": media["id"],
        "alt_text": media["altText"],
    }))
    .ok()
}

fn unreadable() -> Outcome {
    Outcome::json(422, &json!({"message": "unreadable body"}))
}

impl State {
    fn answer(&mut self, request: &FakeRequest) -> Outcome {
        let outcome: Result<Outcome, FakeHttpFailure> =
            match (request.method.as_str(), request.path.as_str()) {
                ("POST", "/rest/posts") => self.publish(request),
                ("POST", "/rest/images") => self.initialize_upload(request),
                ("PUT", path) if path.starts_with(UPLOAD_PATH) => Ok(self.receive(request)),
                ("DELETE", path) => match path.strip_prefix("/rest/posts/") {
                    Some(post_urn) => self.delete(&unquote(post_urn)),
                    None => Ok(request.unplayed("FakeLinkedInClient")),
                },
                _ => Ok(request.unplayed("FakeLinkedInClient")),
            };
        outcome.unwrap_or_else(FakeHttpFailure::outcome)
    }

    fn publish(&mut self, request: &FakeRequest) -> Result<Outcome, FakeHttpFailure> {
        self.steering.record("publish_post")?;
        let Some(payload) = request.json().as_ref().and_then(posted) else {
            return Ok(unreadable());
        };
        let post_urn: String = format!("urn:li:share:fake-{}", self.published_posts.len() + 1);
        self.published_posts.push(PublishedLinkedInPost {
            post_urn: post_urn.clone(),
            payload,
        });
        Ok(Outcome::Answer(FakeAnswer {
            status: 201,
            headers: vec![(LINKEDIN_RESTLI_ID_HEADER.to_owned(), post_urn)],
            body: Bytes::new(),
        }))
    }

    fn initialize_upload(&mut self, request: &FakeRequest) -> Result<Outcome, FakeHttpFailure> {
        self.steering.record("upload_image")?;
        let body: Value = request.json().unwrap_or_default();
        let Some(owner) = body["initializeUploadRequest"]["owner"].as_str() else {
            return Ok(unreadable());
        };
        self.uploads += 1;
        let image_urn: String = format!("urn:li:image:fake-{}", self.uploads);
        self.pending.insert(image_urn.clone(), owner.to_owned());
        Ok(Outcome::json(
            200,
            &json!({
                "value": {
                    "uploadUrl": format!("{BASE_URL}{UPLOAD_PATH}{image_urn}"),
                    "image": image_urn,
                },
            }),
        ))
    }

    fn receive(&mut self, request: &FakeRequest) -> Outcome {
        let image_urn: String = unquote(&request.path[UPLOAD_PATH.len()..]);
        let Some(owner_urn) = self.pending.remove(&image_urn) else {
            return Outcome::json(404, &json!({"message": "unknown uploadUrl"}));
        };
        self.uploaded_images.push(UploadedLinkedInImage {
            image_urn,
            owner_urn,
            data: request.body.clone(),
            content_type: request.header("content-type").unwrap_or_default(),
        });
        Outcome::bytes(201, Bytes::new())
    }

    fn delete(&mut self, post_urn: &str) -> Result<Outcome, FakeHttpFailure> {
        self.steering.record("delete_post")?;
        self.deleted_posts.push(post_urn.to_owned());
        Ok(Outcome::bytes(204, Bytes::new()))
    }
}
