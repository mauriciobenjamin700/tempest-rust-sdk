//! URL helpers shared by the modules that print a connection string.

/// Query parameters whose value is a credential.
const QUERY_SECRETS: [&str; 4] = ["password", "passwd", "pwd", "secret"];

/// Mask one `user:password@host` segment of an authority.
fn mask_host_segment(segment: &str) -> String {
    let Some((userinfo, host)) = segment.rsplit_once('@') else {
        return segment.to_owned();
    };
    let Some((user, _)) = userinfo.split_once(':') else {
        return segment.to_owned();
    };
    format!("{user}:***@{host}")
}

/// `url` with every password replaced by `***`: the one in the
/// authority, each host's in a host list, and a `password` / `passwd` /
/// `pwd` / `secret` query parameter.
///
/// Ported from `tempest_fastapi_sdk`'s `mask_url_password`.
pub(crate) fn mask_url_password(url: &str) -> String {
    let Some((scheme_part, rest)) = url.split_once("://") else {
        return url.to_owned();
    };
    let end: usize = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let masked: Vec<String> = authority.split(',').map(mask_host_segment).collect();
    let tail: String = match tail.split_once('?') {
        Some((path, query)) => {
            let params: Vec<String> = query
                .split('&')
                .map(|param| match param.split_once('=') {
                    Some((key, _))
                        if QUERY_SECRETS
                            .iter()
                            .any(|secret| key.eq_ignore_ascii_case(secret)) =>
                    {
                        format!("{key}=***")
                    }
                    _ => param.to_owned(),
                })
                .collect();
            format!("{path}?{}", params.join("&"))
        }
        None => tail.to_owned(),
    };
    format!("{scheme_part}://{}{tail}", masked.join(","))
}
