//! Python's built-in `mimetypes` table, the strict one, and the guess
//! `mimetypes.guess_type` makes with it.

/// Extension (lower case, with the dot) to content type.
///
/// Ported from `CPython` 3.13's `mimetypes._types_map_default`. The
/// machine's `/etc/mime.types`, which Python also reads, is left out, so the
/// guess is the same everywhere.
pub(crate) const TYPES_MAP: &[(&str, &str)] = &[
    (".3g2", "audio/3gpp2"),
    (".3gp", "audio/3gpp"),
    (".3gpp", "audio/3gpp"),
    (".3gpp2", "audio/3gpp2"),
    (".a", "application/octet-stream"),
    (".aac", "audio/aac"),
    (".adts", "audio/aac"),
    (".ai", "application/postscript"),
    (".aif", "audio/x-aiff"),
    (".aifc", "audio/x-aiff"),
    (".aiff", "audio/x-aiff"),
    (".ass", "audio/aac"),
    (".au", "audio/basic"),
    (".avi", "video/x-msvideo"),
    (".avif", "image/avif"),
    (".bat", "text/plain"),
    (".bcpio", "application/x-bcpio"),
    (".bin", "application/octet-stream"),
    (".bmp", "image/bmp"),
    (".c", "text/plain"),
    (".cdf", "application/x-netcdf"),
    (".cpio", "application/x-cpio"),
    (".csh", "application/x-csh"),
    (".css", "text/css"),
    (".csv", "text/csv"),
    (".dll", "application/octet-stream"),
    (".doc", "application/msword"),
    (".dot", "application/msword"),
    (".dvi", "application/x-dvi"),
    (".eml", "message/rfc822"),
    (".eps", "application/postscript"),
    (".etx", "text/x-setext"),
    (".exe", "application/octet-stream"),
    (".gif", "image/gif"),
    (".gtar", "application/x-gtar"),
    (".h", "text/plain"),
    (".h5", "application/x-hdf5"),
    (".hdf", "application/x-hdf"),
    (".heic", "image/heic"),
    (".heif", "image/heif"),
    (".htm", "text/html"),
    (".html", "text/html"),
    (".ico", "image/vnd.microsoft.icon"),
    (".ief", "image/ief"),
    (".jpe", "image/jpeg"),
    (".jpeg", "image/jpeg"),
    (".jpg", "image/jpeg"),
    (".js", "text/javascript"),
    (".json", "application/json"),
    (".ksh", "text/plain"),
    (".latex", "application/x-latex"),
    (".loas", "audio/aac"),
    (".m1v", "video/mpeg"),
    (".m3u", "application/vnd.apple.mpegurl"),
    (".m3u8", "application/vnd.apple.mpegurl"),
    (".man", "application/x-troff-man"),
    (".markdown", "text/markdown"),
    (".md", "text/markdown"),
    (".me", "application/x-troff-me"),
    (".mht", "message/rfc822"),
    (".mhtml", "message/rfc822"),
    (".mif", "application/x-mif"),
    (".mjs", "text/javascript"),
    (".mov", "video/quicktime"),
    (".movie", "video/x-sgi-movie"),
    (".mp2", "audio/mpeg"),
    (".mp3", "audio/mpeg"),
    (".mp4", "video/mp4"),
    (".mpa", "video/mpeg"),
    (".mpe", "video/mpeg"),
    (".mpeg", "video/mpeg"),
    (".mpg", "video/mpeg"),
    (".ms", "application/x-troff-ms"),
    (".n3", "text/n3"),
    (".nc", "application/x-netcdf"),
    (".nq", "application/n-quads"),
    (".nt", "application/n-triples"),
    (".nws", "message/rfc822"),
    (".o", "application/octet-stream"),
    (".obj", "application/octet-stream"),
    (".oda", "application/oda"),
    (".opus", "audio/opus"),
    (".p12", "application/x-pkcs12"),
    (".p7c", "application/pkcs7-mime"),
    (".pbm", "image/x-portable-bitmap"),
    (".pdf", "application/pdf"),
    (".pfx", "application/x-pkcs12"),
    (".pgm", "image/x-portable-graymap"),
    (".pl", "text/plain"),
    (".png", "image/png"),
    (".pnm", "image/x-portable-anymap"),
    (".pot", "application/vnd.ms-powerpoint"),
    (".ppa", "application/vnd.ms-powerpoint"),
    (".ppm", "image/x-portable-pixmap"),
    (".pps", "application/vnd.ms-powerpoint"),
    (".ppt", "application/vnd.ms-powerpoint"),
    (".ps", "application/postscript"),
    (".pwz", "application/vnd.ms-powerpoint"),
    (".py", "text/x-python"),
    (".pyc", "application/x-python-code"),
    (".pyo", "application/x-python-code"),
    (".qt", "video/quicktime"),
    (".ra", "audio/x-pn-realaudio"),
    (".ram", "application/x-pn-realaudio"),
    (".ras", "image/x-cmu-raster"),
    (".rdf", "application/xml"),
    (".rgb", "image/x-rgb"),
    (".roff", "application/x-troff"),
    (".rst", "text/x-rst"),
    (".rtf", "text/rtf"),
    (".rtx", "text/richtext"),
    (".sgm", "text/x-sgml"),
    (".sgml", "text/x-sgml"),
    (".sh", "application/x-sh"),
    (".shar", "application/x-shar"),
    (".snd", "audio/basic"),
    (".so", "application/octet-stream"),
    (".src", "application/x-wais-source"),
    (".srt", "text/plain"),
    (".sv4cpio", "application/x-sv4cpio"),
    (".sv4crc", "application/x-sv4crc"),
    (".svg", "image/svg+xml"),
    (".swf", "application/x-shockwave-flash"),
    (".t", "application/x-troff"),
    (".tar", "application/x-tar"),
    (".tcl", "application/x-tcl"),
    (".tex", "application/x-tex"),
    (".texi", "application/x-texinfo"),
    (".texinfo", "application/x-texinfo"),
    (".tif", "image/tiff"),
    (".tiff", "image/tiff"),
    (".tr", "application/x-troff"),
    (".trig", "application/trig"),
    (".tsv", "text/tab-separated-values"),
    (".txt", "text/plain"),
    (".ustar", "application/x-ustar"),
    (".vcf", "text/x-vcard"),
    (".vtt", "text/vtt"),
    (".wasm", "application/wasm"),
    (".wav", "audio/x-wav"),
    (".webm", "video/webm"),
    (".webmanifest", "application/manifest+json"),
    (".webp", "image/webp"),
    (".wiz", "application/msword"),
    (".wsdl", "application/xml"),
    (".xbm", "image/x-xbitmap"),
    (".xlb", "application/vnd.ms-excel"),
    (".xls", "application/vnd.ms-excel"),
    (".xml", "text/xml"),
    (".xpdl", "application/xml"),
    (".xpm", "image/x-xpixmap"),
    (".xsl", "application/xml"),
    (".xwd", "image/x-xwindowdump"),
    (".zip", "application/zip"),
];

/// `mimetypes.suffix_map`: a suffix that stands for two.
#[cfg(any(
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "admin"
))]
const SUFFIX_MAP: [(&str, &str); 6] = [
    (".svgz", ".svg.gz"),
    (".tgz", ".tar.gz"),
    (".taz", ".tar.gz"),
    (".tz", ".tar.gz"),
    (".tbz2", ".tar.bz2"),
    (".txz", ".tar.xz"),
];

/// `mimetypes.encodings_map`, matched with case.
#[cfg(any(
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "admin"
))]
const ENCODINGS_MAP: [(&str, &str); 5] = [
    (".gz", "gzip"),
    (".Z", "compress"),
    (".bz2", "bzip2"),
    (".xz", "xz"),
    (".br", "br"),
];

/// `mimetypes.guess_type(url, strict=True)` on the built-in table: the
/// content type and the compression of a file name, or of the path of a
/// URL with a scheme of two or more characters.
#[cfg(any(
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "admin"
))]
pub(crate) fn guess_type(url: &str) -> (Option<String>, Option<&'static str>) {
    let cleaned: String = url
        .trim_start_matches(|character: char| character <= ' ')
        .chars()
        .filter(|character| !matches!(character, '\t' | '\r' | '\n'))
        .collect();
    if let Some((scheme, rest)) = cleaned.split_once(':')
        && scheme.len() > 1
        && scheme.starts_with(|character: char| character.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "+-.".contains(character))
    {
        let without_fragment: &str = rest.split(['?', '#']).next().unwrap_or_default();
        let path: &str = without_fragment
            .strip_prefix("//")
            .map_or(without_fragment, |authority| {
                authority.find('/').map_or("", |slash| &authority[slash..])
            });
        if scheme.eq_ignore_ascii_case("data") {
            return (guess_data_type(path), None);
        }
        return guess_file_type(path);
    }
    guess_file_type(&cleaned)
}

/// The type of a `data:` URL: the part before `;` or `,`, or `text/plain`
/// when it holds `=` or no `/`; nothing without a comma.
#[cfg(any(
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "admin"
))]
fn guess_data_type(path: &str) -> Option<String> {
    let comma: usize = path.find(',')?;
    let declared: &str = path[..comma].split(';').next().unwrap_or_default();
    if declared.contains('=') || !declared.contains('/') {
        return Some("text/plain".to_owned());
    }
    Some(declared.to_owned())
}

/// `MimeTypes._guess_file_type` with `posixpath.splitext`.
#[cfg(any(
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "admin"
))]
fn guess_file_type(path: &str) -> (Option<String>, Option<&'static str>) {
    let (mut base, mut ext): (String, String) = split_extension(path);
    while let Some((_, expanded)) = SUFFIX_MAP
        .iter()
        .find(|(suffix, _)| *suffix == ext.to_lowercase())
    {
        (base, ext) = split_extension(&format!("{base}{expanded}"));
    }
    let encoding: Option<&'static str> = ENCODINGS_MAP
        .iter()
        .find(|(suffix, _)| *suffix == ext)
        .map(|(_, encoding)| *encoding);
    if encoding.is_some() {
        (_, ext) = split_extension(&base);
    }
    let lower: String = ext.to_lowercase();
    let content_type: Option<String> = TYPES_MAP
        .iter()
        .find(|(suffix, _)| *suffix == lower)
        .map(|(_, content_type)| (*content_type).to_owned());
    (content_type, encoding)
}

/// `posixpath.splitext`: leading dots of the last component are not an
/// extension.
#[cfg(any(
    feature = "email",
    feature = "http",
    feature = "storage",
    feature = "admin"
))]
fn split_extension(path: &str) -> (String, String) {
    let start: usize = path.rfind('/').map_or(0, |index| index + 1);
    let name: &str = &path[start..];
    match name.rfind('.') {
        Some(dot) if name[..dot].bytes().any(|byte| byte != b'.') => {
            (path[..start + dot].to_owned(), name[dot..].to_owned())
        }
        _ => (path.to_owned(), String::new()),
    }
}
