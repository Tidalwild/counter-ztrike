//! Structural AXTree + DOM Projection, Active Modal Isolation, Protected Field Scrubbing, and Wall Detection.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_CONTROLS: usize = 400;
pub const MAX_TEXT_BYTES: usize = 8000;

const INTERACTIVE_ROLES: &[&str] = &[
    "button", "link", "textbox", "searchbox", "combobox", "checkbox", "radio", "tab", "menuitem",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AxNode {
    pub node_id: String,
    pub role: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub ignored: bool,
    #[serde(default)]
    pub protected: bool,
    #[serde(default)]
    pub disabled: bool,
    #[serde(default)]
    pub backend_dom_node_id: Option<i64>,
    #[serde(default)]
    pub modal: bool,
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub child_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Control {
    pub id: String,
    pub role: String,
    pub name: String,
    pub value: String,
    pub disabled: bool,
    pub backend_dom_node_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageProjection {
    pub url: String,
    pub origin: String,
    pub title: String,
    pub headings: Vec<String>,
    pub text: String,
    pub truncated: bool,
    pub active_modal_title: Option<String>,
    pub wall_detected: Option<String>,
    pub controls: Vec<Control>,
    pub context_hash: String,
}

pub fn sha256_hex(input: &str) -> String {
    let mut h = Sha256::new();
    h.update(input.as_bytes());
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

pub fn truncate_utf8(s: &str, max_bytes: usize) -> (String, bool) {
    if s.len() <= max_bytes {
        return (s.to_string(), false);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    (s[..end].to_string(), true)
}

pub fn is_protected_input_type(ty: &str) -> bool {
    matches!(ty.trim().to_ascii_lowercase().as_str(), "password" | "file" | "hidden")
}

pub fn extract_origin(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return String::new();
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    format!("{scheme}://{authority}")
}

pub fn project_ax_tree(
    url: &str,
    title: &str,
    nodes: &[AxNode],
    dom_input_types: &BTreeMap<i64, String>,
) -> PageProjection {
    let by_id: BTreeMap<&str, &AxNode> = nodes.iter().map(|n| (n.node_id.as_str(), n)).collect();
    let mut blocked = BTreeSet::<String>::new();
    let mut queue = Vec::<String>::new();

    for n in nodes {
        let dom_blocked = n
            .backend_dom_node_id
            .and_then(|bid| dom_input_types.get(&bid))
            .is_some_and(|t| is_protected_input_type(t));
        if (n.protected || dom_blocked) && blocked.insert(n.node_id.clone()) {
            queue.push(n.node_id.clone());
        }
    }
    while let Some(id) = queue.pop() {
        if let Some(node) = by_id.get(id.as_str()) {
            for ch in &node.child_ids {
                if blocked.insert(ch.clone()) {
                    queue.push(ch.clone());
                }
            }
        }
    }

    let (modal_scope, active_modal_title) = detect_active_modal_scope(nodes, &by_id, &blocked);
    let mut headings = Vec::new();
    let mut text_parts = Vec::new();
    let mut controls = Vec::new();
    let mut truncated = false;

    for n in nodes {
        if n.ignored || blocked.contains(&n.node_id) {
            continue;
        }
        let role_low = n.role.to_ascii_lowercase();
        if role_low == "heading" && !n.name.trim().is_empty() {
            let h = truncate_utf8(n.name.trim(), 200).0;
            headings.push(h.clone());
            text_parts.push(h);
        } else if role_low == "statictext" && !n.name.trim().is_empty() {
            text_parts.push(truncate_utf8(n.name.trim(), 200).0);
        }
        let in_modal = modal_scope.as_ref().is_none_or(|scope| scope.contains(&n.node_id));
        if in_modal && INTERACTIVE_ROLES.contains(&role_low.as_str()) {
            if let Some(backend_id) = n.backend_dom_node_id {
                if controls.len() < MAX_CONTROLS {
                    controls.push(Control {
                        id: format!("e{}", controls.len()),
                        role: role_low,
                        name: truncate_utf8(n.name.trim(), 200).0,
                        value: truncate_utf8(&n.value, 256).0,
                        disabled: n.disabled,
                        backend_dom_node_id: backend_id,
                    });
                } else {
                    truncated = true;
                }
            }
        }
    }

    let (text, text_trunc) = truncate_utf8(&text_parts.join("\n"), MAX_TEXT_BYTES);
    truncated |= text_trunc;
    let wall_detected = detect_wall(title, &text, &blocked);
    let context_hash = sha256_hex(&serde_json::json!([url, &text, controls.len()]).to_string());

    PageProjection {
        url: url.to_string(),
        origin: extract_origin(url),
        title: truncate_utf8(title.trim(), 200).0,
        headings,
        text,
        truncated,
        active_modal_title,
        wall_detected,
        controls,
        context_hash,
    }
}

fn detect_active_modal_scope(
    nodes: &[AxNode],
    by_id: &BTreeMap<&str, &AxNode>,
    blocked: &BTreeSet<String>,
) -> (Option<BTreeSet<String>>, Option<String>) {
    for dialog in nodes.iter().rev() {
        if dialog.ignored || blocked.contains(&dialog.node_id) {
            continue;
        }
        let r = dialog.role.to_ascii_lowercase();
        if r != "dialog" && r != "alertdialog" {
            continue;
        }
        let mut scope = BTreeSet::new();
        let mut q = vec![dialog.node_id.clone()];
        let mut interactive_count = 0usize;
        while let Some(id) = q.pop() {
            if !scope.insert(id.clone()) {
                continue;
            }
            if let Some(node) = by_id.get(id.as_str()) {
                let nr = node.role.to_ascii_lowercase();
                if !node.ignored
                    && !blocked.contains(&node.node_id)
                    && INTERACTIVE_ROLES.contains(&nr.as_str())
                    && node.backend_dom_node_id.is_some()
                {
                    interactive_count += 1;
                }
                for ch in &node.child_ids {
                    q.push(ch.clone());
                }
            }
        }
        if (dialog.modal || interactive_count > 0) && interactive_count > 0 {
            let title = (!dialog.name.trim().is_empty())
                .then(|| truncate_utf8(dialog.name.trim(), 120).0)
                .unwrap_or_else(|| "dialog".to_string());
            return (Some(scope), Some(title));
        }
    }
    (None, None)
}

pub fn detect_wall(title: &str, text: &str, blocked: &BTreeSet<String>) -> Option<String> {
    let hay = format!("{title}\n{text}").to_ascii_lowercase();
    for m in [
        "verify you are human", "confirm you are a human", "not a bot",
        "access to this page has been denied", "are you a robot",
        "cloudflare", "turnstile", "recaptcha", "hcaptcha",
        "robot check", "complete the security check", "captcha",
    ] {
        if hay.contains(m) {
            return Some("captcha".to_string());
        }
    }
    for m in [
        "use a passkey", "touch id", "face id", "security key",
        "windows hello", "approve on your phone", "authenticator app", "passkey",
    ] {
        if hay.contains(m) {
            return Some("passkey_or_biometric".to_string());
        }
    }
    if !blocked.is_empty()
        || [
            "enter verification code", "one-time passcode", "sign in to continue",
            "log in to continue", "enter the code sent to",
        ]
        .iter()
        .any(|m| hay.contains(m))
    {
        return Some("auth_or_otp".to_string());
    }
    None
}
