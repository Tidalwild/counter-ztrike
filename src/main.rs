//! Standalone CLI for Counter Ztrike (`read`, `act`, `rank`).

use counter_ztrike::cdp::{discover_page_target, CdpClient};
use counter_ztrike::delta::diff_projections;
use counter_ztrike::ranker::rank_controls_for_goal;
use serde_json::json;

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn call_backend(
    cdp: &mut CdpClient,
    bid: i64,
    decl: &str,
    args: Vec<serde_json::Value>,
) -> Result<(), String> {
    let res = cdp.send_command("DOM.resolveNode", json!({ "backendNodeId": bid }))?;
    let oid = res
        .get("object")
        .and_then(|o| o.get("objectId"))
        .and_then(|s| s.as_str())
        .ok_or("missing objectId")?
        .to_string();
    let call = cdp.send_command("Runtime.callFunctionOn", json!({ "objectId": oid, "functionDeclaration": decl, "arguments": args, "returnByValue": true }));
    let _ = cdp.send_command("Runtime.releaseObject", json!({ "objectId": oid }));
    call.map(|_| ())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("help");
    let port: u16 = arg_val(&args, "--debug-port")
        .and_then(|s| s.parse().ok())
        .unwrap_or(9222);
    let url_contains = arg_val(&args, "--url-contains");

    match cmd {
        "read" => {
            let (ws, url, title) = discover_page_target(port, url_contains.as_deref())?;
            let mut cdp = CdpClient::connect(&ws)?;
            let proj = cdp.read_projection(&url, &title)?;
            let goal = arg_val(&args, "--goal");
            let ranked = goal
                .as_deref()
                .map(|g| rank_controls_for_goal(g, &proj.controls, 35));
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({ "projection": proj, "ranked": ranked }))
                    .map_err(|e| e.to_string())?
            );
        }
        "act" => {
            let op = arg_val(&args, "--op").ok_or("--op required")?;
            let bid: i64 = arg_val(&args, "--backend-id")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let (ws, url, title) = discover_page_target(port, url_contains.as_deref())?;
            let mut cdp = CdpClient::connect(&ws)?;
            let before = cdp.read_projection(&url, &title)?;
            match op.as_str() {
                "click" => call_backend(
                    &mut cdp,
                    bid,
                    "function(){HTMLElement.prototype.click.call(this)}",
                    vec![],
                )?,
                "fill" => {
                    let val = arg_val(&args, "--value").unwrap_or_default();
                    call_backend(&mut cdp, bid, "function(v){const p=this.tagName===\"TEXTAREA\"?HTMLTextAreaElement.prototype:HTMLInputElement.prototype;Object.getOwnPropertyDescriptor(p,\"value\").set.call(this,v);this.dispatchEvent(new Event(\"input\",{bubbles:true}));this.dispatchEvent(new Event(\"change\",{bubbles:true}));}", vec![json!({ "value": val })])?;
                }
                "press_key" => {
                    let key = arg_val(&args, "--key").unwrap_or_else(|| "Enter".into());
                    if bid > 0 {
                        let _ = cdp.send_command("DOM.focus", json!({ "backendNodeId": bid }));
                    }
                    let vk = if key == "Enter" {
                        13
                    } else if key == "Escape" {
                        27
                    } else {
                        32
                    };
                    for t in ["rawKeyDown", "keyUp"] {
                        cdp.send_command("Input.dispatchKeyEvent", json!({ "type": t, "key": key, "code": key, "windowsVirtualKeyCode": vk }))?;
                    }
                }
                other => return Err(format!("unknown op {other}")),
            }
            let xhrs = cdp.settle_and_collect_xhr(200, 1400);
            let loc = cdp.send_command("Runtime.evaluate", json!({ "expression": "JSON.stringify({url:window.location.href,title:document.title})", "returnByValue": true })).ok();
            let parsed = loc
                .as_ref()
                .and_then(|v| v.get("result"))
                .and_then(|r| r.get("value"))
                .and_then(|s| s.as_str())
                .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
            let next_url = parsed
                .as_ref()
                .and_then(|v| v.get("url"))
                .and_then(|s| s.as_str())
                .unwrap_or(&url);
            let next_title = parsed
                .as_ref()
                .and_then(|v| v.get("title"))
                .and_then(|s| s.as_str())
                .unwrap_or(&title);
            let after = cdp.read_projection(next_url, next_title)?;
            let delta = diff_projections(&before, &after);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "compact_delta": delta.render_compact(&xhrs),
                    "projection": after,
                    "xhr_events": xhrs,
                }))
                .map_err(|e| e.to_string())?
            );
        }
        _ => eprintln!("Usage: counter-ztrike <read|act> --debug-port 9222 [...]"),
    }
    Ok(())
}
