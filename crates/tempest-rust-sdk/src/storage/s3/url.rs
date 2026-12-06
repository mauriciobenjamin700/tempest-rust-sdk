//! The S3 endpoint and the URL of each request: `minio` 7.2.20's `BaseURL`
//! and the bucket and object name checks of `minio.helpers`.

use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::python::{quote, strip};
use crate::storage::error::StorageError;

/// `minio`'s `_AWS_S3_PREFIX`, shared by two of the patterns below.
const AWS_S3_PREFIX: &str = r"^(((bucket\.|accesspoint\.)vpce(-(?!_)[a-z_\d]+(?<!-)(?<!_))+\.s3\.)|((?!s3)(?!-)(?!_)[a-z_\d-]{1,63}(?<!-)(?<!_)\.)s3-control(-(?!_)[a-z_\d]+(?<!-)(?<!_))*\.|(s3(-(?!_)[a-z_\d]+(?<!-)(?<!_))*\.))";

fn regex(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap_or_else(|error| panic!("invalid built-in pattern: {error}"))
}

static BUCKET_NAME: LazyLock<Regex> =
    LazyLock::new(|| regex(r"^[a-z0-9][a-z0-9\.\-]{1,61}[a-z0-9]$"));
static OLD_BUCKET_NAME: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^[a-z0-9][a-z0-9_\.\-\:]{1,61}[a-z0-9]$"));
static IPV4: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"^((25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9][0-9]|[1-9][0-9]|[0-9])$",
    )
});
static HOSTNAME: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^((?!-)(?!_)[a-z_\d-]{1,63}(?<!-)(?<!_)\.)*((?!_)(?!-)[a-z_\d-]{1,63}(?<!-)(?<!_))$",
    )
});
static AWS_ENDPOINT: LazyLock<Regex> = LazyLock::new(|| regex(r"(?i)^.*\.amazonaws\.com(|\.cn)$"));
static AWS_S3_ENDPOINT: LazyLock<Regex> = LazyLock::new(|| {
    regex(&format!(
        r"(?i){AWS_S3_PREFIX}((?!s3)(?!-)(?!_)[a-z_\d-]{{1,63}}(?<!-)(?<!_)\.)*amazonaws\.com(|\.cn)$"
    ))
});
static AWS_ELB_ENDPOINT: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?i)^(?!-)(?!_)[a-z_\d-]{1,63}(?<!-)(?<!_)\.(?!-)(?!_)[a-z_\d-]{1,63}(?<!-)(?<!_)\.elb\.amazonaws\.com$",
    )
});
static AWS_S3_PREFIX_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| regex(&format!("(?i){AWS_S3_PREFIX}")));
static REGION: LazyLock<Regex> =
    LazyLock::new(|| regex(r"(?i)^((?!_)(?!-)[a-z_\d-]{1,63}(?<!-)(?<!_))$"));

/// Python's `re.match` of a pattern ending in `$`, which also matches
/// before one trailing newline.
fn python_match(pattern: &Regex, text: &str) -> bool {
    let subject: &str = text.strip_suffix('\n').unwrap_or(text);
    pattern.is_match(subject).unwrap_or(false) || pattern.is_match(text).unwrap_or(false)
}

fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::Invalid(message.into())
}

/// `minio.helpers.queryencode`: `quote(value, safe="")`.
pub(crate) fn queryencode(value: &str) -> String {
    quote(value, b"")
}

/// `minio.helpers.check_bucket_name`.
pub(crate) fn check_bucket_name(
    bucket_name: &str,
    strict: bool,
    s3_check: bool,
) -> Result<(), StorageError> {
    let pattern: &Regex = if strict {
        &BUCKET_NAME
    } else {
        &OLD_BUCKET_NAME
    };
    if !python_match(pattern, bucket_name) {
        return Err(invalid(format!("invalid bucket name {bucket_name}")));
    }
    if python_match(&IPV4, bucket_name) {
        return Err(invalid(format!(
            "bucket name {bucket_name} must not be formatted as an IP address"
        )));
    }
    if ["..", ".-", "-."]
        .iter()
        .any(|pair| bucket_name.contains(pair))
    {
        return Err(invalid(format!(
            "bucket name {bucket_name} contains invalid successive characters"
        )));
    }
    if (s3_check && bucket_name.starts_with("xn--"))
        || bucket_name.ends_with("-s3alias")
        || bucket_name.ends_with("--ol-s3")
    {
        return Err(invalid(format!(
            "bucket name {bucket_name} must not start with 'xn--' and must not end with '--s3alias' or '--ol-s3'"
        )));
    }
    Ok(())
}

/// `minio.helpers.check_object_name`. A blank name fails with an empty
/// message, as the bare `ValueError()` of `check_non_empty_string`.
pub(crate) fn check_object_name(object_name: &str) -> Result<(), StorageError> {
    if strip(object_name).is_empty() {
        return Err(invalid(""));
    }
    if object_name
        .split('/')
        .any(|token| token == "." || token == "..")
    {
        return Err(invalid(
            "object name with '.' or '..' path segment is not supported",
        ));
    }
    Ok(())
}

/// What an Amazon S3 host says about itself: `minio`'s `_aws_info`.
#[derive(Debug, Clone)]
struct AwsInfo {
    s3_prefix: String,
    domain_suffix: String,
    region: String,
    dualstack: bool,
}

/// `minio`'s `_get_aws_info`: the AWS details of `host`, or the region
/// an ELB host carries.
fn aws_info(
    host: &str,
    https: bool,
    region: Option<&str>,
) -> Result<(Option<AwsInfo>, Option<String>), StorageError> {
    if !python_match(&HOSTNAME, host) {
        return Ok((None, None));
    }
    if python_match(&AWS_ELB_ENDPOINT, host) {
        let before: &str = host
            .split_once(".elb.amazonaws.com")
            .map_or(host, |(head, _)| head);
        let in_host: &str = before.rsplit('.').next().unwrap_or(before);
        let resolved: String = region
            .filter(|value| !value.is_empty())
            .unwrap_or(in_host)
            .to_owned();
        return Ok((None, Some(resolved)));
    }
    if !python_match(&AWS_ENDPOINT, host) || host.starts_with("ec2-") {
        return Ok((None, None));
    }
    if !python_match(&AWS_S3_ENDPOINT, host) {
        return Err(invalid(format!("invalid Amazon AWS host {host}")));
    }
    let end: usize = AWS_S3_PREFIX_PATTERN
        .find(host)
        .ok()
        .flatten()
        .map_or(0, |found| found.end());
    let s3_prefix: &str = &host[..end];
    if s3_prefix.contains("s3-accesspoint") && !https {
        return Err(invalid(format!("use HTTPS scheme for host {host}")));
    }
    let mut tokens: Vec<&str> = host[end..].split('.').collect();
    let dualstack: bool = tokens.first() == Some(&"dualstack");
    if dualstack {
        tokens.remove(0);
    }
    let mut region_in_host: String = String::new();
    if tokens
        .first()
        .is_some_and(|first| *first != "vpce" && *first != "amazonaws")
    {
        tokens.remove(0).clone_into(&mut region_in_host);
    }
    let domain_suffix: String = tokens.join(".");
    if "s3-external-1.amazonaws.com".contains(host) {
        "us-east-1".clone_into(&mut region_in_host);
    }
    if host == "s3-us-gov-west-1.amazonaws.com" || host == "s3-fips-us-gov-west-1.amazonaws.com" {
        "us-gov-west-1".clone_into(&mut region_in_host);
    }
    let region: &str = region.unwrap_or_default();
    if domain_suffix.strip_suffix(".cn").is_some()
        && !s3_prefix.ends_with("s3-accelerate.")
        && region_in_host.is_empty()
        && region.is_empty()
    {
        return Err(invalid(format!(
            "region missing in Amazon S3 China endpoint {host}"
        )));
    }
    let resolved: String = if region.is_empty() {
        region_in_host
    } else {
        region.to_owned()
    };
    Ok((
        Some(AwsInfo {
            s3_prefix: s3_prefix.to_owned(),
            domain_suffix,
            region: resolved,
            dualstack,
        }),
        None,
    ))
}

/// A request URL: `urllib.parse.SplitResult` without the fragment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SplitUrl {
    pub(crate) scheme: String,
    pub(crate) netloc: String,
    pub(crate) path: String,
    pub(crate) query: String,
}

impl SplitUrl {
    /// `urllib.parse.urlunsplit`.
    pub(crate) fn unsplit(&self) -> String {
        if self.query.is_empty() {
            format!("{}://{}{}", self.scheme, self.netloc, self.path)
        } else {
            format!(
                "{}://{}{}?{}",
                self.scheme, self.netloc, self.path, self.query
            )
        }
    }
}

/// The host of a `netloc`, lowercased and without brackets or port, and the
/// port text after the last `:`.
fn split_host_port(hostport: &str) -> (String, Option<&str>) {
    if let Some(rest) = hostport.strip_prefix('[') {
        let (inside, after) = rest.split_once(']').unwrap_or((rest, ""));
        return (inside.to_lowercase(), after.strip_prefix(':'));
    }
    match hostport.rsplit_once(':') {
        Some((host, port)) => (host.to_lowercase(), Some(port)),
        None => (hostport.to_lowercase(), None),
    }
}

/// Python's `SplitResult.port`: `None` for no or an empty port.
fn parse_port(port: Option<&str>) -> Result<Option<u16>, StorageError> {
    let Some(port) = port.filter(|port| !port.is_empty()) else {
        return Ok(None);
    };
    if !port.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid("invalid port"));
    }
    let significant: &str = port.trim_start_matches('0');
    if significant.is_empty() {
        return Ok(Some(0));
    }
    significant
        .parse::<u16>()
        .map(Some)
        .map_err(|_| invalid("invalid port"))
}

/// The endpoint every request of one client goes to: `minio`'s `BaseURL`.
#[derive(Debug, Clone)]
pub(crate) struct BaseUrl {
    scheme: String,
    netloc: String,
    aws: Option<AwsInfo>,
    virtual_style: bool,
    region: Option<String>,
}

impl BaseUrl {
    /// `BaseURL(("https://" if secure else "http://") + endpoint, region)`.
    pub(crate) fn new(
        endpoint: &str,
        secure: bool,
        region: Option<&str>,
    ) -> Result<Self, StorageError> {
        let scheme: &str = if secure { "https" } else { "http" };
        let (netloc, rest): (&str, &str) = endpoint
            .find(['/', '?', '#'])
            .map_or((endpoint, ""), |index| endpoint.split_at(index));
        let (before_fragment, fragment): (&str, &str) = rest.split_once('#').unwrap_or((rest, ""));
        let (path, query): (&str, &str) = before_fragment
            .split_once('?')
            .unwrap_or((before_fragment, ""));
        if !path.is_empty() && path != "/" {
            return Err(invalid("path in endpoint is not allowed"));
        }
        if !query.is_empty() {
            return Err(invalid("query in endpoint is not allowed"));
        }
        if !fragment.is_empty() {
            return Err(invalid("fragment in endpoint is not allowed"));
        }
        let (userinfo, hostport): (Option<&str>, &str) = match netloc.rsplit_once('@') {
            Some((userinfo, hostport)) => (Some(userinfo), hostport),
            None => (None, netloc),
        };
        let (hostname, port_text): (String, Option<&str>) = split_host_port(hostport);
        let port: Option<u16> = parse_port(port_text)?;
        if let Some(userinfo) = userinfo {
            let (username, password): (&str, Option<&str>) = match userinfo.split_once(':') {
                Some((username, password)) => (username, Some(password)),
                None => (userinfo, None),
            };
            if !username.is_empty() {
                return Err(invalid("username in endpoint is not allowed"));
            }
            if password.is_some_and(|password| !password.is_empty()) {
                return Err(invalid("password in endpoint is not allowed"));
            }
        }
        let netloc: String =
            if (scheme == "http" && port == Some(80)) || (scheme == "https" && port == Some(443)) {
                hostname.clone()
            } else {
                netloc.to_owned()
            };
        let region: Option<&str> = region.filter(|region| !region.is_empty());
        if let Some(region) = region
            && !python_match(&REGION, region)
        {
            return Err(invalid(format!("invalid region {region}")));
        }
        let (aws, region_in_host): (Option<AwsInfo>, Option<String>) =
            aws_info(&hostname, secure, region)?;
        let mut resolved: Option<String> = region.map(ToOwned::to_owned).or(region_in_host);
        if let Some(info) = &aws {
            resolved = Some(info.region.clone());
        }
        Ok(Self {
            scheme: scheme.to_owned(),
            netloc,
            virtual_style: aws.is_some() || hostname.ends_with("aliyuncs.com"),
            aws,
            region: resolved,
        })
    }

    /// The region requests are signed for. Without one configured, the
    /// `us-east-1` `minio` falls back on for a request without a bucket.
    pub(crate) fn region(&self) -> &str {
        self.region
            .as_deref()
            .filter(|region| !region.is_empty())
            .unwrap_or("us-east-1")
    }

    pub(crate) fn is_https(&self) -> bool {
        self.scheme == "https"
    }

    pub(crate) fn is_aws_host(&self) -> bool {
        self.aws.is_some()
    }

    fn aws_netloc(
        info: &AwsInfo,
        bucket_name: &str,
        enforce_path_style: bool,
        region: &str,
    ) -> Result<String, StorageError> {
        let host: String = format!("{}{}", info.s3_prefix, info.domain_suffix);
        if [
            "s3-external-1.amazonaws.com",
            "s3-us-gov-west-1.amazonaws.com",
            "s3-fips-us-gov-west-1.amazonaws.com",
        ]
        .contains(&host.as_str())
        {
            return Ok(host);
        }
        let mut netloc: String = info.s3_prefix.clone();
        if info.s3_prefix.contains("s3-accelerate") {
            if bucket_name.contains('.') {
                return Err(invalid(format!(
                    "bucket name '{bucket_name}' with '.' is not allowed for accelerate endpoint"
                )));
            }
            if enforce_path_style {
                netloc = netloc.replacen("-accelerate", "", 1);
            }
        }
        if info.dualstack {
            netloc.push_str("dualstack.");
        }
        if !info.s3_prefix.contains("s3-accelerate") {
            netloc.push_str(region);
            netloc.push('.');
        }
        netloc.push_str(&info.domain_suffix);
        Ok(netloc)
    }

    fn list_buckets_netloc(&self) -> String {
        let Some(info) = &self.aws else {
            return self.netloc.clone();
        };
        let host: String = format!("{}{}", info.s3_prefix, info.domain_suffix);
        if [
            "s3-external-1.amazonaws.com",
            "s3-us-gov-west-1.amazonaws.com",
            "s3-fips-us-gov-west-1.amazonaws.com",
        ]
        .contains(&host.as_str())
        {
            return host;
        }
        let (mut prefix, mut suffix): (String, String) =
            (info.s3_prefix.clone(), info.domain_suffix.clone());
        if prefix.starts_with("s3.") || prefix.starts_with("s3-") {
            "s3.".clone_into(&mut prefix);
            let cn: &str = if suffix.strip_suffix(".cn").is_some() {
                ".cn"
            } else {
                ""
            };
            suffix = format!("amazonaws.com{cn}");
        }
        format!("{prefix}{}.{suffix}", self.region())
    }

    /// `BaseURL.build`: the URL of one request. `query` holds one value per
    /// name; names and values are sorted and `queryencode`d.
    pub(crate) fn build(
        &self,
        method: &str,
        bucket_name: Option<&str>,
        object_name: Option<&str>,
        query: &[(String, String)],
    ) -> Result<SplitUrl, StorageError> {
        let bucket_name: Option<&str> = bucket_name.filter(|bucket| !bucket.is_empty());
        let object_name: Option<&str> = object_name.filter(|object| !object.is_empty());
        if bucket_name.is_none()
            && let Some(object_name) = object_name
        {
            return Err(invalid(format!(
                "empty bucket name for object name {object_name}"
            )));
        }
        let mut sorted: Vec<&(String, String)> = query.iter().collect();
        sorted.sort();
        let query_text: String = sorted
            .iter()
            .map(|(name, value)| format!("{}={}", queryencode(name), queryencode(value)))
            .collect::<Vec<String>>()
            .join("&");
        let Some(bucket_name) = bucket_name else {
            return Ok(SplitUrl {
                scheme: self.scheme.clone(),
                netloc: self.list_buckets_netloc(),
                path: "/".to_owned(),
                query: query_text,
            });
        };
        let enforce_path_style: bool =
            (method == "PUT" && object_name.is_none() && query.is_empty())
                || query.iter().any(|(name, _)| name == "location")
                || (bucket_name.contains('.') && self.scheme == "https");
        let mut netloc: String = match &self.aws {
            Some(info) => Self::aws_netloc(info, bucket_name, enforce_path_style, self.region())?,
            None => self.netloc.clone(),
        };
        let mut path: String = "/".to_owned();
        if enforce_path_style || !self.virtual_style {
            path = format!("/{bucket_name}");
        } else {
            netloc = format!("{bucket_name}.{netloc}");
        }
        if let Some(object_name) = object_name {
            if !path.ends_with('/') {
                path.push('/');
            }
            path.push_str(&quote(object_name, b"/"));
        }
        Ok(SplitUrl {
            scheme: self.scheme.clone(),
            netloc,
            path,
            query: query_text,
        })
    }
}
