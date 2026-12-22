//! Contract of the storage, messaging and account fakes with the Python SDK,
//! recorded by `scripts/python_testing_fakes_fixtures.py`: the same calls
//! give the same answers, the same log and the same state.
#![cfg(all(
    feature = "testing",
    feature = "admin",
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "webpush"
))]

mod testing_support;

use axum::body::Bytes;
use chrono::TimeDelta;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tempest_rust_sdk::AppError;
use tempest_rust_sdk::email::SendOptions;
use tempest_rust_sdk::exceptions::ApifyRequestException;
use tempest_rust_sdk::integrations::messaging::zap::{
    AcceptedResponse, AcceptedResponseStatus, SendTextRequest, ZapClientError,
    ZapInboundMediaTypeEnum, ZapInboundMessage, ZapStatusCallback, ZapWebhookEventEnum,
};
use tempest_rust_sdk::integrations::scraping::apify::{ApifyClientProtocol, ApifyError, ApifyItem};
use tempest_rust_sdk::integrations::social::linkedin::{
    LinkedInArticleContentSchema, LinkedInError, LinkedInFeedDistributionEnum,
    LinkedInLifecycleStateEnum, LinkedInPostContent, LinkedInVisibilityEnum, PublishPostOptions,
    UploadImageOptions,
};
use tempest_rust_sdk::integrations::subscriptions::revenuecat::{
    RevenueCatClientError, RevenueCatSubscriber,
};
use tempest_rust_sdk::push::{
    PushDevice, PushDispatcher, PushError, PushPayloadSchema, PushPlatformEnum,
};
use tempest_rust_sdk::storage::{
    ObjectDeleteError, ObjectStat, ObjectStream, PresignedGetOptions, PresignedPost,
    PresignedPostOptions, PresignedPutOptions, PutObjectOptions, StorageError, StreamOptions,
};
use tempest_rust_sdk::testing::admin_csrf_token;
use tempest_rust_sdk::testing::fakes::{
    DEFAULT_FAKE_BUCKET, FakeApifyClient, FakeEmailUtils, FakeHttpFailure, FakeLinkedInClient,
    FakeObjectStorageClient, FakePushDispatcher, FakeRevenueCatClient, FakeZapClient,
    FakeZapClientOptions, ZapInboundOptions, ZapStatusOptions, make_zap_inbound, make_zap_status,
    sign_zap_webhook,
};

use testing_support::{
    Outcome, failed, http_failure, invalid, optional, replay, section, text, transport,
};

fn storage_error(error: StorageError) -> Value {
    match error {
        StorageError::Invalid(message) => invalid(message),
        StorageError::NotFound(error) => json!({"missing": error.key}),
        StorageError::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            json!({"denied": error.to_string()})
        }
        StorageError::Io(error) => failed(error),
        other => panic!("unexpected {other:?}"),
    }
}

fn utf8(bytes: &Bytes) -> String {
    String::from_utf8(bytes.to_vec()).expect("UTF-8")
}

fn contents(objects: IndexMap<String, Bytes>) -> Value {
    objects
        .into_iter()
        .map(|(key, data)| (key, Value::from(utf8(&data))))
        .collect::<Map<String, Value>>()
        .into()
}

async fn storage_step(
    fake: FakeObjectStorageClient,
    op: String,
    args: Value,
) -> Result<Value, StorageError> {
    let bucket: Option<String> = optional(&args[1]);
    let key = || text(&args[0]);
    let all = || args.as_array().expect("keys").iter().map(text);
    Ok(match op.as_str() {
        "fail_next" => {
            fake.fail_next(StorageError::Io(std::io::Error::other(key())));
            Value::Null
        }
        "fail_delete" => {
            fake.fail_delete(all());
            Value::Null
        }
        "put_object" => {
            let options: PutObjectOptions = PutObjectOptions {
                bucket: optional(&args[2]),
                content_type: text(&args[3]),
                metadata: IndexMap::from([("owner".to_owned(), key())]),
                ..PutObjectOptions::default()
            };
            Value::from(fake.put_object(&key(), text(&args[1]), options).await?)
        }
        "stat_object" => {
            let stat: ObjectStat = fake.stat_object(&key(), bucket.as_deref()).await?;
            assert!(stat.last_modified.is_some());
            json!({
                "bucket": stat.bucket,
                "key": stat.key,
                "size": stat.size,
                "etag": stat.etag,
                "content_type": stat.content_type,
                "metadata": stat.metadata,
            })
        }
        "stream_object" => {
            let options: StreamOptions = StreamOptions {
                bucket: None,
                chunk_size: usize::try_from(args[1].as_u64().expect("size")).expect("usize"),
                offset: args[2].as_u64().expect("offset"),
                length: args[3].as_u64(),
            };
            let mut stream: ObjectStream = fake.stream_object(&key(), options).await?;
            let mut chunks: Vec<String> = Vec::new();
            while let Some(chunk) = stream.next_chunk().await {
                chunks.push(utf8(&chunk?));
            }
            json!(chunks)
        }
        "presigned_get_url" => Value::from(fake.presigned_get_url(
            &key(),
            PresignedGetOptions {
                bucket,
                expires: TimeDelta::seconds(args[2].as_i64().expect("seconds")),
                filename: optional(&args[3]),
                media_type: optional(&args[4]),
                as_attachment: args[5].as_bool(),
            },
        )?),
        "presigned_put_url" => {
            Value::from(fake.presigned_put_url(&key(), &PresignedPutOptions::default())?)
        }
        "presigned_post_policy" => {
            let post: PresignedPost = fake.presigned_post_policy(
                &key(),
                args[1].as_u64().expect("max"),
                PresignedPostOptions {
                    min_bytes: args[2].as_u64().expect("min"),
                    content_type: optional(&args[3]),
                    ..PresignedPostOptions::default()
                },
            )?;
            json!({"url": post.url, "max_bytes": post.max_bytes, "fields": post.fields})
        }
        "list_objects" => json!(fake.list_objects(&key(), bucket.as_deref(), true).await?),
        "remove_object" => {
            fake.remove_object(&key(), None).await?;
            Value::Null
        }
        "remove_objects" => {
            let errors: Vec<ObjectDeleteError> = fake.remove_objects(all(), None).await?;
            errors
                .into_iter()
                .map(|error| json!([error.key, error.code, error.message]))
                .collect()
        }
        other => panic!("unknown op {other}"),
    })
}

#[tokio::test]
async fn storage_fake() {
    let recorded: Value = section("storage");
    let fake: FakeObjectStorageClient = FakeObjectStorageClient::default();
    assert_eq!(recorded["defaults"]["bucket"], DEFAULT_FAKE_BUCKET);
    assert_eq!(
        recorded["defaults"]["chunk_size"],
        StreamOptions::default().chunk_size
    );
    replay(&recorded, |op, args| {
        let step = storage_step(fake.clone(), op, args);
        async move { step.await.map_err(storage_error) }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(
        json!({
            "objects": contents(fake.objects()),
            "other": contents(fake.bucket_objects("other")),
            "absent": contents(fake.bucket_objects("absent")),
            "deleted": fake.deleted(),
        }),
        recorded["state"]
    );
}

fn zap_error(error: ZapClientError) -> Value {
    match error {
        ZapClientError::Status(response) => json!({"status": response.status}),
        ZapClientError::Http(error) => transport(&error),
        other => panic!("unexpected {other:?}"),
    }
}

async fn zap_step(fake: FakeZapClient, op: String, args: Value) -> Result<Value, ZapClientError> {
    Ok(match op.as_str() {
        "fail_next" => {
            fake.fail_next(http_failure(&args[0]));
            Value::Null
        }
        "send_text" => {
            let body: SendTextRequest = SendTextRequest {
                to: text(&args[0]),
                text: text(&args[1]),
                reply_to: optional(&args[2]),
            };
            let answer: AcceptedResponse = fake.client().send_text(&body, args[3].as_str()).await?;
            json!(answer)
        }
        "set_media" => {
            fake.set_media(text(&args[0]), text(&args[1]));
            Value::Null
        }
        "get_message_media" => {
            let data: Bytes = fake.client().get_message_media(&text(&args[0])).await?;
            Value::from(utf8(&data))
        }
        "sent_to" => fake
            .sent_to(&text(&args[0]))
            .into_iter()
            .map(|sent| Value::from(sent.body.text))
            .collect(),
        other => panic!("unknown op {other}"),
    })
}

#[tokio::test]
async fn zap_fake() {
    for name in ["zap", "zap_not_persistent"] {
        let recorded: Value = section(name);
        let fake: FakeZapClient = FakeZapClient::new(FakeZapClientOptions {
            status: recorded["status"]
                .as_str()
                .and_then(AcceptedResponseStatus::from_value),
            media: [("seeded".to_owned(), Bytes::from("first"))].into(),
            id_prefix: "msg-".to_owned(),
        });
        replay(&recorded, |op, args| {
            let step = zap_step(fake.clone(), op, args);
            async move { step.await.map_err(zap_error) }
        })
        .await;
        assert_eq!(json!(fake.calls()), recorded["calls"]);
        let sent: Value = fake
            .sent()
            .into_iter()
            .map(|sent| {
                json!({
                    "to": sent.body.to,
                    "text": sent.body.text,
                    "reply_to": sent.body.reply_to,
                    "idempotency_key": sent.idempotency_key,
                    "outbound_id": sent.outbound_id,
                    "status": sent.status.map(AcceptedResponseStatus::as_str),
                })
            })
            .collect();
        assert_eq!(sent, recorded["state"]);
    }
}

#[test]
fn zap_webhooks() {
    let recorded: Value = section("zap_webhooks");
    let inbound: ZapInboundMessage = make_zap_inbound(ZapInboundOptions::default());
    assert_eq!(json!(inbound), recorded["inbound"]);
    let media: ZapInboundMessage = make_zap_inbound(ZapInboundOptions {
        message_id: "m-2".to_owned(),
        from_: "123@lid".to_owned(),
        chat_key: None,
        push_name: None,
        text: None,
        media_type: Some(ZapInboundMediaTypeEnum::Image),
        media_url: Some("https://media.test/1".to_owned()),
        ..ZapInboundOptions::default()
    });
    assert_eq!(json!(media), recorded["inbound_media"]);
    let statuses: &Vec<Value> = recorded["statuses"].as_array().expect("statuses");
    assert_eq!(statuses.len(), AcceptedResponseStatus::MEMBERS.len());
    for case in statuses {
        let outcome = make_zap_status(ZapStatusOptions {
            status: AcceptedResponseStatus::from_value(&text(&case["status"])).expect("a status"),
            ..ZapStatusOptions::default()
        });
        match outcome {
            Ok(callback) => assert_eq!(json!(callback), case["ok"]),
            Err(error) => assert_eq!(error.to_string(), case["error"]),
        }
    }
    let explicit: ZapStatusCallback = make_zap_status(ZapStatusOptions {
        status: AcceptedResponseStatus::Queued,
        event: Some(ZapWebhookEventEnum::MessageSent),
        ..ZapStatusOptions::default()
    })
    .expect("an explicit event");
    assert_eq!(json!(explicit), recorded["status_event"]);
    let signature: &Value = &recorded["signature"];
    assert_eq!(
        sign_zap_webhook(
            text(&signature["body"]).as_bytes(),
            text(&signature["secret"])
        )
        .expect("a secret"),
        signature["header"]
    );
    assert_eq!(
        sign_zap_webhook(b"{}", "  ").unwrap_err().to_string(),
        recorded["blank_secret"]
    );
}

async fn revenuecat_step(fake: FakeRevenueCatClient, op: String, args: Value) -> Outcome {
    match op.as_str() {
        "fail_next" => fake.fail_next(http_failure(&args[0])),
        "set_subscriber" => {
            let subscriber: RevenueCatSubscriber =
                serde_json::from_value(args[1].clone()).expect("a subscriber");
            fake.set_subscriber(text(&args[0]), subscriber);
        }
        "get_subscriber" => {
            let subscriber: RevenueCatSubscriber = fake
                .client()
                .get_subscriber(&text(&args[0]))
                .await
                .map_err(|error| match error {
                    RevenueCatClientError::Status(response) => json!({"status": response.status}),
                    RevenueCatClientError::Http(error) => transport(&error),
                    other => panic!("unexpected {other:?}"),
                })?
                .subscriber;
            let mut answer: Value = json!(subscriber);
            answer["attributes"] = Value::Object(subscriber.subscriber_attributes);
            return Ok(answer);
        }
        other => panic!("unknown op {other}"),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn revenuecat_fake() {
    let recorded: Value = section("revenuecat");
    let fake: FakeRevenueCatClient = FakeRevenueCatClient::default();
    replay(&recorded, |op, args| {
        revenuecat_step(fake.clone(), op, args)
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    assert_eq!(json!(fake.requested()), recorded["state"]);
}

fn publish_options(content: &Value) -> PublishPostOptions {
    let draft: bool = content["lifecycle_state"] == "DRAFT";
    let article: Option<LinkedInPostContent> = content["article"].as_object().map(|article| {
        LinkedInPostContent::Article(LinkedInArticleContentSchema {
            source: text(&article["source"]),
            title: text(&article["title"]),
            description: optional(&article["description"]),
            thumbnail: None,
        })
    });
    let media: Option<LinkedInPostContent> =
        optional(&content["media_urn"]).map(|media_urn| LinkedInPostContent::Media {
            media_urn,
            alt_text: optional(&content["alt_text"]),
        });
    let defaults: PublishPostOptions = PublishPostOptions::default();
    PublishPostOptions {
        visibility: if draft {
            LinkedInVisibilityEnum::Connections
        } else {
            defaults.visibility
        },
        distribution: if draft {
            LinkedInFeedDistributionEnum::None
        } else {
            defaults.distribution
        },
        lifecycle_state: if draft {
            LinkedInLifecycleStateEnum::Draft
        } else {
            defaults.lifecycle_state
        },
        content: article.or(media),
    }
}

async fn linkedin_step(
    fake: FakeLinkedInClient,
    op: String,
    args: Value,
) -> Result<Value, LinkedInError> {
    let first = || text(&args[0]);
    Ok(match op.as_str() {
        "fail_next" => {
            fake.fail_next(FakeHttpFailure::status(401, json!({})));
            Value::Null
        }
        "publish_post" => json!(
            fake.client()
                .publish_post(&first(), &text(&args[1]), publish_options(&args[2]))
                .await?
        ),
        "upload_image" => Value::from(
            fake.client()
                .upload_image(
                    &first(),
                    text(&args[1]),
                    UploadImageOptions {
                        content_type: text(&args[2]),
                    },
                )
                .await?,
        ),
        "delete_post" => {
            fake.client().delete_post(&first()).await?;
            Value::Null
        }
        other => panic!("unknown op {other}"),
    })
}

#[tokio::test]
async fn linkedin_fake() {
    let recorded: Value = section("linkedin");
    let fake: FakeLinkedInClient = FakeLinkedInClient::default();
    replay(&recorded, |op, args| {
        let step = linkedin_step(fake.clone(), op, args);
        async move {
            step.await.map_err(|error| match error {
                LinkedInError::Unauthorized(_) => json!({"status": 401}),
                other => panic!("unexpected {other:?}"),
            })
        }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    let posts: Vec<Value> = fake
        .published_posts()
        .into_iter()
        .map(|post| json!({"post_urn": post.post_urn, "payload": post.payload}))
        .collect();
    let images: Vec<Value> = fake
        .uploaded_images()
        .into_iter()
        .map(|image| {
            json!({
                "image_urn": image.image_urn,
                "owner_urn": image.owner_urn,
                "data": utf8(&image.data),
                "content_type": image.content_type,
            })
        })
        .collect();
    assert_eq!(
        json!({
            "published_posts": posts,
            "uploaded_images": images,
            "deleted_posts": fake.deleted_posts(),
        }),
        recorded["state"]
    );
}

fn platform(name: &str) -> PushPlatformEnum {
    PushPlatformEnum::ALL
        .iter()
        .find(|(value, _)| *value == name)
        .expect("a platform")
        .1
}

async fn push_step(fake: FakePushDispatcher, op: String, args: Value) -> Result<Value, PushError> {
    match op.as_str() {
        "fail_next" => fake.fail_next(PushError::failed(
            text(&args[0]),
            &PushDevice::new(PushPlatformEnum::Ios, "any"),
        )),
        "send" => {
            let device: PushDevice = PushDevice::new(platform(&text(&args[0])), text(&args[1]));
            let payload: PushPayloadSchema = PushPayloadSchema {
                title: optional(&args[2]),
                ..PushPayloadSchema::default()
            };
            fake.send(&device, &payload).await?;
        }
        "sent_to" => {
            let titles: Vec<Option<String>> = fake
                .sent_to(&text(&args[0]))
                .into_iter()
                .map(|push| push.payload.title)
                .collect();
            return Ok(json!(titles));
        }
        other => panic!("unknown op {other}"),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn push_fake() {
    let recorded: Value = section("push");
    let fake: FakePushDispatcher = FakePushDispatcher::default();
    let platforms = |fake: &FakePushDispatcher| -> Value {
        let mut names: Vec<&str> = fake
            .platforms()
            .into_iter()
            .map(PushPlatformEnum::as_str)
            .collect();
        names.sort_unstable();
        json!(names)
    };
    assert_eq!(platforms(&fake), recorded["platforms"]["default"]);
    assert_eq!(
        platforms(&FakePushDispatcher::new(Vec::new())),
        recorded["platforms"]["empty"]
    );
    assert_eq!(
        platforms(&FakePushDispatcher::new(vec![PushPlatformEnum::Ios])),
        recorded["platforms"]["ios"]
    );
    replay(&recorded, |op, args| {
        let step = push_step(fake.clone(), op, args);
        async move { step.await.map_err(failed) }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    let sent: Value = fake
        .sent()
        .into_iter()
        .map(|push| json!([push.device.platform, push.device.token, push.payload.title]))
        .collect();
    assert_eq!(sent, recorded["state"]);
}

fn addresses(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|list| list.iter().map(text).collect())
        .unwrap_or_default()
}

async fn email_step(fake: FakeEmailUtils, op: String, args: Value) -> Result<Value, AppError> {
    match op.as_str() {
        "fail_next" => {
            fake.fail_next(AppError {
                message: text(&args[0]),
                ..AppError::default()
            });
        }
        "send" => {
            let options: &Value = &args[3];
            fake.mailer()
                .send(
                    addresses(&args[0]),
                    &text(&args[1]),
                    &text(&args[2]),
                    SendOptions {
                        html: optional(&options["html"]),
                        cc: addresses(&options["cc"]),
                        bcc: addresses(&options["bcc"]),
                        reply_to: optional(&options["reply_to"]),
                        from_addr: optional(&options["from_addr"]),
                        ..SendOptions::default()
                    },
                )
                .await?;
        }
        "sent_to" => {
            return Ok(fake
                .sent_to(&text(&args[0]))
                .into_iter()
                .map(|message| Value::from(message.subject))
                .collect());
        }
        other => panic!("unknown op {other}"),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn email_fake() {
    let recorded: Value = section("email");
    let fake: FakeEmailUtils = FakeEmailUtils::default();
    assert_eq!(fake.mailer().from_addr, recorded["from_addr"]);
    replay(&recorded, |op, args| {
        let step = email_step(fake.clone(), op, args);
        async move { step.await.map_err(|error| failed(error.message)) }
    })
    .await;
    let outbox: Value = fake
        .outbox()
        .into_iter()
        .map(|message| {
            assert!(message.attachments.is_empty());
            json!({
                "to": message.to,
                "subject": message.subject,
                "body": message.body,
                "html": message.html,
                "cc": message.cc,
                "bcc": message.bcc,
                "reply_to": message.reply_to,
                "from_addr": message.from_addr,
            })
        })
        .collect();
    assert_eq!(outbox, recorded["state"]);
}

fn apify_failure(message: String) -> ApifyError {
    ApifyError::Request(ApifyRequestException {
        message: Some(message),
        ..ApifyRequestException::default()
    })
}

fn items(value: &Value) -> Vec<ApifyItem> {
    serde_json::from_value(value.clone()).expect("items")
}

async fn apify_step(fake: FakeApifyClient, op: String, args: Value) -> Result<Value, ApifyError> {
    match op.as_str() {
        "fail_next" => fake.fail_next(apify_failure(text(&args[0]))),
        "enqueue_items" => fake.enqueue_items(items(&args[0]), args[1].as_str())?,
        "set_actor_items" => fake.set_actor_items(&text(&args[0]), items(&args[1]))?,
        "set_actor_error" => {
            fake.set_actor_error(&text(&args[0]), optional(&args[1]).map(apify_failure))?;
        }
        "run_actor_sync_items" => {
            let input: &Map<String, Value> = args[1].as_object().expect("an input");
            return Ok(json!(
                fake.run_actor_sync_items(&text(&args[0]), input, args[2].as_f64())
                    .await?
            ));
        }
        other => panic!("unknown op {other}"),
    }
    Ok(Value::Null)
}

#[tokio::test]
async fn apify_fake() {
    let recorded: Value = section("apify");
    let fake: FakeApifyClient = FakeApifyClient::default();
    replay(&recorded, |op, args| {
        let step = apify_step(fake.clone(), op, args);
        async move {
            step.await.map_err(|error| match error {
                ApifyError::Invalid(message) => invalid(message),
                ApifyError::Request(error) => failed(error.message.unwrap_or_default()),
            })
        }
    })
    .await;
    assert_eq!(json!(fake.calls()), recorded["calls"]);
    let recorded_calls: Value = fake
        .recorded_calls()
        .into_iter()
        .map(|call| json!([call.actor_id, call.run_input, call.timeout]))
        .collect();
    assert_eq!(recorded_calls, recorded["state"]);
}

#[test]
fn csrf_tokens() {
    for case in section("csrf_tokens").as_array().expect("cases") {
        match admin_csrf_token(&text(&case["page"])) {
            Ok(token) => assert_eq!(token, case["token"]),
            Err(error) => assert_eq!(error.to_string(), case["error"]),
        }
    }
}
