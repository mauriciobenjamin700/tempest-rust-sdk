//! `KafkaSettings`: seeds, transport security and SASL credentials.

use serde::Serialize;
use serde_json::Value;

use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors};
use crate::settings::values::enum_member;
use crate::settings::{SecretStr, Settings, SettingsField};

/// How a Kafka client reaches the brokers, Kafka's `security.protocol`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
pub enum KafkaSecurityProtocolEnum {
    /// `PLAINTEXT`: no TLS, no authentication. The development default.
    #[default]
    #[serde(rename = "PLAINTEXT")]
    Plaintext,
    /// `SSL`: TLS, optionally with a client certificate (mutual TLS).
    #[serde(rename = "SSL")]
    Ssl,
    /// `SASL_PLAINTEXT`: SASL over an unencrypted connection; the `PLAIN`
    /// mechanism sends the password in clear.
    #[serde(rename = "SASL_PLAINTEXT")]
    SaslPlaintext,
    /// `SASL_SSL`: SASL over TLS.
    #[serde(rename = "SASL_SSL")]
    SaslSsl,
}

impl KafkaSecurityProtocolEnum {
    const CHOICES: [(&'static str, Self); 4] = [
        ("PLAINTEXT", Self::Plaintext),
        ("SSL", Self::Ssl),
        ("SASL_PLAINTEXT", Self::SaslPlaintext),
        ("SASL_SSL", Self::SaslSsl),
    ];

    /// The member value, as configured.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plaintext => "PLAINTEXT",
            Self::Ssl => "SSL",
            Self::SaslPlaintext => "SASL_PLAINTEXT",
            Self::SaslSsl => "SASL_SSL",
        }
    }

    /// Whether the protocol wraps the connection in TLS (`SSL`,
    /// `SASL_SSL`).
    #[must_use]
    pub const fn uses_tls(self) -> bool {
        matches!(self, Self::Ssl | Self::SaslSsl)
    }

    /// Whether the protocol authenticates with SASL (`SASL_PLAINTEXT`,
    /// `SASL_SSL`).
    #[must_use]
    pub const fn uses_sasl(self) -> bool {
        matches!(self, Self::SaslPlaintext | Self::SaslSsl)
    }
}

impl FromInput for KafkaSecurityProtocolEnum {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        enum_member(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for KafkaSecurityProtocolEnum {}

/// The SASL mechanism that authenticates the client, Kafka's
/// `sasl.mechanism`. Read only under a `SASL_*` protocol.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
pub enum KafkaSaslMechanismEnum {
    /// `PLAIN`: username and password as they are; only safe over TLS.
    #[default]
    #[serde(rename = "PLAIN")]
    Plain,
    /// `SCRAM-SHA-256`: salted challenge-response with SHA-256.
    #[serde(rename = "SCRAM-SHA-256")]
    ScramSha256,
    /// `SCRAM-SHA-512`: salted challenge-response with SHA-512.
    #[serde(rename = "SCRAM-SHA-512")]
    ScramSha512,
}

impl KafkaSaslMechanismEnum {
    const CHOICES: [(&'static str, Self); 3] = [
        ("PLAIN", Self::Plain),
        ("SCRAM-SHA-256", Self::ScramSha256),
        ("SCRAM-SHA-512", Self::ScramSha512),
    ];

    /// The member value, as configured.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "PLAIN",
            Self::ScramSha256 => "SCRAM-SHA-256",
            Self::ScramSha512 => "SCRAM-SHA-512",
        }
    }
}

impl FromInput for KafkaSaslMechanismEnum {
    fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
        enum_member(input, &Self::CHOICES, loc, errors)
    }
}

impl SettingsField for KafkaSaslMechanismEnum {}

/// Kafka connection configuration. Each field reads the variable of the
/// same name in upper case; the defaults reach a local broker on
/// `localhost:9092` with no TLS and no authentication.
///
/// The build refuses a combination the protocol would silently ignore: a
/// `SASL_*` protocol without `KAFKA_SASL_USERNAME`, a `KAFKA_SSL_*` file
/// under a protocol without TLS, or `KAFKA_SSL_KEYFILE` without
/// `KAFKA_SSL_CERTFILE`. In `ENV=production` (see
/// [`EnvironmentSettings`](super::EnvironmentSettings)) the password must
/// not travel in clear (`SASL_PLAINTEXT` with `PLAIN`) nor be empty under
/// SASL.
#[derive(Debug, Clone, PartialEq, Eq, Settings)]
#[settings(
    model_validator = Self::refuse_inconsistent_kafka_security,
    production_violations = Self::clear_password_in_production,
)]
pub struct KafkaSettings {
    /// `KAFKA_BOOTSTRAP_SERVERS`: `host:port` seeds as a JSON list, at
    /// least one. Default: `["localhost:9092"]`.
    #[settings(default = vec!["localhost:9092".to_owned()], min_length = 1)]
    pub kafka_bootstrap_servers: Vec<String>,
    /// `KAFKA_CLIENT_ID`: the name the client reports to the brokers;
    /// `None` keeps the client library's default. Default: `None`.
    pub kafka_client_id: Option<String>,
    /// `KAFKA_SECURITY_PROTOCOL`: transport security. Default: `PLAINTEXT`.
    #[settings(default)]
    pub kafka_security_protocol: KafkaSecurityProtocolEnum,
    /// `KAFKA_SASL_MECHANISM`: read under `SASL_PLAINTEXT` / `SASL_SSL`.
    /// Default: `PLAIN`.
    #[settings(default)]
    pub kafka_sasl_mechanism: KafkaSaslMechanismEnum,
    /// `KAFKA_SASL_USERNAME`: required under a `SASL_*` protocol. Default:
    /// `""`.
    #[settings(default)]
    pub kafka_sasl_username: String,
    /// `KAFKA_SASL_PASSWORD`: masked in `Debug` and in the dump. Default:
    /// empty.
    #[settings(default)]
    pub kafka_sasl_password: SecretStr,
    /// `KAFKA_SSL_CAFILE`: PEM bundle of the CAs that sign the broker
    /// certificate; `None` trusts the system store. Default: `None`.
    pub kafka_ssl_cafile: Option<String>,
    /// `KAFKA_SSL_CERTFILE`: PEM client certificate, for mutual TLS.
    /// Default: `None`.
    pub kafka_ssl_certfile: Option<String>,
    /// `KAFKA_SSL_KEYFILE`: PEM private key of the client certificate;
    /// `None` reads it from `KAFKA_SSL_CERTFILE`. Default: `None`.
    pub kafka_ssl_keyfile: Option<String>,
    /// `KAFKA_SSL_KEY_PASSWORD`: password of an encrypted
    /// `KAFKA_SSL_KEYFILE`; empty for an unencrypted key. Default: empty.
    #[settings(default)]
    pub kafka_ssl_key_password: SecretStr,
}

/// Whether an optional path is set to something: Python's truthiness, so
/// `""` counts as unset.
fn is_set(value: Option<&String>) -> bool {
    value.is_some_and(|text| !text.is_empty())
}

impl KafkaSettings {
    /// Refuse a combination the selected protocol would ignore.
    fn refuse_inconsistent_kafka_security(&self) -> Result<(), String> {
        let protocol: KafkaSecurityProtocolEnum = self.kafka_security_protocol;
        if protocol.uses_sasl() && self.kafka_sasl_username.is_empty() {
            return Err(format!(
                "KAFKA_SECURITY_PROTOCOL={} authenticates with SASL; set KAFKA_SASL_USERNAME (and \
                 KAFKA_SASL_PASSWORD).",
                protocol.as_str()
            ));
        }
        let tls_files: Vec<&str> = [
            ("KAFKA_SSL_CAFILE", self.kafka_ssl_cafile.as_ref()),
            ("KAFKA_SSL_CERTFILE", self.kafka_ssl_certfile.as_ref()),
            ("KAFKA_SSL_KEYFILE", self.kafka_ssl_keyfile.as_ref()),
        ]
        .into_iter()
        .filter(|(_, value)| is_set(*value))
        .map(|(name, _)| name)
        .collect();
        if !tls_files.is_empty() && !protocol.uses_tls() {
            return Err(format!(
                "{} set, but KAFKA_SECURITY_PROTOCOL={} has no TLS; use SSL or SASL_SSL, or drop \
                 the file.",
                tls_files.join(", "),
                protocol.as_str()
            ));
        }
        if is_set(self.kafka_ssl_keyfile.as_ref()) && !is_set(self.kafka_ssl_certfile.as_ref()) {
            return Err(
                "KAFKA_SSL_KEYFILE set without KAFKA_SSL_CERTFILE: the key belongs to a client \
                 certificate."
                    .to_owned(),
            );
        }
        Ok(())
    }

    /// Refuse a password that travels in clear, or an empty one under SASL.
    fn clear_password_in_production(&self, mut violations: Vec<String>) -> Vec<String> {
        let protocol: KafkaSecurityProtocolEnum = self.kafka_security_protocol;
        if protocol == KafkaSecurityProtocolEnum::SaslPlaintext
            && self.kafka_sasl_mechanism == KafkaSaslMechanismEnum::Plain
        {
            violations.push(
                "KAFKA_SECURITY_PROTOCOL: SASL_PLAINTEXT with the PLAIN mechanism sends the \
                 password unencrypted; use SASL_SSL"
                    .to_owned(),
            );
        }
        if protocol.uses_sasl() && self.kafka_sasl_password.get_secret_value().is_empty() {
            violations.push("KAFKA_SASL_PASSWORD: empty under a SASL security protocol".to_owned());
        }
        violations
    }
}
