"""Record the fakes of ``tempest_fastapi_sdk.testing`` for the Rust contract tests.

Imported by ``scripts/python_fixtures.py``, which writes the result to
``crates/tempest-rust-sdk/tests/fixtures/testing_fakes.json``.

Each section is one fake driven through a list of steps. A step is
``{"op", "args", "result"}``: the Rust test runs ``op`` with ``args`` on its
own fake and compares the result. The section ends with ``calls`` (the call
log) and ``state`` (what the fake kept).
"""

from __future__ import annotations

import asyncio
import json
from datetime import timedelta
from typing import Any

from python_testing_fakes_genai_fixtures import record_genai_fakes
from python_testing_fakes_geo_fixtures import record_geo_fakes
from python_testing_fakes_support import drive, http_failure, plain
from tempest_fastapi_sdk.exceptions import ApifyRequestException, LinkedInUnauthorizedException
from tempest_fastapi_sdk.integrations.messaging.zap import (
    AcceptedResponseStatus,
    SendTextRequest,
    ZapInboundMediaTypeEnum,
    ZapWebhookEventEnum,
)
from tempest_fastapi_sdk.integrations.social.linkedin import (
    LinkedInArticleContentSchema,
    LinkedInFeedDistributionEnum,
    LinkedInLifecycleStateEnum,
    LinkedInVisibilityEnum,
)
from tempest_fastapi_sdk.push import PushDevice, PushPayloadSchema
from tempest_fastapi_sdk.testing import admin_csrf_token
from tempest_fastapi_sdk.testing.fakes import (
    FakeEmailUtils,
    FakeObjectStorageClient,
    FakePushDispatcher,
)
from tempest_fastapi_sdk.testing.fakes.storage import DEFAULT_FAKE_BUCKET, FAKE_STREAM_CHUNK_SIZE
from tempest_integrations.testing import (
    FakeApifyClient,
    FakeLinkedInClient,
    FakeRevenueCatClient,
    FakeZapClient,
    make_zap_inbound,
    make_zap_status,
    sign_zap_webhook,
)


async def record_storage_fake() -> dict[str, Any]:
    """Drive ``FakeObjectStorageClient``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeObjectStorageClient()

    async def queue(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def refuse(*keys: str) -> None:
        fake.fail_delete(*keys)

    async def put(key: str, data: str, bucket: str | None, content_type: str) -> str:
        return await fake.put_object(
            key, data.encode(), bucket=bucket, content_type=content_type, metadata={"owner": key}
        )

    async def stat(key: str, bucket: str | None) -> dict[str, Any]:
        found = await fake.stat_object(key, bucket=bucket)
        return {
            "bucket": found.bucket,
            "key": found.key,
            "size": found.size,
            "etag": found.etag,
            "content_type": found.content_type,
            "metadata": found.metadata,
        }

    async def stream(key: str, chunk_size: int, offset: int, length: int | None) -> list[str]:
        chunks = await fake.stream_object(
            key, chunk_size=chunk_size, offset=offset, length=length
        )
        return [chunk.decode() async for chunk in chunks]

    async def get_url(
        key: str,
        bucket: str | None,
        seconds: int,
        filename: str | None,
        media_type: str | None,
        as_attachment: bool | None,
    ) -> str:
        return await fake.presigned_get_url(
            key,
            bucket=bucket,
            expires=timedelta(seconds=seconds),
            filename=filename,
            media_type=media_type,
            as_attachment=as_attachment,
        )

    async def put_url(key: str) -> str:
        return await fake.presigned_put_url(key)

    async def post(
        key: str, max_bytes: int, min_bytes: int, content_type: str | None
    ) -> dict[str, Any]:
        policy = await fake.presigned_post_policy(
            key, max_bytes=max_bytes, min_bytes=min_bytes, content_type=content_type
        )
        return {"url": policy.url, "max_bytes": policy.max_bytes, "fields": dict(policy.fields)}

    async def listed(prefix: str, bucket: str | None) -> list[str]:
        return await fake.list_objects(prefix, bucket=bucket)

    async def remove(key: str) -> None:
        await fake.remove_object(key)

    async def remove_many(*keys: str) -> list[list[str]]:
        errors = await fake.remove_objects(keys)
        return [[error.key, error.code, error.message] for error in errors]

    steps = await drive(
        {
            "fail_next": queue,
            "fail_delete": refuse,
            "put_object": put,
            "stat_object": stat,
            "stream_object": stream,
            "presigned_get_url": get_url,
            "presigned_put_url": put_url,
            "presigned_post_policy": post,
            "list_objects": listed,
            "remove_object": remove,
            "remove_objects": remove_many,
        },
        [
            ("put_object", ["b/two.txt", "0123456789", None, "text/plain"]),
            ("put_object", ["a/one.txt", "", None, "application/octet-stream"]),
            ("put_object", ["a/one.txt", "olá", "other", "text/plain"]),
            ("put_object", ["a/three.txt", "3", "", "text/plain"]),
            ("fail_next", ["down"]),
            ("fail_next", ["down again"]),
            ("stat_object", ["b/two.txt", None]),
            ("put_object", ["lost.txt", "x", None, "text/plain"]),
            ("stat_object", ["b/two.txt", None]),
            ("stat_object", ["a/one.txt", "other"]),
            ("stat_object", ["nope", None]),
            ("stat_object", ["a/one.txt", "no-bucket"]),
            ("stream_object", ["b/two.txt", 4, 0, None]),
            ("stream_object", ["b/two.txt", 4, 3, 5]),
            ("stream_object", ["b/two.txt", 4, 8, 99]),
            ("stream_object", ["b/two.txt", 4, 99, None]),
            ("stream_object", ["a/one.txt", 4, 0, None]),
            ("stream_object", ["b/two.txt", 4, 0, 0]),
            ("stream_object", ["b/two.txt", 0, 0, None]),
            ("stream_object", ["nope", 4, 0, None]),
            ("presigned_get_url", ["b/two.txt", None, 3600, None, None, None]),
            ("presigned_get_url", ["b/two.txt", "other", 60, "relatório.pdf", None, None]),
            ("presigned_get_url", ["b/two.txt", None, 60, None, "application/pdf", False]),
            ("presigned_get_url", ["b/two.txt", None, 60, None, "not a type", None]),
            ("presigned_put_url", ["b/two.txt"]),
            ("presigned_post_policy", ["b/two.txt", 10, 1, "image/png"]),
            ("presigned_post_policy", ["b/two.txt", 10, 0, None]),
            ("presigned_post_policy", ["b/two.txt", 0, 0, None]),
            ("presigned_post_policy", ["b/two.txt", 1, 2, None]),
            ("list_objects", ["", None]),
            ("list_objects", ["a/", None]),
            ("list_objects", ["", "no-bucket"]),
            ("fail_delete", ["b/two.txt"]),
            ("remove_object", ["b/two.txt"]),
            ("remove_object", ["nope"]),
            ("remove_object", ["a/one.txt"]),
            ("remove_objects", ["a/three.txt", "b/two.txt", "a/three.txt", "b/two.txt", "nope"]),
            ("list_objects", ["", None]),
        ],
    )
    return {
        "defaults": {"bucket": DEFAULT_FAKE_BUCKET, "chunk_size": FAKE_STREAM_CHUNK_SIZE},
        "steps": steps,
        "calls": fake.calls,
        "state": {
            "objects": plain(dict(fake.objects)),
            "other": plain(dict(fake.bucket_objects("other"))),
            "absent": plain(dict(fake.bucket_objects("absent"))),
            "deleted": fake.deleted,
        },
    }


async def record_zap_fake(status: AcceptedResponseStatus | None) -> dict[str, Any]:
    """Drive ``FakeZapClient``.

    Args:
        status (AcceptedResponseStatus | None): The status it answers.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeZapClient(status=status, media={"seeded": b"first"}, id_prefix="msg-")

    async def queue(kind: str) -> None:
        fake.fail_next(http_failure(kind))

    async def send(to: str, text: str, reply_to: str | None, key: str | None) -> Any:
        body = SendTextRequest(to=to, text=text, reply_to=reply_to)
        return await fake.send_text(body=body, idempotency_key=key)

    async def set_media(message_id: str, data: str) -> None:
        fake.set_media(message_id, data.encode())

    async def media(message_id: str) -> bytes:
        return await fake.get_message_media(message_id)

    async def sent_to(to: str) -> list[str]:
        return [item.text for item in fake.sent_to(to)]

    steps = await drive(
        {
            "fail_next": queue,
            "send_text": send,
            "set_media": set_media,
            "get_message_media": media,
            "sent_to": sent_to,
        },
        [
            ("send_text", ["5511999999999", "one", None, None]),
            ("send_text", ["5511999999999", "two", "msg-9", "key-1"]),
            ("send_text", ["5511888888888", "other body", None, "key-1"]),
            ("send_text", ["5511888888888", "three", None, "key-2"]),
            ("fail_next", ["503"]),
            ("fail_next", ["read_timeout"]),
            ("fail_next", ["connect"]),
            ("send_text", ["5511888888888", "lost", None, "key-3"]),
            ("get_message_media", ["seeded"]),
            ("send_text", ["5511888888888", "lost", None, "key-3"]),
            ("send_text", ["5511888888888", "four", None, "key-3"]),
            ("get_message_media", ["seeded"]),
            ("get_message_media", ["odd/id 1"]),
            ("set_media", ["odd/id 1", "second"]),
            ("get_message_media", ["odd/id 1"]),
            ("sent_to", ["5511888888888"]),
            ("sent_to", ["5500000000000"]),
        ],
    )
    return {
        "status": status and status.value,
        "steps": steps,
        "calls": fake.calls,
        "state": [
            {
                "to": item.to,
                "text": item.text,
                "reply_to": item.reply_to,
                "idempotency_key": item.idempotency_key,
                "outbound_id": item.outbound_id,
                "status": item.status and item.status.value,
            }
            for item in fake.sent
        ],
    }


def record_zap_webhooks() -> dict[str, Any]:
    """Record the webhook builders and the signature.

    Returns:
        dict[str, Any]: The section.
    """

    def wire(message: Any) -> Any:
        return message.model_dump(mode="json", by_alias=True)

    statuses: list[dict[str, Any]] = []
    for status in AcceptedResponseStatus:
        try:
            statuses.append({"status": status.value, "ok": wire(make_zap_status(status=status))})
        except ValueError as error:
            statuses.append({"status": status.value, "error": str(error)})
    body = json.dumps({"event": "message.received", "text": "olá"}, ensure_ascii=False)
    try:
        sign_zap_webhook(b"{}", "  ")
        blank: str | None = None
    except ValueError as error:
        blank = str(error)
    return {
        "inbound": wire(make_zap_inbound()),
        "inbound_media": wire(
            make_zap_inbound(
                message_id="m-2",
                from_="123@lid",
                chat_key=None,
                push_name=None,
                text=None,
                media_type=ZapInboundMediaTypeEnum.IMAGE,
                media_url="https://media.test/1",
            )
        ),
        "statuses": statuses,
        "status_event": wire(
            make_zap_status(
                status=AcceptedResponseStatus.QUEUED, event=ZapWebhookEventEnum.MESSAGE_SENT
            )
        ),
        "signature": {
            "body": body,
            "secret": "webhook-secret",
            "header": sign_zap_webhook(body.encode(), "webhook-secret"),
        },
        "blank_secret": blank,
    }


async def record_revenuecat_fake() -> dict[str, Any]:
    """Drive ``FakeRevenueCatClient``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeRevenueCatClient()

    async def queue(kind: str) -> None:
        fake.fail_next(http_failure(kind))

    async def set_subscriber(app_user_id: str, subscriber: dict[str, Any]) -> None:
        fake.set_subscriber(app_user_id, subscriber)

    async def get(app_user_id: str) -> Any:
        found = (await fake.get_subscriber(app_user_id)).subscriber
        return {**found.model_dump(mode="json"), "attributes": found.subscriber_attributes}

    subscriber: dict[str, Any] = {
        "original_app_user_id": "user-1",
        "first_seen": "2026-01-02T03:04:05Z",
        "entitlements": {
            "pro": {
                "expires_date": "2026-02-02T03:04:05Z",
                "product_identifier": "pro_monthly",
                "purchase_date": "2026-01-02T03:04:05Z",
            }
        },
        "subscriptions": {"pro_monthly": {"store": "play_store", "is_sandbox": True}},
        "subscriber_attributes": {"$email": {"value": "ana@example.test"}},
        "new_field": 7,
    }
    steps = await drive(
        {"fail_next": queue, "set_subscriber": set_subscriber, "get_subscriber": get},
        [
            ("get_subscriber", ["user-1"]),
            ("set_subscriber", ["user-1", subscriber]),
            ("set_subscriber", ["odd/id 1", {}]),
            ("get_subscriber", ["user-1"]),
            ("get_subscriber", ["odd/id 1"]),
            ("fail_next", ["500"]),
            ("fail_next", ["read_timeout"]),
            ("get_subscriber", ["user-1"]),
            ("get_subscriber", ["user-1"]),
            ("set_subscriber", ["user-1", {"original_app_user_id": "renamed"}]),
            ("get_subscriber", ["user-1"]),
        ],
    )
    return {"steps": steps, "calls": fake.calls, "state": fake.requested}


async def record_linkedin_fake() -> dict[str, Any]:
    """Drive ``FakeLinkedInClient``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeLinkedInClient()

    async def queue() -> None:
        fake.fail_next(LinkedInUnauthorizedException())

    async def publish(author: str, commentary: str, content: dict[str, Any] | None) -> Any:
        content = content or {}
        article = content.get("article")
        return await fake.publish_post(
            author,
            commentary,
            visibility=LinkedInVisibilityEnum(content.get("visibility", "PUBLIC")),
            distribution=LinkedInFeedDistributionEnum(content.get("distribution", "MAIN_FEED")),
            lifecycle_state=LinkedInLifecycleStateEnum(
                content.get("lifecycle_state", "PUBLISHED")
            ),
            article=article and LinkedInArticleContentSchema(**article),
            media_urn=content.get("media_urn"),
            alt_text=content.get("alt_text"),
        )

    async def upload(owner: str, data: str, content_type: str) -> str:
        return await fake.upload_image(owner, data.encode(), content_type=content_type)

    async def delete(post_urn: str) -> None:
        await fake.delete_post(post_urn)

    steps = await drive(
        {
            "fail_next": queue,
            "publish_post": publish,
            "upload_image": upload,
            "delete_post": delete,
        },
        [
            ("publish_post", ["urn:li:person:abc", "Olá, mundo", None]),
            ("upload_image", ["urn:li:organization:42", "png-bytes", " image/png "]),
            ("upload_image", ["urn:li:person:abc", "jpeg", "image/jpeg"]),
            (
                "publish_post",
                [
                    "urn:li:organization:42",
                    "",
                    {
                        "media_urn": "urn:li:image:fake-1",
                        "alt_text": "A chart",
                        "visibility": "CONNECTIONS",
                        "distribution": "NONE",
                        "lifecycle_state": "DRAFT",
                    },
                ],
            ),
            ("fail_next", []),
            ("publish_post", ["urn:li:person:abc", "lost", None]),
            ("fail_next", []),
            ("upload_image", ["urn:li:person:abc", "lost", "image/jpeg"]),
            (
                "publish_post",
                [
                    "urn:li:person:abc",
                    "Read this",
                    {
                        "article": {
                            "source": "https://example.test/post",
                            "title": "A post",
                            "description": "About it",
                        }
                    },
                ],
            ),
            ("upload_image", ["urn:li:person:abc", "third", "image/gif"]),
            ("delete_post", ["urn:li:share:fake-1"]),
        ],
    )
    return {
        "steps": steps,
        "calls": fake.calls,
        "state": {
            "published_posts": [
                {"post_urn": post.post_urn, "payload": plain(post.payload)}
                for post in fake.published_posts
            ],
            "uploaded_images": [
                {
                    "image_urn": image.image_urn,
                    "owner_urn": image.owner_urn,
                    "data": image.data.decode(),
                    "content_type": image.content_type,
                }
                for image in fake.uploaded_images
            ],
            "deleted_posts": fake.deleted_posts,
        },
    }


async def record_push_fake() -> dict[str, Any]:
    """Drive ``FakePushDispatcher``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakePushDispatcher()

    async def queue(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def send(platform: str, token: str, title: str) -> None:
        await fake.send(PushDevice(platform=platform, token=token), PushPayloadSchema(title=title))

    async def sent_to(token: str) -> list[str | None]:
        return [push.payload.title for push in fake.sent_to(token)]

    steps = await drive(
        {"fail_next": queue, "send": send, "sent_to": sent_to},
        [
            ("send", ["android", "token-a", "one"]),
            ("fail_next", ["gone"]),
            ("send", ["ios", "token-b", "lost"]),
            ("send", ["ios", "token-b", "two"]),
            ("send", ["android", "token-a", "three"]),
            ("sent_to", ["token-a"]),
            ("sent_to", ["token-c"]),
        ],
    )
    return {
        "platforms": {
            "default": sorted(fake.platforms),
            "empty": sorted(FakePushDispatcher(platforms=set()).platforms),
            "ios": sorted(FakePushDispatcher(platforms={"ios"}).platforms),
        },
        "steps": steps,
        "calls": fake.calls,
        "state": [[push.device.platform, push.device.token, push.payload.title] for push in fake.sent],
    }


async def record_email_fake() -> dict[str, Any]:
    """Drive ``FakeEmailUtils``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeEmailUtils()

    async def queue(message: str) -> None:
        fake.fail_next(RuntimeError(message))

    async def send(to: list[str], subject: str, body: str, options: dict[str, Any]) -> None:
        await fake.send(to, subject, body, **options)

    async def sent_to(address: str) -> list[str]:
        return [message.subject for message in fake.sent_to(address)]

    steps = await drive(
        {"fail_next": queue, "send": send, "sent_to": sent_to},
        [
            ("send", [["a@example.test"], "one", "Hi", {}]),
            (
                "send",
                [
                    ["a@example.test", "b@example.test"],
                    "two",
                    "Hi",
                    {
                        "html": "<p>Hi</p>",
                        "cc": ["c@example.test"],
                        "bcc": ["d@example.test"],
                        "reply_to": "r@example.test",
                        "from_addr": "me@example.test",
                    },
                ],
            ),
            ("fail_next", ["smtp down"]),
            ("send", [["a@example.test"], "lost", "Hi", {}]),
            ("send", [["d@example.test"], "three", "Hi", {}]),
            ("sent_to", ["a@example.test"]),
            ("sent_to", ["d@example.test"]),
            ("sent_to", ["r@example.test"]),
        ],
    )
    return {
        "from_addr": fake.from_addr,
        "steps": steps,
        "state": [
            {
                "to": list(message.to),
                "subject": message.subject,
                "body": message.body,
                "html": message.html,
                "cc": list(message.cc),
                "bcc": list(message.bcc),
                "reply_to": message.reply_to,
                "from_addr": message.from_addr,
            }
            for message in fake.outbox
        ],
    }


async def record_apify_fake() -> dict[str, Any]:
    """Drive ``FakeApifyClient``.

    Returns:
        dict[str, Any]: The section.
    """
    fake = FakeApifyClient()

    async def queue(message: str) -> None:
        fake.fail_next(ApifyRequestException(message=message))

    async def enqueue(items: list[dict[str, Any]], actor_id: str | None) -> None:
        fake.enqueue_items(items, actor_id=actor_id)

    async def set_items(actor_id: str, items: list[dict[str, Any]]) -> None:
        fake.set_actor_items(actor_id, items)

    async def set_error(actor_id: str, message: str | None) -> None:
        fake.set_actor_error(actor_id, message and ApifyRequestException(message=message))

    async def run(actor_id: str, run_input: dict[str, Any], timeout: float | None) -> Any:
        return await fake.run_actor_sync_items(actor_id, run_input, timeout=timeout)

    steps = await drive(
        {
            "fail_next": queue,
            "enqueue_items": enqueue,
            "set_actor_items": set_items,
            "set_actor_error": set_error,
            "run_actor_sync_items": run,
        },
        [
            ("run_actor_sync_items", ["apify/a", {"q": 1}, None]),
            ("enqueue_items", [[{"n": "default"}], None]),
            ("enqueue_items", [[{"n": "queued 1"}], "apify/a"]),
            ("enqueue_items", [[{"n": "queued 2"}], "apify~a"]),
            ("set_actor_items", ["apify/a", [{"n": "set"}]]),
            ("set_actor_error", ["apify/b", "actor down"]),
            ("fail_next", ["queued failure"]),
            ("run_actor_sync_items", ["apify/a", {}, 5.0]),
            ("run_actor_sync_items", ["apify/b", {}, 5.0]),
            ("run_actor_sync_items", ["apify/a", {}, 5.0]),
            ("run_actor_sync_items", ["apify/a", {}, None]),
            ("run_actor_sync_items", ["apify/a", {}, None]),
            ("run_actor_sync_items", ["apify/a", {}, None]),
            ("set_actor_error", ["apify/b", None]),
            ("run_actor_sync_items", ["apify/b", {}, None]),
            ("run_actor_sync_items", ["apify/b", {}, None]),
            ("run_actor_sync_items", ["../b", {}, None]),
            ("run_actor_sync_items", ["apify/b", {}, 0.0]),
            ("enqueue_items", [[], "a/b/c"]),
            ("set_actor_items", ["", []]),
            ("set_actor_error", ["..", None]),
        ],
    )
    return {
        "steps": steps,
        "calls": fake.calls,
        "state": [[call.actor_id, call.run_input, call.timeout] for call in fake.recorded_calls],
    }


def record_csrf_tokens() -> list[dict[str, Any]]:
    """Record ``admin_csrf_token`` over a few pages.

    Returns:
        list[dict[str, Any]]: Each page with its token or its error.
    """
    cases: list[dict[str, Any]] = []
    for page in (
        '<input type="hidden" name="csrf_token" value="abc">',
        '<input name="csrf_token"\n   value="first"><input name="csrf_token" value="second">',
        '<input name="csrf_token" value="">',
        '<input value="abc" name="csrf_token">',
        "",
    ):
        try:
            cases.append({"page": page, "token": admin_csrf_token(page)})
        except ValueError as error:
            cases.append({"page": page, "error": str(error)})
    return cases


async def record_all() -> dict[str, Any]:
    """Drive every fake.

    Returns:
        dict[str, Any]: The sections, by name.
    """
    return {
        "csrf_tokens": record_csrf_tokens(),
        "storage": await record_storage_fake(),
        "zap": await record_zap_fake(AcceptedResponseStatus.SENT),
        "zap_not_persistent": await record_zap_fake(None),
        "zap_webhooks": record_zap_webhooks(),
        "revenuecat": await record_revenuecat_fake(),
        "linkedin": await record_linkedin_fake(),
        "push": await record_push_fake(),
        "email": await record_email_fake(),
        "apify": await record_apify_fake(),
        **await record_geo_fakes(),
        **await record_genai_fakes(),
    }


def record_testing_fakes() -> dict[str, Any]:
    """Record every fake of ``tempest_fastapi_sdk.testing`` in scope.

    Returns:
        dict[str, Any]: The content of ``testing_fakes.json``.
    """
    return asyncio.run(record_all())


if __name__ == "__main__":
    print(json.dumps(record_testing_fakes(), ensure_ascii=False, indent=2))
