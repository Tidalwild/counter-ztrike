//! Zero-dependency JSON-RPC 2.0 stdio MCP server for Counter Ztrike.

use crate::cdp::{discover_page_target, CdpClient};
use crate::delta::diff_projections;
use crate::projection::Control;
use crate::ranker::rank_controls_for_goal;
use crate::replay::is_irreversible_control_name;
use crate::source_fetch::fetch_public_html;
use serde_json::{json, Value};
use std::io::{self, BufRead, Write};

fn ok_rpc(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn err_rpc(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn text_result(payload: &Value, is_error: bool) -> Value {
    json!({
        "content": [{ "type": "text", "text": serde_json::to_string_pretty(payload).unwrap_or_default() }],
        "isError": is_error
    })
}

pub fn tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "cz_fetch",
                "description": "Source-first public HTML reader (zero Chromium). Returns structural projection and optional goal-ranked controls.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "url": { "type": "string" },
                        "goal": { "type": "string" }
                    },
                    "required": ["url"]
                }
            },
            {
                "name": "cz_read",
                "description": "Read structural AXTree + open Shadow-DOM projection from a loopback Chromium CDP target.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "debug_port": { "type": "integer" },
                        "url_contains": { "type": "string" },
                        "goal": { "type": "string" }
                    }
                }
            },
            {
                "name": "cz_rank",
                "description": "Zero-LLM fuzzy & synonym ranking over a supplied list of Control objects.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "goal": { "type": "string" },
                        "controls": { "type": "array" },
                        "limit": { "type": "integer" }
                    },
                    "required": ["goal", "controls"]
                }
            },
            {
                "name": "cz_act",
                "description": "Dispatch one CDP action (click, fill, press_key) with irreversible-control guard and compact delta + redacted XHR.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "debug_port": { "type": "integer" },
                        "url_contains": { "type": "string" },
                        "op": { "type": "string", "enum": ["click", "fill", "press_key"] },
                        "backend_id": { "type": "integer" },
                        "value": { "type": "string" },
                        "key": { "type": "string" },
                        "confirm_irreversible": { "type": "boolean" }
                    },
                    "required": ["op"]
                }
            }
        ]
    })
}

pub fn key_virtual_code(key: &str) -> i64 {
    match key {
        "Enter" => 13,
        "Escape" => 27,
        "Tab" => 9,
        "Backspace" => 8,
        "Space" | " " => 32,
        "ArrowLeft" => 37,
        "ArrowUp" => 38,
        "ArrowRight" => 39,
        "ArrowDown" => 40,
        other if other.len() == 1 => other.as_bytes()[0].to_ascii_uppercase() as i64,
        _ => 13,
    }
}

pub fn execute_cdp_action(
    port: u16,
    url_contains: Option<&str>,
    op: &str,
    backend_id: i64,
    value: Option<&str>,
    key: Option<&str>,
    confirm_irreversible: bool,
) -> Result<Value, String> {
    let (ws, url, title) = discover_page_target(port, url_contains)?;
    let mut cdp = CdpClient::connect(&ws)?;
    let before = cdp.read_projection(&url, &title)?;
    if let Some(ctrl) = before
        .controls
        .iter()
        .find(|c| c.backend_dom_node_id == backend_id)
    {
        if is_irreversible_control_name(&ctrl.name) && !confirm_irreversible {
            return Err(format!(
                "refused_irreversible_control: '{}' requires explicit confirm_irreversible=true",
                ctrl.name
            ));
        }
    }
    match op {
        "click" => call_backend_node(
            &mut cdp,
            backend_id,
            "function(){HTMLElement.prototype.click.call(this)}",
            vec![],
        )?,
        "fill" => {
            let val = value.unwrap_or_default();
            call_backend_node(
                &mut cdp,
                backend_id,
                "function(v){const p=this.tagName===\"TEXTAREA\"?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;Object.getOwnPropertyDescriptor(p,\"value\").set.call(this,v);this.dispatchEvent(new Event(\"input\",{bubbles:true}));this.dispatchEvent(new Event(\"change\",{bubbles:true}));}",
                vec![json!({ "value": val })],
            )?;
        }
        "press_key" => {
            let k = key.unwrap_or("Enter");
            if backend_id > 0 {
                let _ = cdp.send_command("DOM.focus", json!({ "backendNodeId": backend_id }));
            }
            let vk = key_virtual_code(k);
            for t in ["rawKeyDown", "keyUp"] {
                cdp.send_command(
                    "Input.dispatchKeyEvent",
                    json!({ "type": t, "key": k, "code": k, "windowsVirtualKeyCode": vk }),
                )?;
            }
        }
        other => return Err(format!("unknown op '{other}'")),
    }
    let xhrs = cdp.settle_and_collect_xhr(200, 1400);
    let loc = cdp
        .send_command(
            "Runtime.evaluate",
            json!({ "expression": "JSON.stringify({url:window.location.href,title:document.title})", "returnByValue": true }),
        )
        .ok();
    let parsed = loc
        .as_ref()
        .and_then(|v| v.get("result"))
        .and_then(|r| r.get("value"))
        .and_then(|s| s.as_str())
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let next_url = parsed
        .as_ref()
        .and_then(|v| v.get("url"))
        .and_then(Value::as_str)
        .unwrap_or(&url);
    let next_title = parsed
        .as_ref()
        .and_then(|v| v.get("title"))
        .and_then(Value::as_str)
        .unwrap_or(&title);
    let after = cdp.read_projection(next_url, next_title)?;
    let delta = diff_projections(&before, &after);
    Ok(json!({
        "compact_delta": delta.render_compact(&xhrs),
        "projection": after,
        "xhr_events": xhrs,
    }))
}

fn call_backend_node(
    cdp: &mut CdpClient,
    bid: i64,
    decl: &str,
    args: Vec<Value>,
) -> Result<(), String> {
    let res = cdp.send_command("DOM.resolveNode", json!({ "backendNodeId": bid }))?;
    let oid = res
        .get("object")
        .and_then(|o| o.get("objectId"))
        .and_then(Value::as_str)
        .ok_or("missing objectId")?
        .to_string();
    let call = cdp.send_command(
        "Runtime.callFunctionOn",
        json!({ "objectId": oid, "functionDeclaration": decl, "arguments": args, "returnByValue": true }),
    );
    let _ = cdp.send_command("Runtime.releaseObject", json!({ "objectId": oid }));
    call.map(|_| ())
}

pub fn handle_mcp_request(req: &Value, default_port: u16) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned();
    if id.is_none() || method == "notifications/initialized" {
        return None;
    }
    let id = id.unwrap_or(Value::Null);
    match method {
        "initialize" => Some(ok_rpc(
            id,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "counter-ztrike", "version": env!("CARGO_PKG_VERSION") }
            }),
        )),
        "tools/list" => Some(ok_rpc(id, tools_list())),
        "tools/call" => {
            let params = req.get("params").unwrap_or(&Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").unwrap_or(&Value::Null);
            let res = match name {
                "cz_fetch" => {
                    let url = args.get("url").and_then(Value::as_str).unwrap_or("");
                    let goal = args.get("goal").and_then(Value::as_str);
                    fetch_public_html(url).map(|proj| {
                        let ranked = goal.map(|g| rank_controls_for_goal(g, &proj.controls, 20));
                        json!({ "projection": proj, "ranked": ranked })
                    })
                }
                "cz_read" => {
                    let port = args
                        .get("debug_port")
                        .and_then(Value::as_u64)
                        .map(|p| p as u16)
                        .unwrap_or(default_port);
                    let uc = args.get("url_contains").and_then(Value::as_str);
                    let goal = args.get("goal").and_then(Value::as_str);
                    discover_page_target(port, uc).and_then(|(ws, url, title)| {
                        let mut cdp = CdpClient::connect(&ws)?;
                        let proj = cdp.read_projection(&url, &title)?;
                        let ranked = goal.map(|g| rank_controls_for_goal(g, &proj.controls, 35));
                        Ok(json!({ "projection": proj, "ranked": ranked }))
                    })
                }
                "cz_rank" => {
                    let goal = args.get("goal").and_then(Value::as_str).unwrap_or("");
                    let limit = args
                        .get("limit")
                        .and_then(Value::as_u64)
                        .map(|n| n as usize)
                        .unwrap_or(15);
                    serde_json::from_value::<Vec<Control>>(
                        args.get("controls").cloned().unwrap_or(json!([])),
                    )
                    .map_err(|e| format!("invalid controls: {e}"))
                    .map(|ctrls| json!({ "ranked": rank_controls_for_goal(goal, &ctrls, limit) }))
                }
                "cz_act" => {
                    let port = args
                        .get("debug_port")
                        .and_then(Value::as_u64)
                        .map(|p| p as u16)
                        .unwrap_or(default_port);
                    let uc = args.get("url_contains").and_then(Value::as_str);
                    let op = args.get("op").and_then(Value::as_str).unwrap_or("");
                    let bid = args.get("backend_id").and_then(Value::as_i64).unwrap_or(0);
                    let val = args.get("value").and_then(Value::as_str);
                    let key = args.get("key").and_then(Value::as_str);
                    let confirm = args
                        .get("confirm_irreversible")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    execute_cdp_action(port, uc, op, bid, val, key, confirm)
                }
                other => return Some(err_rpc(id, -32601, &format!("unknown tool '{other}'"))),
            };
            match res {
                Ok(val) => Some(ok_rpc(id, text_result(&val, false))),
                Err(e) => Some(ok_rpc(id, text_result(&json!({ "error": e }), true))),
            }
        }
        other => Some(err_rpc(id, -32601, &format!("method not found: {other}"))),
    }
}

pub fn run_stdio_mcp(default_port: u16) -> Result<(), String> {
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let line = line.map_err(|e| e.to_string())?;
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                let err = err_rpc(Value::Null, -32700, &format!("parse error: {e}"));
                writeln!(stdout, "{err}").map_err(|e| e.to_string())?;
                stdout.flush().map_err(|e| e.to_string())?;
                continue;
            }
        };
        if let Some(resp) = handle_mcp_request(&req, default_port) {
            writeln!(stdout, "{resp}").map_err(|e| e.to_string())?;
            stdout.flush().map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_initialize_list_rank_and_key_codes() {
        let init = handle_mcp_request(&json!({"jsonrpc":"2.0","id":1,"method":"initialize"}), 9222)
            .unwrap();
        assert_eq!(
            init.pointer("/result/serverInfo/name")
                .and_then(Value::as_str),
            Some("counter-ztrike")
        );

        let list = handle_mcp_request(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}), 9222)
            .unwrap();
        assert_eq!(
            list.pointer("/result/tools")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(4)
        );

        assert!(handle_mcp_request(
            &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            9222
        )
        .is_none());

        let ranked = handle_mcp_request(
            &json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {
                    "name": "cz_rank",
                    "arguments": {
                        "goal": "checkout bag",
                        "controls": [
                            {"id":"e0","role":"button","name":"About","value":"","disabled":false,"backend_dom_node_id":1},
                            {"id":"e1","role":"button","name":"Review Cart","value":"","disabled":false,"backend_dom_node_id":2}
                        ]
                    }
                }
            }),
            9222,
        )
        .unwrap();
        let txt = ranked
            .pointer("/result/content/0/text")
            .and_then(Value::as_str)
            .unwrap();
        assert!(txt.contains("Review Cart"));
        assert_eq!(key_virtual_code("Tab"), 9);
        assert_eq!(key_virtual_code("ArrowDown"), 40);
        assert_eq!(key_virtual_code("a"), 65);
    }
}
