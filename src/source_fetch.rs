//! Source-first public HTML reader (zero Chromium required for static pages).

use crate::projection::{
    detect_wall, extract_origin, is_protected_input_type, sha256_hex, truncate_utf8, Control,
    PageProjection, MAX_CONTROLS, MAX_TEXT_BYTES,
};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, ToSocketAddrs};
use std::process::Command;

pub const MAX_HTML_BYTES: usize = 512 * 1024;
const MAX_REDIRECTS: usize = 5;

fn decode_entities(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn attr_value(attrs: &str, key: &str) -> Option<String> {
    let low = attrs.to_ascii_lowercase();
    let mut pos = 0usize;
    let needle = format!("{key}=");
    while let Some(rel) = low[pos..].find(&needle) {
        let idx = pos + rel;
        let boundary_ok = idx == 0
            || !low.as_bytes()[idx - 1].is_ascii_alphanumeric() && low.as_bytes()[idx - 1] != b'-';
        let start = idx + needle.len();
        if !boundary_ok {
            pos = start;
            continue;
        }
        let rest = attrs[start..].trim_start();
        if let Some(q) = rest.chars().next() {
            if q == '"' || q == '\'' {
                let inner = &rest[q.len_utf8()..];
                if let Some(end) = inner.find(q) {
                    return Some(decode_entities(&inner[..end]));
                }
                return None;
            }
            let end = rest
                .find(|c: char| c.is_ascii_whitespace() || c == '>')
                .unwrap_or(rest.len());
            return Some(decode_entities(&rest[..end]));
        }
        pos = start;
    }
    None
}

fn strip_blocks(html: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let low = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len());
    let mut idx = 0usize;
    while let Some(rel) = low[idx..].find(&open) {
        let start = idx + rel;
        let after = start + open.len();
        let next_ch = low[after..].chars().next();
        if matches!(next_ch, Some(c) if c.is_ascii_alphanumeric() || c == '-') {
            out.push_str(&html[idx..after]);
            idx = after;
            continue;
        }
        out.push_str(&html[idx..start]);
        if let Some(end_rel) = low[after..].find(&close) {
            idx = after + end_rel + close.len();
        } else {
            return out;
        }
    }
    out.push_str(&html[idx..]);
    out
}

fn strip_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_ws(&decode_entities(&out))
}

fn extract_tag_text(html: &str, tag: &str) -> Vec<(String, String)> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let low = html.to_ascii_lowercase();
    let mut items = Vec::new();
    let mut idx = 0usize;
    while let Some(rel) = low[idx..].find(&open) {
        let start = idx + rel;
        let after = start + open.len();
        let next_ch = low[after..].chars().next();
        if matches!(next_ch, Some(c) if c.is_ascii_alphanumeric() || c == '-') {
            idx = after;
            continue;
        }
        let Some(gt_rel) = html[after..].find('>') else {
            break;
        };
        let attrs = &html[after..after + gt_rel];
        let body_start = after + gt_rel + 1;
        let Some(end_rel) = low[body_start..].find(&close) else {
            break;
        };
        let text = strip_tags(&html[body_start..body_start + end_rel]);
        items.push((attrs.to_string(), text));
        idx = body_start + end_rel + close.len();
    }
    items
}

fn extract_input_tags(html: &str) -> Vec<String> {
    let low = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut idx = 0usize;
    while let Some(rel) = low[idx..].find("<input") {
        let start = idx + rel;
        let after = start + 6;
        let next_ch = low[after..].chars().next();
        if matches!(next_ch, Some(c) if c.is_ascii_alphanumeric() || c == '-') {
            idx = after;
            continue;
        }
        let Some(gt_rel) = html[after..].find('>') else {
            break;
        };
        out.push(html[after..after + gt_rel].to_string());
        idx = after + gt_rel + 1;
    }
    out
}

pub fn parse_html_projection(url: &str, raw_html: &str) -> PageProjection {
    let html_bounded = truncate_utf8(raw_html, MAX_HTML_BYTES).0;
    let cleaned = strip_blocks(
        &strip_blocks(&strip_blocks(&html_bounded, "script"), "style"),
        "noscript",
    );
    let title = extract_tag_text(&cleaned, "title")
        .into_iter()
        .next()
        .map(|(_, t)| truncate_utf8(&t, 200).0)
        .unwrap_or_default();

    let mut headings = Vec::new();
    for tag in ["h1", "h2", "h3"] {
        for (_, text) in extract_tag_text(&cleaned, tag) {
            if !text.is_empty() && headings.len() < 40 {
                headings.push(truncate_utf8(&text, 200).0);
            }
        }
    }

    let mut controls = Vec::new();
    let mut blocked = BTreeSet::new();
    let mut truncated = raw_html.len() > MAX_HTML_BYTES;
    let mut next_bid = 1i64;

    for (attrs, text) in extract_tag_text(&cleaned, "a") {
        if controls.len() >= MAX_CONTROLS {
            truncated = true;
            break;
        }
        let href = attr_value(&attrs, "href").unwrap_or_default();
        if href.is_empty() || text.is_empty() {
            continue;
        }
        controls.push(Control {
            id: format!("e{}", controls.len()),
            role: "link".into(),
            name: truncate_utf8(&text, 200).0,
            value: truncate_utf8(&href, 256).0,
            disabled: false,
            backend_dom_node_id: next_bid,
        });
        next_bid += 1;
    }

    for (attrs, text) in extract_tag_text(&cleaned, "button") {
        if controls.len() >= MAX_CONTROLS {
            truncated = true;
            break;
        }
        let label = if !text.is_empty() {
            text
        } else {
            attr_value(&attrs, "aria-label").unwrap_or_default()
        };
        if label.is_empty() {
            continue;
        }
        let disabled = attrs.to_ascii_lowercase().contains("disabled");
        controls.push(Control {
            id: format!("e{}", controls.len()),
            role: "button".into(),
            name: truncate_utf8(&label, 200).0,
            value: String::new(),
            disabled,
            backend_dom_node_id: next_bid,
        });
        next_bid += 1;
    }

    for attrs in extract_input_tags(&cleaned) {
        let ty = attr_value(&attrs, "type").unwrap_or_else(|| "text".into());
        if is_protected_input_type(&ty) {
            blocked.insert(format!("protected-{next_bid}"));
            next_bid += 1;
            continue;
        }
        if controls.len() >= MAX_CONTROLS {
            truncated = true;
            break;
        }
        let role = match ty.to_ascii_lowercase().as_str() {
            "search" => "searchbox",
            "submit" | "button" => "button",
            "checkbox" => "checkbox",
            "radio" => "radio",
            _ => "textbox",
        };
        let label = attr_value(&attrs, "aria-label")
            .or_else(|| attr_value(&attrs, "placeholder"))
            .or_else(|| attr_value(&attrs, "name"))
            .unwrap_or_else(|| role.into());
        let val = attr_value(&attrs, "value").unwrap_or_default();
        controls.push(Control {
            id: format!("e{}", controls.len()),
            role: role.into(),
            name: truncate_utf8(&label, 200).0,
            value: truncate_utf8(&val, 256).0,
            disabled: attrs.to_ascii_lowercase().contains("disabled"),
            backend_dom_node_id: next_bid,
        });
        next_bid += 1;
    }

    let plain = strip_tags(&cleaned);
    let (text, text_trunc) = truncate_utf8(&plain, MAX_TEXT_BYTES);
    truncated |= text_trunc;
    let wall_detected = detect_wall(url, &title, &text, &blocked);
    let context_hash = sha256_hex(&serde_json::json!([url, &text, controls.len()]).to_string());

    PageProjection {
        url: url.to_string(),
        origin: extract_origin(url),
        title,
        headings,
        text,
        truncated,
        active_modal_title: None,
        wall_detected,
        controls,
        context_hash,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedPublicUrl {
    pub url: String,
    pub scheme: String,
    pub host: String,
    pub port: u16,
    pub pinned_ip: IpAddr,
}

fn is_blocked_ipv4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_documentation()
        || (o[0] == 100 && (64..=127).contains(&o[1])) // CGNAT 100.64.0.0/10
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)) // benchmarking 198.18.0.0/15
        || o[0] == 0
}

fn is_blocked_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_blocked_ipv4(v4);
    }
    let seg = ip.segments();
    ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || (seg[0] & 0xfe00) == 0xfc00 // unique local fc00::/7
        || (seg[0] & 0xffc0) == 0xfe80 // link-local fe80::/10
        || (seg[0] == 0x2001 && seg[1] == 0x0db8) // documentation 2001:db8::/32
}

pub fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4(v4),
        IpAddr::V6(v6) => is_blocked_ipv6(v6),
    }
}

fn parse_scheme_host_port(trimmed: &str) -> Result<(String, String, u16, String), String> {
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        ("https".to_string(), r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        ("http".to_string(), r)
    } else {
        return Err("only http:// and https:// URLs are allowed".into());
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let path_and_more = &rest[authority_end..];
    if authority.is_empty() {
        return Err("missing host in URL".into());
    }
    if authority.contains('@') {
        return Err("embedded credentials in URL are refused".into());
    }
    let default_port = if scheme == "https" { 443 } else { 80 };
    let (host, port) = if let Some(after_l) = authority.strip_prefix('[') {
        let Some(rb) = after_l.find(']') else {
            return Err("invalid IPv6 literal in URL".into());
        };
        let h = &after_l[..rb];
        let tail = &after_l[rb + 1..];
        let p = if let Some(ps) = tail.strip_prefix(':') {
            ps.parse::<u16>()
                .map_err(|_| "invalid port in URL".to_string())?
        } else if tail.is_empty() {
            default_port
        } else {
            return Err("invalid IPv6 authority in URL".into());
        };
        (h.to_string(), p)
    } else if let Some((h, ps)) = authority.rsplit_once(':') {
        let p = ps
            .parse::<u16>()
            .map_err(|_| "invalid port in URL".to_string())?;
        (h.to_string(), p)
    } else {
        (authority.to_string(), default_port)
    };
    if host.is_empty() {
        return Err("missing host in URL".into());
    }
    Ok((
        scheme,
        host.to_ascii_lowercase(),
        port,
        path_and_more.into(),
    ))
}

fn is_blocked_hostname(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    h == "localhost"
        || h.ends_with(".localhost")
        || h.ends_with(".local")
        || h.ends_with(".internal")
        || h == "metadata.google.internal"
}

fn validate_url_syntax(trimmed: &str) -> Result<(String, String, u16, String), String> {
    if trimmed
        .bytes()
        .any(|b| b == 0 || b == b'\r' || b == b'\n' || b.is_ascii_control())
    {
        return Err("invalid control character in URL".into());
    }
    let parsed = parse_scheme_host_port(trimmed)?;
    if is_blocked_hostname(&parsed.1) {
        return Err(format!("ssrf_blocked_host: {}", parsed.1));
    }
    if let Ok(ip) = parsed.1.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(format!("ssrf_blocked_ip: {ip}"));
        }
    }
    Ok(parsed)
}

pub fn validate_public_url(url: &str) -> Result<(), String> {
    let _ = validate_url_syntax(url.trim())?;
    Ok(())
}

pub fn resolve_public_url(url: &str) -> Result<ResolvedPublicUrl, String> {
    let trimmed = url.trim();
    let (scheme, host, port, _) = validate_url_syntax(trimmed)?;
    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_blocked_ip(ip) {
            return Err(format!("ssrf_blocked_ip: {ip}"));
        }
        return Ok(ResolvedPublicUrl {
            url: trimmed.to_string(),
            scheme,
            host,
            port,
            pinned_ip: ip,
        });
    }
    let addrs: Vec<_> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("dns_resolve_failed for {host}: {e}"))?
        .collect();
    if addrs.is_empty() {
        return Err(format!("dns_resolve_empty for {host}"));
    }
    for addr in &addrs {
        if is_blocked_ip(addr.ip()) {
            return Err(format!("ssrf_blocked_resolved_ip: {host} -> {}", addr.ip()));
        }
    }
    Ok(ResolvedPublicUrl {
        url: trimmed.to_string(),
        scheme,
        host,
        port,
        pinned_ip: addrs[0].ip(),
    })
}

fn split_headers_and_body(raw: &[u8]) -> (&[u8], &[u8]) {
    let mut offset = 0usize;
    while offset < raw.len() {
        let slice = &raw[offset..];
        let sep_pos = slice
            .windows(4)
            .position(|w| w == b"\r\n\r\n")
            .map(|p| (p, 4))
            .or_else(|| slice.windows(2).position(|w| w == b"\n\n").map(|p| (p, 2)));
        let Some((p, slen)) = sep_pos else {
            return (&[], slice);
        };
        let hdr = &slice[..p];
        let next = &slice[p + slen..];
        if hdr.starts_with(b"HTTP/")
            && hdr.windows(3).any(|w| w == b"100")
            && next.starts_with(b"HTTP/")
        {
            offset += p + slen;
            continue;
        }
        return (hdr, next);
    }
    (&[], raw)
}

fn resolve_redirect(base: &ResolvedPublicUrl, location: &str) -> Result<String, String> {
    let loc = location.trim();
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return Ok(loc.to_string());
    }
    if let Some(rest) = loc.strip_prefix("//") {
        return Ok(format!("{}://{rest}", base.scheme));
    }
    let port_part = match (base.scheme.as_str(), base.port) {
        ("https", 443) | ("http", 80) => String::new(),
        (_, p) => format!(":{p}"),
    };
    let host_part = if base.host.contains(':') {
        format!("[{}]", base.host)
    } else {
        base.host.clone()
    };
    if loc.starts_with('/') {
        Ok(format!("{}://{host_part}{port_part}{loc}", base.scheme))
    } else {
        Ok(format!("{}://{host_part}{port_part}/{loc}", base.scheme))
    }
}

pub fn fetch_public_html(url: &str) -> Result<PageProjection, String> {
    let mut current = url.trim().to_string();
    for hop in 0..=MAX_REDIRECTS {
        let resolved = resolve_public_url(&current)?;
        let pin_ip = match resolved.pinned_ip {
            IpAddr::V4(v4) => v4.to_string(),
            IpAddr::V6(v6) => format!("[{v6}]"),
        };
        let resolve_arg = format!("{}:{}:{pin_ip}", resolved.host, resolved.port);
        let out = Command::new("curl")
            .args([
                "--silent",
                "--show-error",
                "--max-redirs",
                "0",
                "--proto",
                "=http,https",
                "--resolve",
                &resolve_arg,
                "--include",
                "--max-time",
                "15",
                "--max-filesize",
                &MAX_HTML_BYTES.to_string(),
                "--user-agent",
                "counter-ztrike/0.1 (+source-first-reader)",
                "--",
                &resolved.url,
            ])
            .output()
            .map_err(|e| format!("failed to run curl: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "fetch failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let (hdr_bytes, body_bytes) = split_headers_and_body(&out.stdout);
        let hdr_str = String::from_utf8_lossy(hdr_bytes);
        let status_code: u16 = hdr_str
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(200);
        if (300..400).contains(&status_code) {
            if hop >= MAX_REDIRECTS {
                return Err("too many redirects".into());
            }
            let loc = hdr_str
                .lines()
                .find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    if k.trim().eq_ignore_ascii_case("location") {
                        Some(v.trim().to_string())
                    } else {
                        None
                    }
                })
                .ok_or_else(|| "redirect missing Location header".to_string())?;
            current = resolve_redirect(&resolved, &loc)?;
            continue;
        }
        let html = String::from_utf8_lossy(body_bytes);
        return Ok(parse_html_projection(&resolved.url, &html));
    }
    Err("too many redirects".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_html_strips_scripts_scrubs_passwords_and_detects_walls() {
        let html = r#"
            <html><head><title>Parts &amp; Docs</title><style>.x{color:red}</style></head>
            <body>
              <script>window.secret="leak";</script>
              <h1>Support Hub</h1>
              <a href="/help">Help Center</a>
              <input type="search" aria-label="Search docs" placeholder="Find..." />
              <input type="password" name="pw" value="SUPER_SECRET_PW" />
              <button>Open Ticket</button>
            </body></html>
        "#;
        let p = parse_html_projection("https://docs.example.com/", html);
        assert_eq!(p.title, "Parts & Docs");
        assert_eq!(p.headings, vec!["Support Hub"]);
        assert!(!p.text.contains("leak"));
        assert!(!p.text.contains("color:red"));
        assert!(!p
            .controls
            .iter()
            .any(|c| c.value.contains("SUPER_SECRET_PW")));
        assert!(p
            .controls
            .iter()
            .any(|c| c.role == "link" && c.name == "Help Center"));
        assert!(p
            .controls
            .iter()
            .any(|c| c.role == "searchbox" && c.name == "Search docs"));
        assert!(p
            .controls
            .iter()
            .any(|c| c.role == "button" && c.name == "Open Ticket"));
        assert_eq!(p.wall_detected.as_deref(), Some("auth_or_otp"));
        assert!(validate_public_url("file:///etc/passwd").is_err());
        assert!(validate_public_url("https://example.com").is_ok());
    }

    #[test]
    fn ssrf_guard_blocks_loopback_private_metadata_and_ipv4_mapped() {
        let blocked = [
            "http://127.0.0.1:7711/",
            "http://localhost/",
            "http://sub.localhost/secret",
            "http://169.254.169.254/latest/meta-data",
            "http://10.0.0.1/",
            "http://172.16.0.5/",
            "http://192.168.1.1/",
            "http://100.64.0.1/",
            "http://0.0.0.0/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://[fe80::1]/",
            "http://[fc00::1]/",
            "http://user:pass@example.com/",
            "http://metadata.google.internal/",
            "file:///etc/passwd",
        ];
        for url in blocked {
            assert!(
                validate_public_url(url).is_err(),
                "expected SSRF block for {url}"
            );
            assert!(
                resolve_public_url(url).is_err(),
                "expected resolve SSRF block for {url}"
            );
        }
        assert!(validate_public_url("https://www.iana.org/domains/reserved").is_ok());
    }
}
