//! Password hashing (bcrypt), the password policy and generated passwords.

use std::fmt::Write;
use std::sync::OnceLock;

use serde_json::Value;

use crate::exceptions::{Details, MessageParams, ValidationException};

/// The longest password bcrypt reads, in UTF-8 bytes.
///
/// Ported from `tempest_fastapi_sdk`'s `_BCRYPT_MAX_BYTES`.
pub const BCRYPT_MAX_BYTES: usize = 72;

/// The length [`generate_password`] aims for when the policy allows it.
///
/// Ported from `tempest_fastapi_sdk`'s `DEFAULT_GENERATED_PASSWORD_LENGTH`.
pub const DEFAULT_GENERATED_PASSWORD_LENGTH: usize = 24;

/// The four character classes of a complex password. The special group is
/// ASCII without quotes, backslashes or spaces, so a generated password
/// survives `.env` files and shells unquoted.
///
/// Ported from `tempest_fastapi_sdk`'s `_CHARACTER_CLASSES`.
const CHARACTER_CLASSES: [&str; 4] = [
    "abcdefghijklmnopqrstuvwxyz",
    "ABCDEFGHIJKLMNOPQRSTUVWXYZ",
    "0123456789",
    "!#$%&*+-=?@^_",
];

/// The rules a new password must follow: Python's `PasswordPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasswordPolicy {
    /// Fewest characters. With `require_complexity`, at least 8.
    pub min_length: usize,
    /// Most UTF-8 bytes. bcrypt reads 72.
    pub max_bytes: usize,
    /// Require a lowercase letter, an uppercase letter, a digit and a
    /// special character.
    pub require_complexity: bool,
}

impl Default for PasswordPolicy {
    fn default() -> Self {
        Self {
            min_length: 8,
            max_bytes: BCRYPT_MAX_BYTES,
            require_complexity: false,
        }
    }
}

/// Which rule a password broke: Python's `PasswordViolationCodeEnum`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordViolationCode {
    /// Fewer characters than the policy's minimum.
    PasswordTooShort,
    /// More UTF-8 bytes than the policy's maximum.
    PasswordTooLong,
    /// A character class is missing.
    PasswordTooWeak,
}

impl PasswordViolationCode {
    /// The code as Python spells it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PasswordTooShort => "PASSWORD_TOO_SHORT",
            Self::PasswordTooLong => "PASSWORD_TOO_LONG",
            Self::PasswordTooWeak => "PASSWORD_TOO_WEAK",
        }
    }
}

/// A broken rule, ready to become a 422: Python's `PasswordPolicyViolation`.
///
/// Converts into an [`AppError`](crate::AppError) as Python's
/// `UserAuthService` raises it: a `ValidationException` (422,
/// `VALIDATION_ERROR`) with the violation's message and `details`, and
/// the violation code as `message_key`, so a catalog words "too short" and
/// "too long" apart.
#[derive(Debug, Clone, PartialEq)]
pub struct PasswordPolicyViolation {
    /// The English message, as Python writes it.
    pub message: String,
    /// The numbers behind the message.
    pub details: Details,
    /// The broken rule.
    pub code: PasswordViolationCode,
}

impl std::fmt::Display for PasswordPolicyViolation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PasswordPolicyViolation {}

impl From<PasswordPolicyViolation> for crate::AppError {
    fn from(violation: PasswordPolicyViolation) -> Self {
        let message_params: MessageParams = violation
            .details
            .iter()
            .map(|(key, value)| (key.clone(), crate::python::str_value(value)))
            .collect();
        Self::from(ValidationException {
            message: Some(violation.message),
            details: violation.details,
            message_key: Some(violation.code.as_str().to_owned()),
            message_params,
            ..ValidationException::default()
        })
    }
}

/// A character class and how to recognize one of its characters.
type ClassCheck = (&'static str, fn(char) -> bool);

fn details(entries: impl IntoIterator<Item = (&'static str, Value)>) -> Details {
    entries
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value))
        .collect()
}

/// Check `password` against `policy`: Python's `check_password_policy`.
///
/// Length is counted in characters, the ceiling in UTF-8 bytes. The
/// classes are Unicode-aware: `é` is lowercase, a space is special.
///
/// ```
/// use tempest_rust_sdk::auth::{PasswordPolicy, PasswordViolationCode, check_password_policy};
///
/// let policy = PasswordPolicy { require_complexity: true, ..Default::default() };
/// let violation = check_password_policy("abcdefgh", &policy).expect("weak");
/// assert_eq!(violation.code, PasswordViolationCode::PasswordTooWeak);
/// assert_eq!(violation.message, "password must contain at least one uppercase, digit, special character");
/// assert!(check_password_policy("Abcdefg1!", &policy).is_none());
/// ```
#[must_use]
pub fn check_password_policy(
    password: &str,
    policy: &PasswordPolicy,
) -> Option<PasswordPolicyViolation> {
    let floor: usize = if policy.require_complexity {
        policy.min_length.max(8)
    } else {
        policy.min_length
    };
    if password.chars().count() < floor {
        return Some(PasswordPolicyViolation {
            message: format!("password must be at least {floor} characters"),
            details: details([("min_length", Value::from(floor))]),
            code: PasswordViolationCode::PasswordTooShort,
        });
    }
    let length_bytes: usize = password.len();
    if length_bytes > policy.max_bytes {
        return Some(PasswordPolicyViolation {
            message: format!("password must be at most {} bytes", policy.max_bytes),
            details: details([
                ("max_bytes", Value::from(policy.max_bytes)),
                ("length_bytes", Value::from(length_bytes)),
            ]),
            code: PasswordViolationCode::PasswordTooLong,
        });
    }
    if !policy.require_complexity {
        return None;
    }
    let checks: [ClassCheck; 4] = [
        ("lowercase", char::is_lowercase),
        ("uppercase", char::is_uppercase),
        ("digit", char::is_numeric),
        ("special", |character| !character.is_alphanumeric()),
    ];
    let missing: Vec<&str> = checks
        .iter()
        .filter(|(_, check)| !password.chars().any(*check))
        .map(|(name, _)| *name)
        .collect();
    if missing.is_empty() {
        return None;
    }
    Some(PasswordPolicyViolation {
        message: format!(
            "password must contain at least one {} character",
            missing.join(", ")
        ),
        details: details([("missing_classes", Value::from(missing))]),
        code: PasswordViolationCode::PasswordTooWeak,
    })
}

/// Hash and verify passwords with bcrypt: Python's `PasswordUtils`.
#[derive(Debug)]
pub struct PasswordUtils {
    /// The bcrypt cost of new hashes. Defaults to 12.
    pub rounds: u32,
    /// Verify only the first 72 bytes, as bcrypt before 5.0 and passlib
    /// did, so hashes of long passphrases made by them keep working.
    /// Defaults to `true`. [`hash`](Self::hash) never truncates.
    pub truncate_legacy_bcrypt: bool,
    dummy_hash: OnceLock<String>,
}

impl Default for PasswordUtils {
    fn default() -> Self {
        Self::new(12, true)
    }
}

impl PasswordUtils {
    /// A hasher with this cost and truncation rule.
    #[must_use]
    pub const fn new(rounds: u32, truncate_legacy_bcrypt: bool) -> Self {
        Self {
            rounds,
            truncate_legacy_bcrypt,
            dummy_hash: OnceLock::new(),
        }
    }

    /// Hash a password. The hash starts with `$2b$`, as Python's.
    ///
    /// ```
    /// use tempest_rust_sdk::auth::PasswordUtils;
    ///
    /// let passwords = PasswordUtils::new(4, true);
    /// let hashed: String = passwords.hash("correct horse").expect("short enough");
    /// assert!(passwords.verify("correct horse", &hashed));
    /// assert!(passwords.hash(&"a".repeat(73)).is_err());
    /// ```
    ///
    /// # Errors
    ///
    /// A `PASSWORD_TOO_LONG` violation past 72 UTF-8 bytes, which answers
    /// 422. Python raises `ValueError` there, a 500 unless the caller
    /// checked the length first.
    pub fn hash(&self, plain: &str) -> Result<String, PasswordPolicyViolation> {
        if plain.len() > BCRYPT_MAX_BYTES {
            return Err(PasswordPolicyViolation {
                message: format!("password must be at most {BCRYPT_MAX_BYTES} bytes"),
                details: details([
                    ("max_bytes", Value::from(BCRYPT_MAX_BYTES)),
                    ("length_bytes", Value::from(plain.len())),
                ]),
                code: PasswordViolationCode::PasswordTooLong,
            });
        }
        bcrypt::hash(plain.as_bytes(), self.rounds).map_err(|error| PasswordPolicyViolation {
            message: error.to_string(),
            details: Details::new(),
            code: PasswordViolationCode::PasswordTooLong,
        })
    }

    /// Whether `plain` matches `hashed`. A malformed hash is `false`, and so
    /// is a password past 72 bytes without the legacy truncation.
    #[must_use]
    pub fn verify(&self, plain: &str, hashed: &str) -> bool {
        let bytes: &[u8] = plain.as_bytes();
        let bytes: &[u8] = if bytes.len() > BCRYPT_MAX_BYTES {
            if !self.truncate_legacy_bcrypt {
                return false;
            }
            &bytes[..BCRYPT_MAX_BYTES]
        } else {
            bytes
        };
        bcrypt::verify(bytes, hashed).unwrap_or(false)
    }

    /// Spend the time of a real check and answer `false`.
    ///
    /// Call it when the account does not exist, so the response time does
    /// not tell a missing account from a wrong password.
    #[must_use]
    pub fn dummy_verify(&self, plain: &str) -> bool {
        let hashed: &String = self.dummy_hash.get_or_init(|| {
            let mut seed: [u8; 16] = [0; 16];
            let _ = getrandom::fill(&mut seed);
            let secret: String = seed.iter().fold(String::new(), |mut text, byte| {
                let _ = write!(text, "{byte:02x}");
                text
            });
            self.hash(&secret).unwrap_or_default()
        });
        let _ = self.verify(plain, hashed);
        false
    }
}

/// The policy cannot be met: `max_bytes` is below the effective minimum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnsatisfiablePolicyError {
    /// The policy's `max_bytes`.
    pub max_bytes: usize,
    /// The effective minimum length.
    pub floor: usize,
}

impl std::fmt::Display for UnsatisfiablePolicyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "password policy is unsatisfiable: max_bytes={} is below the effective minimum length of {}",
            self.max_bytes, self.floor
        )
    }
}

impl std::error::Error for UnsatisfiablePolicyError {}

/// A uniform index below `bound`, from the operating system's generator.
fn random_below(bound: usize) -> usize {
    let bound: u64 = bound as u64;
    let zone: u64 = u64::MAX - u64::MAX % bound;
    loop {
        let value: u64 = getrandom::u64().unwrap_or(0);
        if value < zone {
            return usize::try_from(value % bound).unwrap_or(0);
        }
    }
}

fn pick(group: &str) -> char {
    let characters: Vec<char> = group.chars().collect();
    characters[random_below(characters.len())]
}

/// A random password that passes `policy`: Python's `generate_password`.
///
/// [`DEFAULT_GENERATED_PASSWORD_LENGTH`] characters, raised to the policy's
/// minimum and capped at its maximum; with four characters or more, one of
/// each class, shuffled. Every character is ASCII, so bytes equal
/// characters.
///
/// ```
/// use tempest_rust_sdk::auth::{PasswordPolicy, check_password_policy, generate_password};
///
/// let policy = PasswordPolicy { require_complexity: true, ..Default::default() };
/// let password: String = generate_password(&policy).expect("satisfiable");
/// assert_eq!(password.len(), 24);
/// assert!(check_password_policy(&password, &policy).is_none());
/// ```
///
/// # Errors
///
/// [`UnsatisfiablePolicyError`] when `max_bytes` is below the minimum.
pub fn generate_password(policy: &PasswordPolicy) -> Result<String, UnsatisfiablePolicyError> {
    let floor: usize = if policy.require_complexity {
        policy.min_length.max(8)
    } else {
        policy.min_length
    };
    if policy.max_bytes < floor {
        return Err(UnsatisfiablePolicyError {
            max_bytes: policy.max_bytes,
            floor,
        });
    }
    let length: usize = floor
        .max(DEFAULT_GENERATED_PASSWORD_LENGTH)
        .min(policy.max_bytes);
    let alphabet: String = CHARACTER_CLASSES.concat();
    let mut characters: Vec<char> = Vec::with_capacity(length);
    if length >= CHARACTER_CLASSES.len() {
        characters.extend(CHARACTER_CLASSES.iter().map(|group| pick(group)));
    }
    while characters.len() < length {
        characters.push(pick(&alphabet));
    }
    for index in (1..characters.len()).rev() {
        characters.swap(index, random_below(index + 1));
    }
    Ok(characters.into_iter().collect())
}
