use http::HeaderMap;
use std::net::IpAddr;

/// Resolves the client IP for proxy telemetry.
///
/// The socket peer is authoritative unless `trust_forwarded_headers` is enabled.
/// In that case `X-Real-IP` is preferred, then the first valid IP in
/// `X-Forwarded-For`. Invalid values fall back to the socket peer.
pub fn extract_client_ip(
    peer_ip: Option<IpAddr>,
    trust_forwarded_headers: bool,
    headers: &HeaderMap,
) -> Option<IpAddr> {
    if trust_forwarded_headers {
        if let Some(ip) = header_ip(headers, "x-real-ip") {
            return Some(ip);
        }

        if let Some(forwarded_for) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
        {
            for candidate in forwarded_for.split(',') {
                if let Some(ip) = parse_ip(candidate) {
                    return Some(ip);
                }
            }
        }
    }

    peer_ip
}

fn header_ip(headers: &HeaderMap, name: &str) -> Option<IpAddr> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_ip)
}

fn parse_ip(value: &str) -> Option<IpAddr> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }

    let without_brackets = if let Some(rest) = value.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        value
    };

    if let Ok(ip) = without_brackets.parse::<IpAddr>() {
        return Some(ip);
    }

    // Accept IPv4 with an explicit port, e.g. `203.0.113.7:443`.
    if let Some((host, port)) = value.rsplit_once(':')
        && !port.is_empty()
        && port.chars().all(|c| c.is_ascii_digit())
        && let Ok(ip) = host.parse::<IpAddr>()
    {
        return Some(ip);
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::HeaderValue;

    fn ip(value: &str) -> IpAddr {
        value.parse().unwrap()
    }

    #[test]
    fn uses_peer_by_default() {
        let headers = HeaderMap::new();
        assert_eq!(
            extract_client_ip(Some(ip("203.0.113.10")), false, &headers),
            Some(ip("203.0.113.10"))
        );
    }

    #[test]
    fn ignores_forwarded_headers_when_not_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.1"));
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("198.51.100.2, 10.0.0.1"),
        );

        assert_eq!(
            extract_client_ip(Some(ip("203.0.113.10")), false, &headers),
            Some(ip("203.0.113.10"))
        );
    }

    #[test]
    fn uses_x_real_ip_when_trusted() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("198.51.100.1"));

        assert_eq!(
            extract_client_ip(Some(ip("203.0.113.10")), true, &headers),
            Some(ip("198.51.100.1"))
        );
    }

    #[test]
    fn falls_back_to_first_valid_x_forwarded_for() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-forwarded-for",
            HeaderValue::from_static("not-an-ip, 198.51.100.2, 10.0.0.1"),
        );

        assert_eq!(
            extract_client_ip(Some(ip("203.0.113.10")), true, &headers),
            Some(ip("198.51.100.2"))
        );
    }

    #[test]
    fn falls_back_to_peer_for_invalid_headers() {
        let mut headers = HeaderMap::new();
        headers.insert("x-real-ip", HeaderValue::from_static("invalid"));
        headers.insert("x-forwarded-for", HeaderValue::from_static("invalid"));

        assert_eq!(
            extract_client_ip(Some(ip("203.0.113.10")), true, &headers),
            Some(ip("203.0.113.10"))
        );
    }

    #[test]
    fn parses_ipv4_with_port_and_ipv6_brackets() {
        assert_eq!(parse_ip("203.0.113.7:443"), Some(ip("203.0.113.7")));
        assert_eq!(parse_ip("[2001:db8::1]:443"), Some(ip("2001:db8::1")));
        assert_eq!(parse_ip("[2001:db8::1]"), Some(ip("2001:db8::1")));
    }
}
