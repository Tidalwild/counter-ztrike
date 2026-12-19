//! Incremental AX/DOM Delta + Redacted XHR/Fetch JSON Extraction.

use crate::cdp::CdpClient;
use crate::projection::{truncate_utf8, Control, PageProjection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const MAX_DIFF_ITEMS: usize = 25;
const MAX_DIFF_LINES: usize = 12;
const MAX_DIFF_BYTES: usize = 600;
const MAX_XHR: usize = 5;
const MAX_XHR_BYTES: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlChange {
    pub id: String,
    pub role: String,
    pub before_name: String,
    pub after_name: String,
    pub before_value: String,
    pub after_value: String,
    pub before_disabled: bool,
    pub after_disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDelta {
    pub url_changed: Option<(String, String)>,
    pub title_changed: Option<(String, String)>,
    pub added_controls: Vec<Control>,
    pub removed_control_ids: Vec<String>,
    pub changed_controls: Vec<ControlChange>,
    pub added_text_lines: Vec<String>,
    pub unchanged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct XhrSummary {
    pub request_id: String,
    pub url: String,
    pub status: u16,
    pub mime_type: String,
    pub body_preview: String,
    pub truncated: bool,
}

pub fn diff_projections(before: &PageProjection, after: &PageProjection) -> PageDelta {
    let url_changed = (before.url != after.url).then(|| (before.url.clone(), after.url.clone()));
    let title_changed =
        (before.title != after.title).then(|| (before.title.clone(), after.title.clone()));
    let before_map: BTreeMap<&str, &Control> =
        before.controls.iter().map(|c| (c.id.as_str(), c)).collect();
    let after_map: BTreeMap<&str, &Control> =
        after.controls.iter().map(|c| (c.id.as_str(), c)).collect();

    let mut added_controls = Vec::new();
    let mut changed_controls = Vec::new();
    for c in &after.controls {
        match before_map.get(c.id.as_str()) {
            None if added_controls.len() < MAX_DIFF_ITEMS => added_controls.push(c.clone()),
            Some(prev)
                if (prev.name != c.name
                    || prev.value != c.value
                    || prev.disabled != c.disabled
                    || prev.role != c.role)
                    && changed_controls.len() < MAX_DIFF_ITEMS =>
            {
                changed_controls.push(ControlChange {
                    id: c.id.clone(),
                    role: c.role.clone(),
                    before_name: prev.name.clone(),
                    after_name: c.name.clone(),
                    before_value: prev.value.clone(),
                    after_value: c.value.clone(),
                    before_disabled: prev.disabled,
                    after_disabled: c.disabled,
                });
            }
            _ => {}
        }
    }
    let removed_control_ids: Vec<String> = before
        .controls
        .iter()
        .filter(|c| !after_map.contains_key(c.id.as_str()))
        .take(MAX_DIFF_ITEMS)
        .map(|c| c.id.clone())
        .collect();

    let before_lines: BTreeSet<&str> = before
        .text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut added_text_lines = Vec::new();
    let mut bytes = 0usize;
    for line in after.text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if !before_lines.contains(line) {
            if added_text_lines.len() >= MAX_DIFF_LINES || bytes + line.len() > MAX_DIFF_BYTES {
                break;
            }
            bytes += line.len();
            added_text_lines.push(line.to_string());
        }
    }
    let unchanged = url_changed.is_none()
        && title_changed.is_none()
        && added_controls.is_empty()
        && removed_control_ids.is_empty()
        && changed_controls.is_empty()
        && added_text_lines.is_empty();
    PageDelta {
        url_changed,
        title_changed,
        added_controls,
        removed_control_ids,
        changed_controls,
        added_text_lines,
        unchanged,
    }
}

impl PageDelta {
    pub fn render_compact(&self, xhrs: &[XhrSummary]) -> String {
        if self.unchanged && xhrs.is_empty() {
            return "NO_VISIBLE_CHANGE".to_string();
        }
        let mut out = String::new();
        if let Some((a, b)) = &self.url_changed {
            let _ = writeln!(&mut out, "URL: {a} -> {b}");
        }
        if let Some((a, b)) = &self.title_changed {
            let _ = writeln!(&mut out, "TITLE: {a} -> {b}");
        }
        for c in &self.added_controls {
            let _ = writeln!(
                &mut out,
                "+CTRL {} [{}] \"{}\" disabled={}",
                c.id, c.role, c.name, c.disabled
            );
        }
        for id in &self.removed_control_ids {
            let _ = writeln!(&mut out, "-CTRL {id}");
        }
        for c in &self.changed_controls {
            let _ = writeln!(
                &mut out,
                "~CTRL {} [{}] \"{}\"->\"{}\" val:\"{}\"->\"{}\"",
                c.id, c.role, c.before_name, c.after_name, c.before_value, c.after_value
            );
        }
        for line in &self.added_text_lines {
            let _ = writeln!(&mut out, "+TEXT {line}");
        }
        for x in xhrs {
            let _ = writeln!(&mut out, "XHR {} {} {}", x.status, x.url, x.body_preview);
        }
        out.trim_end().to_string()
    }
}

pub fn redact_url_query(raw_url: &str) -> String {
    let (without_frag, frag) = match raw_url.split_once('#') {
        Some((l, r)) => (l, Some(r)),
        None => (raw_url, None),
    };
    let Some((base, qs)) = without_frag.split_once('?') else {
        return raw_url.to_string();
    };
    let sensitive = [
        "password",
        "token",
        "secret",
        "auth",
        "cookie",
        "card",
        "cvv",
        "ssn",
        "otp",
        "pin",
        "bearer",
        "session",
        "apikey",
        "api_key",
        "key",
        "code",
        "sig",
        "signature",
    ];
    let pairs: Vec<String> = qs
        .split('&')
        .map(|part| {
            let Some((k, v)) = part.split_once('=') else {
                return part.to_string();
            };
            let kl = k.to_ascii_lowercase();
            if sensitive.iter().any(|n| kl.contains(n)) {
                format!("{k}=[REDACTED]")
            } else {
                format!("{k}={v}")
            }
        })
        .collect();
    let mut out = format!("{base}?{}", pairs.join("&"));
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

pub fn redact_json_value(val: &mut Value) {
    match val {
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                let low = k.to_ascii_lowercase();
                if [
                    "password", "token", "secret", "auth", "cookie", "card", "cvv", "ssn", "otp",
                    "pin", "bearer", "session", "apikey", "api_key",
                ]
                .iter()
                .any(|n| low.contains(n))
                {
                    *v = Value::String("[REDACTED]".to_string());
                } else {
                    redact_json_value(v);
                }
            }
        }
        Value::Array(arr) => arr.iter_mut().for_each(redact_json_value),
        _ => {}
    }
}

pub fn extract_xhr_from_events(cdp: &mut CdpClient, events: Vec<Value>) -> Vec<XhrSummary> {
    let mut out = Vec::new();
    for ev in events {
        if out.len() >= MAX_XHR {
            break;
        }
        if ev.get("method").and_then(Value::as_str) != Some("Network.responseReceived") {
            continue;
        }
        let Some(params) = ev.get("params") else {
            continue;
        };
        let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
        if !matches!(kind, "XHR" | "Fetch") {
            continue;
        }
        let Some(resp) = params.get("response") else {
            continue;
        };
        let mime = resp.get("mimeType").and_then(Value::as_str).unwrap_or("");
        if !mime.to_ascii_lowercase().contains("json") {
            continue;
        }
        let req_id = params
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if req_id.is_empty() {
            continue;
        }
        let url = resp
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let status = resp.get("status").and_then(Value::as_u64).unwrap_or(0) as u16;
        let (body_preview, truncated) =
            match cdp.send_command("Network.getResponseBody", json!({ "requestId": req_id })) {
                Ok(res)
                    if !res
                        .get("base64Encoded")
                        .and_then(Value::as_bool)
                        .unwrap_or(false) =>
                {
                    let raw = res.get("body").and_then(Value::as_str).unwrap_or("");
                    if let Ok(mut parsed) = serde_json::from_str::<Value>(raw) {
                        redact_json_value(&mut parsed);
                        truncate_utf8(&parsed.to_string(), MAX_XHR_BYTES)
                    } else {
                        truncate_utf8(raw, MAX_XHR_BYTES)
                    }
                }
                _ => (String::new(), false),
            };
        out.push(XhrSummary {
            request_id: req_id,
            url: redact_url_query(&url),
            status,
            mime_type: mime.to_string(),
            body_preview,
            truncated,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_proj(url: &str, text: &str, controls: Vec<Control>) -> PageProjection {
        PageProjection {
            url: url.into(),
            origin: "https://example.test".into(),
            title: "Shop".into(),
            headings: vec![],
            text: text.into(),
            truncated: false,
            active_modal_title: None,
            wall_detected: None,
            controls,
            context_hash: "h".into(),
        }
    }

    #[test]
    fn diff_and_xhr_redaction_work_cleanly() {
        let a = mk_proj(
            "https://example.test/a",
            "Welcome",
            vec![Control {
                id: "e0".into(),
                role: "textbox".into(),
                name: "Search".into(),
                value: "".into(),
                disabled: false,
                backend_dom_node_id: 1,
            }],
        );
        let b = mk_proj(
            "https://example.test/b",
            "Welcome\nResult: Rust",
            vec![
                Control {
                    id: "e0".into(),
                    role: "textbox".into(),
                    name: "Search".into(),
                    value: "Rust".into(),
                    disabled: false,
                    backend_dom_node_id: 1,
                },
                Control {
                    id: "e1".into(),
                    role: "button".into(),
                    name: "Open".into(),
                    value: "".into(),
                    disabled: false,
                    backend_dom_node_id: 2,
                },
            ],
        );
        let delta = diff_projections(&a, &b);
        assert_eq!(
            redact_url_query("https://api.example/x?q=ok&token=SECRET&api_key=K#h"),
            "https://api.example/x?q=ok&token=[REDACTED]&api_key=[REDACTED]#h"
        );
        assert!(!delta.unchanged);
        let rendered = delta.render_compact(&[]);
        assert!(rendered.contains("URL: https://example.test/a -> https://example.test/b"));
        assert!(rendered.contains("+CTRL e1"));
        assert!(rendered.contains("~CTRL e0"));
        assert!(rendered.contains("+TEXT Result: Rust"));
        assert_eq!(
            diff_projections(&a, &a).render_compact(&[]),
            "NO_VISIBLE_CHANGE"
        );

        let mut payload = json!({
            "item": "Book",
            "api_key": "sk-secret",
            "nested": { "password": "pw", "sessionId": "abc", "price": 12 }
        });
        redact_json_value(&mut payload);
        assert_eq!(payload["item"], "Book");
        assert_eq!(payload["api_key"], "[REDACTED]");
        assert_eq!(payload["nested"]["password"], "[REDACTED]");
        assert_eq!(payload["nested"]["sessionId"], "[REDACTED]");
        assert_eq!(payload["nested"]["price"], 12);
    }
}
