/// Normalizes a request path into a low-cardinality endpoint.
///
/// Query strings are removed, at most three path segments are kept, and
/// numeric, UUID and long hexadecimal segments are replaced with `:id`.
pub fn normalize_endpoint(path: &str) -> String {
    let path = path.split('?').next().unwrap_or(path);
    let mut endpoint = String::new();

    for segment in path
        .split('/')
        .filter(|segment| !segment.is_empty())
        .take(3)
    {
        endpoint.push('/');
        endpoint.push_str(&normalize_segment(segment));
    }

    if endpoint.is_empty() {
        "/".to_string()
    } else {
        endpoint
    }
}

fn normalize_segment(segment: &str) -> String {
    if is_numeric(segment) || is_uuid(segment) || is_long_hex(segment) {
        return ":id".to_string();
    }

    segment.chars().take(64).collect()
}

fn is_numeric(segment: &str) -> bool {
    segment.parse::<i64>().is_ok()
}

fn is_uuid(segment: &str) -> bool {
    uuid::Uuid::parse_str(segment).is_ok()
}

fn is_long_hex(segment: &str) -> bool {
    segment.len() >= 16 && segment.chars().all(|c| c.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_numeric_ids() {
        assert_eq!(
            normalize_endpoint("/api/users/123/photos"),
            "/api/users/:id"
        );
        assert_eq!(normalize_endpoint("/api/users/-42"), "/api/users/:id");
    }

    #[test]
    fn normalizes_uuid_and_hex_ids() {
        assert_eq!(
            normalize_endpoint("/api/users/550e8400-e29b-41d4-a716-446655440000"),
            "/api/users/:id"
        );
        assert_eq!(
            normalize_endpoint("/blob/0123456789abcdef0123456789abcdef"),
            "/blob/:id"
        );
    }

    #[test]
    fn keeps_git_paths() {
        assert_eq!(
            normalize_endpoint("/ana/web.git/git-upload-pack"),
            "/ana/web.git/git-upload-pack"
        );
    }

    #[test]
    fn strips_query_string() {
        assert_eq!(
            normalize_endpoint("/api/users/123?page=2"),
            "/api/users/:id"
        );
    }

    #[test]
    fn handles_empty_and_root_paths() {
        assert_eq!(normalize_endpoint(""), "/");
        assert_eq!(normalize_endpoint("/"), "/");
        assert_eq!(normalize_endpoint("//"), "/");
    }

    #[test]
    fn truncates_long_segments_without_breaking_utf8() {
        let segment = "á".repeat(100);
        let normalized = normalize_endpoint(&format!("/{segment}"));
        assert_eq!(normalized.chars().filter(|c| *c == 'á').count(), 64);
        assert!(normalized.starts_with('/'));
    }

    #[test]
    fn limits_to_three_segments() {
        assert_eq!(
            normalize_endpoint("/api/users/123/photos/456/comments"),
            "/api/users/:id"
        );
    }

    #[test]
    fn collapses_trailing_slashes() {
        assert_eq!(normalize_endpoint("/api/users/"), "/api/users");
    }
}
