//! `docker-compose.yaml` for the features a scaffolded service uses.
//!
//! Port of `tempest_fastapi_sdk.cli.docker_compose`. Postgres is always
//! there; `cache` / `tasks-redis` add Redis, `queue` / `tasks` `RabbitMQ`,
//! `minio` MinIO and its bucket bootstrap, `email` `MailHog`. The service
//! itself is the `api` service behind the `prod` profile. Two lines
//! differ from Python (D45): the `api` health probe runs `curl`, where
//! Python's image runs `python -c`, and the `.env.example` comment names
//! the `postgres` feature where Python's names `asyncpg`.

use std::collections::BTreeSet;
use std::fmt::Write as _;

/// Ported from `tempest_fastapi_sdk`'s `POSTGRES_IMAGE`.
pub const POSTGRES_IMAGE: &str = "postgres:18-alpine";
/// Ported from `tempest_fastapi_sdk`'s `REDIS_IMAGE`.
pub const REDIS_IMAGE: &str = "redis:8-alpine";
/// Ported from `tempest_fastapi_sdk`'s `RABBITMQ_IMAGE`.
pub const RABBITMQ_IMAGE: &str = "rabbitmq:4-management-alpine";
/// Ported from `tempest_fastapi_sdk`'s `MINIO_IMAGE`.
pub const MINIO_IMAGE: &str = "quay.io/minio/minio:RELEASE.2024-12-13T22-19-12Z";
/// Ported from `tempest_fastapi_sdk`'s `MINIO_MC_IMAGE`.
pub const MINIO_MC_IMAGE: &str = "quay.io/minio/mc:RELEASE.2024-11-21T17-21-54Z";
/// Ported from `tempest_fastapi_sdk`'s `MAILHOG_IMAGE`.
pub const MAILHOG_IMAGE: &str = "mailhog/mailhog:v1.0.1";

/// Features whose runtime talks to Redis.
///
/// Ported from `tempest_fastapi_sdk`'s `REDIS_EXTRAS`.
pub const REDIS_EXTRAS: [&str; 2] = ["cache", "tasks-redis"];
/// Features whose runtime talks to `RabbitMQ`.
///
/// Ported from `tempest_fastapi_sdk`'s `RABBITMQ_EXTRAS`.
pub const RABBITMQ_EXTRAS: [&str; 2] = ["queue", "tasks"];

/// A comma-separated `--extras` value as a set: lowercased, trimmed,
/// blanks dropped.
#[must_use]
pub fn parse_extras(extras: &str) -> BTreeSet<String> {
    extras
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn any_of(extras: &BTreeSet<String>, names: &[&str]) -> bool {
    names.iter().any(|name| extras.contains(*name))
}

fn postgres_block(project: &str) -> String {
    let safe: String = project.replace('-', "_");
    format!(
        "  postgres:
    image: {POSTGRES_IMAGE}
    container_name: {project}-postgres
    restart: unless-stopped
    environment:
      # Read from .env (see .env.example); the :-default keeps the
      # stack bootable even before you copy .env.example to .env.
      POSTGRES_USER: ${{POSTGRES_USER:-app}}
      POSTGRES_PASSWORD: ${{POSTGRES_PASSWORD:-app}}
      POSTGRES_DB: ${{POSTGRES_DB:-{safe}}}
      # Postgres 14+ defaults to scram-sha-256 — leave the explicit
      # method off so the cluster picks the secure default.
    ports:
      - \"127.0.0.1:5432:5432\"
    volumes:
      # Postgres 18+ requires the mount at /var/lib/postgresql
      # (not /var/lib/postgresql/data). Wipe the old volume with
      # `docker compose down -v` when upgrading from 16.
      - postgres-data:/var/lib/postgresql
    healthcheck:
      test: [\"CMD-SHELL\", \"pg_isready -U ${{POSTGRES_USER:-app}} -d ${{POSTGRES_DB:-{safe}}}\"]
      interval: 5s
      timeout: 5s
      retries: 10
      start_period: 10s
"
    )
}

fn redis_block(project: &str) -> String {
    format!(
        "  redis:
    image: {REDIS_IMAGE}
    container_name: {project}-redis
    restart: unless-stopped
    command: [\"redis-server\", \"--appendonly\", \"yes\"]
    ports:
      - \"127.0.0.1:6379:6379\"
    volumes:
      - redis-data:/data
    healthcheck:
      test: [\"CMD\", \"redis-cli\", \"ping\"]
      interval: 5s
      timeout: 3s
      retries: 10
      start_period: 5s
"
    )
}

fn rabbitmq_block(project: &str) -> String {
    format!(
        "  rabbitmq:
    image: {RABBITMQ_IMAGE}
    container_name: {project}-rabbitmq
    restart: unless-stopped
    environment:
      # Read from .env (see .env.example); :-default keeps dev bootable.
      RABBITMQ_DEFAULT_USER: ${{RABBITMQ_DEFAULT_USER:-guest}}
      RABBITMQ_DEFAULT_PASS: ${{RABBITMQ_DEFAULT_PASS:-guest}}
      RABBITMQ_DEFAULT_VHOST: ${{RABBITMQ_DEFAULT_VHOST:-/}}
    ports:
      - \"127.0.0.1:5672:5672\"     # AMQP
      - \"127.0.0.1:15672:15672\"   # Management UI — http://localhost:15672 (guest/guest)
    volumes:
      - rabbitmq-data:/var/lib/rabbitmq
    healthcheck:
      test: [\"CMD\", \"rabbitmq-diagnostics\", \"-q\", \"ping\"]
      interval: 10s
      timeout: 10s
      retries: 6
      start_period: 30s
"
    )
}

fn minio_blocks(project: &str) -> String {
    format!(
        "  minio:
    image: {MINIO_IMAGE}
    container_name: {project}-minio
    restart: unless-stopped
    command: server /data --console-address \":9001\"
    environment:
      # Read from .env (see .env.example); :-default keeps dev bootable.
      MINIO_ROOT_USER: ${{MINIO_ROOT_USER:-minioadmin}}
      MINIO_ROOT_PASSWORD: ${{MINIO_ROOT_PASSWORD:-minioadmin}}
    ports:
      - \"127.0.0.1:9000:9000\"   # S3 API
      - \"127.0.0.1:9001:9001\"   # Web console — http://localhost:9001
    volumes:
      - minio-data:/data
    healthcheck:
      test: [\"CMD\", \"curl\", \"-f\", \"http://localhost:9000/minio/health/live\"]
      interval: 5s
      timeout: 5s
      retries: 10

  minio-bootstrap:
    image: {MINIO_MC_IMAGE}
    container_name: {project}-minio-bootstrap
    depends_on:
      minio:
        condition: service_healthy
    entrypoint: >
      /bin/sh -c \"
      mc alias set local http://minio:9000 ${{MINIO_ROOT_USER:-minioadmin}} ${{MINIO_ROOT_PASSWORD:-minioadmin}} &&
      mc mb -p local/uploads &&
      echo 'bucket ready'
      \"
"
    )
}

fn mailhog_block(project: &str) -> String {
    format!(
        "  mailhog:
    image: {MAILHOG_IMAGE}
    container_name: {project}-mailhog
    restart: unless-stopped
    ports:
      - \"127.0.0.1:1025:1025\"   # SMTP
      - \"127.0.0.1:8025:8025\"   # Web UI — http://localhost:8025
"
    )
}

/// The `api` service under the `prod` profile, with every host the `.env`
/// points at `localhost` re-pointed at the compose service name.
fn api_block(project: &str, extras: &BTreeSet<String>, port: u16) -> String {
    let safe: String = project.replace('-', "_");
    let mut environment: Vec<String> = vec![
        "      SERVER_HOST: 0.0.0.0".to_owned(),
        format!("      SERVER_PORT: \"{port}\""),
        format!(
            "      DATABASE_URL: postgresql+asyncpg://${{POSTGRES_USER:-app}}:${{POSTGRES_PASSWORD:-app}}@postgres:5432/${{POSTGRES_DB:-{safe}}}"
        ),
    ];
    let mut depends_on: Vec<String> =
        vec!["      postgres:\n        condition: service_healthy".to_owned()];
    if extras.contains("cache") {
        environment.push("      REDIS_URL: redis://redis:6379/0".to_owned());
    }
    if any_of(extras, &REDIS_EXTRAS) {
        depends_on.push("      redis:\n        condition: service_healthy".to_owned());
    }
    if any_of(extras, &RABBITMQ_EXTRAS) {
        let amqp: &str =
            "amqp://${RABBITMQ_DEFAULT_USER:-guest}:${RABBITMQ_DEFAULT_PASS:-guest}@rabbitmq:5672/";
        environment.push(format!("      RABBITMQ_URL: {amqp}"));
        if !extras.contains("tasks-redis") {
            environment.push(format!("      TASKIQ_BROKER_URL: {amqp}"));
        }
        depends_on.push("      rabbitmq:\n        condition: service_healthy".to_owned());
    }
    if extras.contains("tasks-redis") {
        environment.push("      TASKIQ_BROKER_URL: redis://redis:6379/0".to_owned());
    }
    if extras.contains("minio") {
        environment.push("      STORAGE_ENDPOINT: minio:9000".to_owned());
        depends_on.push("      minio:\n        condition: service_healthy".to_owned());
        depends_on.push(
            "      minio-bootstrap:\n        condition: service_completed_successfully".to_owned(),
        );
    }
    let mut block: String = String::from(
        "  api:
    # Only under `docker compose --profile prod up -d --build`;
    # plain `docker compose up -d` keeps running just the infra.
    profiles: [\"prod\"]
    build: .
",
    );
    let _ = write!(
        block,
        "    container_name: {project}-api
    restart: unless-stopped
    env_file: .env
    environment:
      # environment: wins over env_file. .env points every backend
      # at localhost (right for the host, wrong in a container), so
      # the hosts are re-pointed at the compose service names here.
      # SMTP_* is left to .env on purpose: MailHog is dev-only and
      # production mail goes through the real SMTP server.
{}
    ports:
      - \"{port}:{port}\"
    depends_on:
{}
    healthcheck:
      # The runtime image ships curl; readiness is 503 until the DB answers.
      test: [\"CMD\", \"curl\", \"-fsS\", \"http://127.0.0.1:{port}/health/readiness\"]
      interval: 10s
      timeout: 5s
      retries: 6
      start_period: 20s
",
        environment.join("\n"),
        depends_on.join("\n")
    );
    block
}

/// The `docker-compose.yaml` of `project` for the chosen features:
/// Python's `docker_compose.generate`.
#[must_use]
pub fn generate_compose(project: &str, extras: &str, port: u16) -> String {
    let extras: BTreeSet<String> = parse_extras(extras);
    let mut services: Vec<String> = vec![postgres_block(project)];
    let mut volumes: Vec<&str> = vec!["postgres-data"];
    if any_of(&extras, &REDIS_EXTRAS) {
        services.push(redis_block(project));
        volumes.push("redis-data");
    }
    if any_of(&extras, &RABBITMQ_EXTRAS) {
        services.push(rabbitmq_block(project));
        volumes.push("rabbitmq-data");
    }
    if extras.contains("minio") {
        services.push(minio_blocks(project));
        volumes.push("minio-data");
    }
    if extras.contains("email") {
        services.push(mailhog_block(project));
    }
    services.push(api_block(project, &extras, port));
    volumes.sort_unstable();
    let header: String = format!(
        "# docker-compose.yaml — generated by `tempest new` for `{project}`.
#
# Dev  (infra only, app on the host): docker compose up -d
# Prod (infra + app in containers):   docker compose --profile prod up -d --build
# Tear it down (keep data): docker compose --profile prod down
# Tear it down (wipe data): docker compose --profile prod down -v
#
# Infra ports are published on 127.0.0.1 only: the host's dev
# loop reaches them, nothing outside the host does. The api
# service talks to them over the compose network by name.
#
# Only services backing the SDK extras you chose are wired
# in here. Add others manually as the service grows.
#
# Credentials are NOT hardcoded — they resolve from the .env
# file next to this compose (see .env.example). The :-default
# in each ${{VAR:-default}} keeps the stack bootable before you
# copy .env.example to .env; set real secrets in .env for any
# non-throwaway deploy.

services:
"
    );
    let volumes_section: String =
        volumes
            .iter()
            .fold(String::from("\nvolumes:\n"), |mut section, name| {
                let _ = writeln!(section, "  {name}:");
                section
            });
    header + &services.join("\n") + &volumes_section
}

/// The `.env.example` lines of the wired services: Python's
/// `env_block_for`.
#[must_use]
pub fn env_block_for(extras: &str) -> String {
    let extras: BTreeSet<String> = parse_extras(extras);
    let mut blocks: String = String::from(
        "
# Postgres container credentials — read by docker compose.
# Change these before exposing port 5432 outside the host.
POSTGRES_USER=app
POSTGRES_PASSWORD=app
# POSTGRES_DB defaults to the project name; uncomment to override.
# POSTGRES_DB=app
# Uncomment to switch the host-run app from the default SQLite URL
# (host/port/db must match the credentials above; the postgres
# feature is already enabled). The prod profile's api service overrides
# this with the in-network postgres host on its own.
# DATABASE_URL=postgresql+asyncpg://app:app@localhost:5432/app
",
    );
    if extras.contains("cache") {
        blocks.push_str("\n# Redis (cache + IdempotencyMiddleware Redis store)\nREDIS_URL=redis://localhost:6379/0\n");
    }
    if any_of(&extras, &RABBITMQ_EXTRAS) {
        blocks.push_str(
            "
# RabbitMQ container credentials — read by docker compose.
RABBITMQ_DEFAULT_USER=guest
RABBITMQ_DEFAULT_PASS=guest
RABBITMQ_DEFAULT_VHOST=/
# Connection URLs consumed by the app (must match the creds above)
RABBITMQ_URL=amqp://guest:guest@localhost:5672/
",
        );
        if !extras.contains("tasks-redis") {
            blocks.push_str("TASKIQ_BROKER_URL=amqp://guest:guest@localhost:5672/\n");
        }
    }
    if extras.contains("tasks-redis") {
        blocks.push_str(
            "
# TaskIQ over Redis Streams ([tasks-redis]). Empty selects the
# in-memory broker, which runs every task inside the web process.
TASKIQ_BROKER_URL=redis://localhost:6379/0
",
        );
    }
    if extras.contains("minio") {
        blocks.push_str(
            "
# MinIO container credentials — read by docker compose.
MINIO_ROOT_USER=minioadmin
MINIO_ROOT_PASSWORD=minioadmin
# Connection settings consumed by the app (keys must match the
# root credentials above for the bundled single-user setup)
STORAGE_ENDPOINT=localhost:9000
STORAGE_ACCESS_KEY=minioadmin
STORAGE_SECRET_KEY=minioadmin
STORAGE_SECURE=false
STORAGE_REGION=us-east-1
STORAGE_DEFAULT_BUCKET=uploads
",
        );
    }
    if extras.contains("email") {
        blocks.push_str(
            "
# SMTP via MailHog (dev catch-all — UI at http://localhost:8025)
# Names match EmailSettings; MailHog speaks plain SMTP, so both
# TLS toggles are off (STARTTLS on a plain server would crash).
SMTP_HOST=localhost
SMTP_PORT=1025
SMTP_FROM_ADDR=noreply@localhost
SMTP_USE_TLS=false
SMTP_USE_SSL=false
",
        );
    }
    blocks
}
