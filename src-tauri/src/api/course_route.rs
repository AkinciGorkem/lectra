use std::fmt;

use url::Url;

use crate::auth::validate_portal_subdomain;

use super::webview::secure_origin;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CourseAddress<'a> {
    Published(&'a str),
    Draft(i64),
}

impl<'a> CourseAddress<'a> {
    pub(crate) fn from_catalog_path(path: &'a str, course_id: i64) -> Option<Self> {
        if let Some(id) = path.strip_prefix("draft/") {
            let id = id.parse().ok()?;
            return (id == course_id && id > 0).then_some(Self::Draft(id));
        }
        valid_slug(path).then_some(Self::Published(path))
    }
}

impl fmt::Display for CourseAddress<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Published(slug) => f.write_str(slug),
            Self::Draft(id) => write!(f, "draft/{id}"),
        }
    }
}

fn valid_slug(slug: &str) -> bool {
    if slug == "draft" || slug.len() > 512 {
        return false;
    }
    let mut bytes = slug.bytes();
    let mut named = false;
    while let Some(byte) = bytes.next() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' => named = true,
            b'0'..=b'9' | b'-' | b'_' => {}
            b'%' => {
                // Accept percent-encoded international text, never encoded ASCII path separators.
                if !bytes
                    .next()
                    .is_some_and(|high| matches!(high, b'8'..=b'9' | b'A'..=b'F' | b'a'..=b'f'))
                    || !bytes.next().is_some_and(|low| low.is_ascii_hexdigit())
                {
                    return false;
                }
                named = true;
            }
            _ => return false,
        }
    }
    named
}

pub(crate) fn locale(segment: &str) -> bool {
    let ascii_language =
        |part: &str| part.len() == 2 && part.bytes().all(|c| c.is_ascii_alphabetic());
    ascii_language(segment)
        || segment
            .split_once('-')
            .is_some_and(|(language, region)| ascii_language(language) && ascii_language(region))
}

fn course_parts(
    url: &Url,
    course_id: i64,
) -> Option<(CourseAddress<'_>, impl Iterator<Item = &str>)> {
    let mut parts = url.path_segments()?;
    let root = parts.next()?;
    if root != "course" && !(locale(root) && parts.next() == Some("course")) {
        return None;
    }
    let key = parts.next()?;
    let address = if key == "draft" {
        let id = parts.next()?.parse().ok()?;
        if id != course_id || id <= 0 {
            return None;
        }
        CourseAddress::Draft(id)
    } else {
        if !valid_slug(key) {
            return None;
        }
        CourseAddress::Published(key)
    };
    Some((address, parts))
}

pub(crate) fn catalog_address(url: &Url, course_id: i64) -> Option<CourseAddress<'_>> {
    let (address, mut tail) = course_parts(url, course_id)?;
    match tail.next() {
        None => Some(address),
        Some("") if tail.next().is_none() => Some(address),
        _ => None,
    }
}

pub(crate) fn lesson_address<'a>(
    url: &'a Url,
    course_id: i64,
    segment: &str,
    remote_id: i64,
) -> Option<CourseAddress<'a>> {
    let (address, mut tail) = course_parts(url, course_id)?;
    if tail.next()? != "learn"
        || tail.next()? != segment
        || tail.next()?.parse::<i64>().ok()? != remote_id
    {
        return None;
    }
    match tail.next() {
        None => Some(address),
        Some("") if tail.next().is_none() => Some(address),
        _ => None,
    }
}

pub(super) fn catalog_path_from_api(raw: &str, course_id: i64) -> Option<String> {
    let url = if raw.starts_with('/') && !raw.starts_with("//") {
        Url::parse("https://www.udemy.com/").ok()?.join(raw).ok()?
    } else {
        Url::parse(raw).ok()?
    };
    if !secure_origin(&url) {
        return None;
    }
    let host = url.host_str()?;
    if host != "udemy.com" {
        validate_portal_subdomain(host.strip_suffix(".udemy.com")?).ok()?;
    }
    catalog_address(&url, course_id).map(|address| address.to_string())
}
