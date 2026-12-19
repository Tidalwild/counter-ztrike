//! Source-first public HTML reader (zero Chromium required for static pages).

use crate::projection::{
    detect_wall, extract_origin, is_protected_input_type, sha256_hex, truncate_utf8, Control,
    PageProjection, MAX_CONTROLS, MAX_TEXT_BYTES,
};
use std::collections::BTreeSet;
use std::process::Command;

pub const MAX_HTML_BYTES: usize = 512 * 1024;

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

pub fn validate_public_url(url: &str) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("only http:// and https:// URLs are allowed".into());
    }
    if trimmed
        .bytes()
        .any(|b| b == 0 || b == b'\r' || b == b'\n' || b.is_ascii_control())
    {
        return Err("invalid control character in URL".into());
    }
    Ok(())
}

pub fn fetch_public_html(url: &str) -> Result<PageProjection, String> {
    validate_public_url(url)?;
    let out = Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--max-redirs",
            "5",
            "--max-time",
            "15",
            "--max-filesize",
            &MAX_HTML_BYTES.to_string(),
            "--user-agent",
            "counter-ztrike/0.1 (+source-first-reader)",
            "--",
            url.trim(),
        ])
        .output()
        .map_err(|e| format!("failed to run curl: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "fetch failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let html = String::from_utf8_lossy(&out.stdout);
    Ok(parse_html_projection(url.trim(), &html))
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
}
