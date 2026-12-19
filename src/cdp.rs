//! Standalone Loopback Chromium CDP Client, Frame/AX Fetcher, Event-Driven Settle & Action Dispatch.

use crate::delta::{extract_xhr_from_events, XhrSummary};
use crate::projection::{project_ax_tree, AxNode, PageProjection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_WS_PAYLOAD: usize = 32 * 1024 * 1024;
const MAX_EVENTS: usize = 256;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChromiumLaunchConfig {
    pub debug_port: u16,
    pub profile_dir: std::path::PathBuf,
    pub headed: bool,
}

pub fn has_graphical_display(target_os: &str) -> bool {
    matches!(target_os, "macos" | "windows")
        || std::env::var_os("DISPLAY").is_some_and(|v| !v.is_empty())
        || std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
}

pub fn default_headed_for_host() -> bool {
    if let Ok(raw) = std::env::var("COUNTER_ZTRIKE_HEADED") {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "true" => return true,
            "0" | "false" => return false,
            _ => {}
        }
    }
    has_graphical_display(std::env::consts::OS)
}

pub fn build_chromium_launch_args(cfg: &ChromiumLaunchConfig, target_os: &str) -> Vec<String> {
    let mut args = vec![
        format!("--remote-debugging-port={}", cfg.debug_port),
        format!("--user-data-dir={}", cfg.profile_dir.display()),
        "--window-size=1280,840".to_string(),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-background-networking".to_string(),
        "--disable-sync".to_string(),
        "--disable-blink-features=AutomationControlled".to_string(),
    ];
    if !cfg.headed {
        args.push("--headless=new".to_string());
        args.push("--disable-gpu".to_string());
    }
    if target_os.eq_ignore_ascii_case("linux") {
        args.push("--password-store=basic".to_string());
        args.push("--disable-dev-shm-usage".to_string());
    }
    args
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let t = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((t >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((t >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((t >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(t & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn validate_loopback_ws_url(ws_url: &str) -> Result<(SocketAddr, String), String> {
    let rest = ws_url
        .strip_prefix("ws://")
        .ok_or("CDP WebSocket URL must start with ws://")?;
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], rest[i..].to_string()),
        None => (rest, "/".to_string()),
    };
    let addrs: Vec<SocketAddr> = authority
        .to_socket_addrs()
        .map_err(|e| e.to_string())?
        .collect();
    let addr = addrs
        .into_iter()
        .find(|a| a.ip().is_loopback())
        .ok_or("non-loopback CDP host rejected")?;
    Ok((addr, path))
}

fn http_get_json(debug_addr: SocketAddr, path: &str) -> Result<Value, String> {
    if !debug_addr.ip().is_loopback() {
        return Err("non-loopback debug address rejected".into());
    }
    let mut stream =
        TcpStream::connect_timeout(&debug_addr, CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let req = format!("GET {path} HTTP/1.1\r\nHost: {debug_addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    let mut raw = Vec::new();
    let mut buf = [0u8; 4096];
    let hdr_end = loop {
        let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break raw
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .ok_or("malformed HTTP response")?;
        }
        raw.extend_from_slice(&buf[..n]);
        if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
        if raw.len() > 65_536 {
            return Err("HTTP header too large".into());
        }
    };
    let hdr = String::from_utf8_lossy(&raw[..hdr_end]);
    let content_len: Option<usize> = hdr.lines().find_map(|l| {
        let (k, v) = l.split_once(':')?;
        if k.trim().eq_ignore_ascii_case("content-length") {
            v.trim().parse().ok()
        } else {
            None
        }
    });
    let body_start = hdr_end + 4;
    if let Some(cl) = content_len {
        while raw.len() < body_start + cl {
            let n = stream.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
        }
        serde_json::from_slice(&raw[body_start..(body_start + cl).min(raw.len())])
            .map_err(|e| e.to_string())
    } else {
        stream.read_to_end(&mut raw).map_err(|e| e.to_string())?;
        serde_json::from_slice(&raw[body_start..]).map_err(|e| e.to_string())
    }
}

pub fn discover_page_target(
    port: u16,
    url_contains: Option<&str>,
) -> Result<(String, String, String), String> {
    let list = http_get_json(SocketAddr::from(([127, 0, 0, 1], port)), "/json/list")?;
    let arr = list.as_array().ok_or("/json/list not array")?;
    let pat = url_contains.map(str::trim).filter(|s| !s.is_empty());
    let target = arr
        .iter()
        .filter(|t| t.get("type").and_then(Value::as_str) == Some("page"))
        .find(|t| match pat {
            Some(p) => t
                .get("url")
                .and_then(Value::as_str)
                .is_some_and(|u| u.contains(p)),
            None => true,
        })
        .ok_or("no matching page target")?;
    Ok((
        target
            .get("webSocketDebuggerUrl")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        target
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        target
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
    ))
}

pub struct CdpClient {
    stream: TcpStream,
    next_id: u64,
    mask_state: u64,
    events: VecDeque<Value>,
}

impl CdpClient {
    pub fn connect(ws_url: &str) -> Result<Self, String> {
        let (addr, path) = validate_loopback_ws_url(ws_url)?;
        let mut stream =
            TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT).map_err(|e| e.to_string())?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(1);
        let mut seed = nanos ^ 0x9e37_79b9_7f4a_7c15;
        let mut nonce = [0u8; 16];
        for c in nonce.chunks_mut(8) {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            c.copy_from_slice(&seed.to_be_bytes());
        }
        let hs = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n", base64_encode(&nonce));
        stream.write_all(hs.as_bytes()).map_err(|e| e.to_string())?;
        let mut hdr = Vec::new();
        let mut b = [0u8; 1];
        while !hdr.ends_with(b"\r\n\r\n") && hdr.len() < 8192 {
            stream.read_exact(&mut b).map_err(|e| e.to_string())?;
            hdr.push(b[0]);
        }
        Ok(Self {
            stream,
            next_id: 1,
            mask_state: seed ^ 0xa076,
            events: VecDeque::new(),
        })
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let len = payload.len();
        let mut hdr = vec![0x80 | (opcode & 0x0F)];
        if len <= 125 {
            hdr.push(0x80 | len as u8);
        } else if len <= u16::MAX as usize {
            hdr.push(0x80 | 126);
            hdr.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            hdr.push(0x80 | 127);
            hdr.extend_from_slice(&(len as u64).to_be_bytes());
        }
        self.mask_state = self
            .mask_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1);
        let mask = (self.mask_state as u32).to_be_bytes();
        hdr.extend_from_slice(&mask);
        let masked: Vec<u8> = payload
            .iter()
            .enumerate()
            .map(|(i, x)| x ^ mask[i % 4])
            .collect();
        self.stream
            .write_all(&hdr)
            .and_then(|()| self.stream.write_all(&masked))
            .and_then(|()| self.stream.flush())
            .map_err(|e| e.to_string())
    }

    fn read_frame(&mut self) -> Result<(u8, Vec<u8>), String> {
        self.read_frame_with_timeout(None)
    }

    fn read_frame_with_timeout(
        &mut self,
        poll_head_timeout: Option<Duration>,
    ) -> Result<(u8, Vec<u8>), String> {
        let mut active: Option<u8> = None;
        let mut buf = Vec::new();
        let mut next_timeout = poll_head_timeout;
        loop {
            let mut h = [0u8; 2];
            if let Some(dur) = next_timeout.take() {
                let _ = self.stream.set_read_timeout(Some(dur));
            }
            let head_res = self.stream.read_exact(&mut h);
            if poll_head_timeout.is_some() {
                let _ = self.stream.set_read_timeout(Some(IO_TIMEOUT));
            }
            head_res.map_err(|e| e.to_string())?;
            let (fin, op, lc) = ((h[0] & 0x80) != 0, h[0] & 0x0F, h[1] & 0x7F);
            let plen = match lc {
                0..=125 => lc as usize,
                126 => {
                    let mut e = [0u8; 2];
                    self.stream.read_exact(&mut e).map_err(|x| x.to_string())?;
                    u16::from_be_bytes(e) as usize
                }
                _ => {
                    let mut e = [0u8; 8];
                    self.stream.read_exact(&mut e).map_err(|x| x.to_string())?;
                    u64::from_be_bytes(e) as usize
                }
            };
            if plen > MAX_WS_PAYLOAD {
                return Err("WS payload limit exceeded".into());
            }
            if (h[1] & 0x80) != 0 {
                let mut m = [0u8; 4];
                self.stream.read_exact(&mut m).map_err(|x| x.to_string())?;
            }
            let mut data = vec![0u8; plen];
            self.stream
                .read_exact(&mut data)
                .map_err(|e| e.to_string())?;
            match op {
                0x9 => self.write_frame(0xA, &data[..data.len().min(125)])?,
                0xA => {}
                0x8 => return Err("WS closed".into()),
                0x1 | 0x2 if fin => return Ok((op, data)),
                0x1 | 0x2 => {
                    active = Some(op);
                    buf = data;
                }
                0x0 => {
                    buf.extend_from_slice(&data);
                    if fin {
                        return Ok((active.ok_or("bad continuation")?, buf));
                    }
                }
                _ => return Err("bad opcode".into()),
            }
        }
    }

    pub fn send_command(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let bytes = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params }))
            .map_err(|e| e.to_string())?;
        self.write_frame(0x1, &bytes)?;
        loop {
            let (op, data) = self.read_frame()?;
            if op != 0x1 {
                continue;
            }
            let msg: Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
            if msg.get("id").and_then(Value::as_u64) != Some(id) {
                if msg.get("method").is_some() {
                    if self.events.len() >= MAX_EVENTS {
                        self.events.pop_front();
                    }
                    self.events.push_back(msg);
                }
                continue;
            }
            if let Some(err) = msg.get("error").filter(|v| !v.is_null()) {
                return Err(err.to_string());
            }
            return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    pub fn settle_and_collect_xhr(&mut self, quiet_ms: u64, max_wait_ms: u64) -> Vec<XhrSummary> {
        let mut all: Vec<Value> = self.events.drain(..).collect();
        let start = Instant::now();
        let mut last = Instant::now();
        while start.elapsed() < Duration::from_millis(max_wait_ms) {
            if let Ok((0x1, data)) = self.read_frame_with_timeout(Some(Duration::from_millis(50))) {
                if let Ok(msg) = serde_json::from_slice::<Value>(&data) {
                    if let Some(m) = msg.get("method").and_then(Value::as_str) {
                        if matches!(
                            m,
                            "DOM.documentUpdated"
                                | "DOM.childNodeInserted"
                                | "DOM.childNodeRemoved"
                                | "DOM.attributeModified"
                                | "Accessibility.nodesUpdated"
                        ) {
                            last = Instant::now();
                        }
                        all.push(msg);
                    }
                }
            } else if last.elapsed() >= Duration::from_millis(quiet_ms) {
                break;
            }
        }
        extract_xhr_from_events(self, all)
    }

    pub fn read_projection(&mut self, url: &str, title: &str) -> Result<PageProjection, String> {
        let _ = self.send_command("DOM.enable", json!({}));
        let _ = self.send_command("Accessibility.enable", json!({}));
        let _ = self.send_command("Network.enable", json!({ "maxTotalBufferSize": 1_048_576 }));
        let ftree = self.send_command("Page.getFrameTree", json!({})).ok();
        let ax = self.send_command("Accessibility.getFullAXTree", json!({}))?;
        let mut nodes = parse_ax(&ax, "");
        if let Some(children) = ftree
            .as_ref()
            .and_then(|t| t.get("frameTree"))
            .and_then(|ft| ft.get("childFrames"))
            .and_then(Value::as_array)
        {
            for (i, ch) in children.iter().take(4).enumerate() {
                if let Some(fid) = ch
                    .get("frame")
                    .and_then(|f| f.get("id"))
                    .and_then(Value::as_str)
                {
                    if let Ok(sub) =
                        self.send_command("Accessibility.getFullAXTree", json!({ "frameId": fid }))
                    {
                        nodes.extend(parse_ax(&sub, &format!("f{i}:")));
                    }
                }
            }
        }
        let mut dom_types = BTreeMap::new();
        for n in nodes
            .iter()
            .filter(|n| {
                n.backend_dom_node_id.is_some()
                    && matches!(n.role.as_str(), "textbox" | "searchbox" | "combobox")
            })
            .take(150)
        {
            if let Some(bid) = n.backend_dom_node_id {
                if let Ok(desc) =
                    self.send_command("DOM.describeNode", json!({ "backendNodeId": bid }))
                {
                    if let Some(attrs) = desc
                        .get("node")
                        .and_then(|x| x.get("attributes"))
                        .and_then(Value::as_array)
                    {
                        for [k, v] in attrs.as_chunks::<2>().0 {
                            if k.as_str().is_some_and(|s| s.eq_ignore_ascii_case("type")) {
                                if let Some(ty) = v.as_str() {
                                    dom_types.insert(bid, ty.to_string());
                                }
                            }
                        }
                    }
                }
            }
        }
        let has_content = nodes.iter().any(|n| {
            !n.ignored
                && matches!(
                    n.role.as_str(),
                    "heading"
                        | "statictext"
                        | "button"
                        | "link"
                        | "textbox"
                        | "searchbox"
                        | "combobox"
                        | "checkbox"
                        | "radio"
                        | "tab"
                        | "menuitem"
                        | "option"
                        | "switch"
                )
        });
        if !has_content {
            let (fb_nodes, fb_types) = crate::dom_fallback::fallback_dom_nodes(self);
            nodes.extend(fb_nodes);
            dom_types.extend(fb_types);
        }
        Ok(project_ax_tree(url, title, &nodes, &dom_types))
    }
}

fn parse_ax(ax: &Value, prefix: &str) -> Vec<AxNode> {
    ax.get("nodes")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .map(|raw| {
                    let props = raw.get("properties").and_then(Value::as_array);
                    let hp = |k: &str| {
                        props.is_some_and(|l| {
                            l.iter().any(|p| {
                                p.get("name").and_then(Value::as_str) == Some(k)
                                    && p.get("value")
                                        .and_then(|v| v.get("value"))
                                        .and_then(Value::as_bool)
                                        == Some(true)
                            })
                        })
                    };
                    AxNode {
                        node_id: format!(
                            "{prefix}{}",
                            raw.get("nodeId").and_then(Value::as_str).unwrap_or("")
                        ),
                        role: raw
                            .get("role")
                            .and_then(|r| r.get("value"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_ascii_lowercase(),
                        name: raw
                            .get("name")
                            .and_then(|n| n.get("value"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        value: raw
                            .get("value")
                            .and_then(|v| v.get("value"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        ignored: raw.get("ignored").and_then(Value::as_bool).unwrap_or(false),
                        protected: hp("protected") || hp("password"),
                        disabled: hp("disabled"),
                        backend_dom_node_id: raw.get("backendDOMNodeId").and_then(Value::as_i64),
                        modal: hp("modal"),
                        busy: hp("busy"),
                        child_ids: raw
                            .get("childIds")
                            .and_then(Value::as_array)
                            .map(|c| {
                                c.iter()
                                    .filter_map(Value::as_str)
                                    .map(|x| format!("{prefix}{x}"))
                                    .collect()
                            })
                            .unwrap_or_default(),
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launch_args_honor_headed_and_loopback_validation() {
        let headed = ChromiumLaunchConfig {
            debug_port: 9222,
            profile_dir: std::path::PathBuf::from("/tmp/cz-profile"),
            headed: true,
        };
        let args = build_chromium_launch_args(&headed, "macos");
        assert!(!args.iter().any(|a| a == "--headless=new"));
        assert!(args
            .iter()
            .any(|a| a == "--disable-blink-features=AutomationControlled"));
        let headless = ChromiumLaunchConfig {
            headed: false,
            ..headed
        };
        assert!(build_chromium_launch_args(&headless, "linux")
            .iter()
            .any(|a| a == "--headless=new"));
        assert!(validate_loopback_ws_url("ws://127.0.0.1:9222/devtools/page/1").is_ok());
        assert!(validate_loopback_ws_url("ws://8.8.8.8:9222/devtools/page/1").is_err());
    }
}
