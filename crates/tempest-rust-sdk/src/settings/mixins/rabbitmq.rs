//! `RabbitMqSettings`: the `RabbitMQ` broker.

use crate::settings::Settings;

/// `RabbitMQ` broker configuration: the Python `RabbitMQSettings`. Each
/// field reads the variable of the same name in upper case.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
pub struct RabbitMqSettings {
    /// `RABBITMQ_URL`: `amqp://user:pass@host:port/vhost` connection URL.
    /// Default: `amqp://guest:guest@localhost:5672/`.
    #[settings(default = "amqp://guest:guest@localhost:5672/")]
    pub rabbitmq_url: String,
    /// `RABBITMQ_PREFETCH_COUNT`: unacknowledged messages a consumer may
    /// hold, at least 1. Default: `10`.
    #[settings(default = 10, ge = 1)]
    pub rabbitmq_prefetch_count: i64,
}
