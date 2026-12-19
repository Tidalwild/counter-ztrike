//! Standalone CLI for Counter Ztrike (`read`, `rank`, `fetch`, `act`, `crystallize`, `replay`, `mcp`).

use counter_ztrike::cdp::{discover_page_target, CdpClient};
use counter_ztrike::donk::{crystallize_from_trace, BoundAction, DonkReflex, DonkTraceStep};
use counter_ztrike::mcp::{execute_cdp_action, run_stdio_mcp};
use counter_ztrike::projection::Control;
use counter_ztrike::ranker::rank_controls_for_goal;
use counter_ztrike::replay::{
    bind_reflex_step_strict, verify_reflex_step_effect, UncertainActionLock,
};
use counter_ztrike::source_fetch::fetch_public_html;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

fn has_flag(args: &[String], flag: &str) -> bool {
    args.iter().any(|a| a == flag)
}

fn print_json(v: &Value) -> Result<(), String> {
    println!(
        "{}",
        serde_json::to_string_pretty(v).map_err(|e| e.to_string())?
    );
    Ok(())
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("help");
    let port: u16 = arg_val(&args, "--debug-port")
        .and_then(|s| s.parse().ok())
        .unwrap_or(9222);
    let url_contains = arg_val(&args, "--url-contains");

    match cmd {
        "fetch" => {
            let url = arg_val(&args, "--url").ok_or("--url required")?;
            let proj = fetch_public_html(&url)?;
            let goal = arg_val(&args, "--goal");
            let ranked = goal
                .as_deref()
                .map(|g| rank_controls_for_goal(g, &proj.controls, 20));
            print_json(&json!({ "projection": proj, "ranked": ranked }))?;
        }
        "read" => {
            let (ws, url, title) = discover_page_target(port, url_contains.as_deref())?;
            let mut cdp = CdpClient::connect(&ws)?;
            let proj = cdp.read_projection(&url, &title)?;
            let goal = arg_val(&args, "--goal");
            let ranked = goal
                .as_deref()
                .map(|g| rank_controls_for_goal(g, &proj.controls, 35));
            print_json(&json!({ "projection": proj, "ranked": ranked }))?;
        }
        "rank" => {
            let goal = arg_val(&args, "--goal").ok_or("--goal required")?;
            let limit: usize = arg_val(&args, "--limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(15);
            let controls: Vec<Control> = if let Some(path) = arg_val(&args, "--controls-file") {
                let raw = fs::read_to_string(&path).map_err(|e| e.to_string())?;
                serde_json::from_str(&raw).map_err(|e| e.to_string())?
            } else {
                let (ws, url, title) = discover_page_target(port, url_contains.as_deref())?;
                let mut cdp = CdpClient::connect(&ws)?;
                cdp.read_projection(&url, &title)?.controls
            };
            let ranked = rank_controls_for_goal(&goal, &controls, limit);
            print_json(&json!({ "ranked": ranked }))?;
        }
        "act" => {
            let op = arg_val(&args, "--op").ok_or("--op required")?;
            let bid: i64 = arg_val(&args, "--backend-id")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let value = arg_val(&args, "--value");
            let key = arg_val(&args, "--key");
            let confirm = has_flag(&args, "--confirm-irreversible");
            let out = execute_cdp_action(
                port,
                url_contains.as_deref(),
                &op,
                bid,
                value.as_deref(),
                key.as_deref(),
                confirm,
            )?;
            print_json(&out)?;
        }
        "crystallize" => {
            let trace_path = arg_val(&args, "--trace-file").ok_or("--trace-file required")?;
            let origin = arg_val(&args, "--origin").ok_or("--origin required")?;
            let intent = arg_val(&args, "--intent").unwrap_or_else(|| "task".into());
            let params_json = arg_val(&args, "--params-json").unwrap_or_else(|| "{}".into());
            let trace: Vec<DonkTraceStep> =
                serde_json::from_str(&fs::read_to_string(&trace_path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let params: BTreeMap<String, String> =
                serde_json::from_str(&params_json).map_err(|e| e.to_string())?;
            let reflex = crystallize_from_trace(origin, intent, &trace, &params)
                .map_err(|e| format!("crystallize failed: {e:?}"))?;
            print_json(&serde_json::to_value(&reflex).map_err(|e| e.to_string())?)?;
        }
        "replay" => {
            let reflex_path = arg_val(&args, "--reflex-file").ok_or("--reflex-file required")?;
            let params_json = arg_val(&args, "--params-json").unwrap_or_else(|| "{}".into());
            let confirm = has_flag(&args, "--confirm-irreversible");
            let reflex: DonkReflex =
                serde_json::from_str(&fs::read_to_string(&reflex_path).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            let params: BTreeMap<String, String> =
                serde_json::from_str(&params_json).map_err(|e| e.to_string())?;
            let lock = UncertainActionLock::default();
            let mut receipts = Vec::new();
            for step in &reflex.steps {
                let (ws, url, title) = discover_page_target(port, url_contains.as_deref())?;
                let mut cdp = CdpClient::connect(&ws)?;
                let before = cdp.read_projection(&url, &title)?;
                let (bound, _) =
                    bind_reflex_step_strict(&lock, &reflex.origin, &before, step, &params)
                        .map_err(|e| format!("replay precondition refused: {e:?}"))?;
                let (op, bid, val, key) = match &bound {
                    BoundAction::Click { backend_id, .. } => ("click", *backend_id, None, None),
                    BoundAction::Fill {
                        backend_id, value, ..
                    } => ("fill", *backend_id, Some(value.as_str()), None),
                    BoundAction::PressKey { backend_id, key } => (
                        "press_key",
                        backend_id.unwrap_or(0),
                        None,
                        Some(key.as_str()),
                    ),
                };
                let res =
                    execute_cdp_action(port, url_contains.as_deref(), op, bid, val, key, confirm)?;
                let after =
                    serde_json::from_value(res["projection"].clone()).map_err(|e| e.to_string())?;
                let delta = res["compact_delta"].as_str().unwrap_or("");
                verify_reflex_step_effect(step, &bound, &before, &after, delta)
                    .map_err(|e| format!("replay verification failed: {e:?}"))?;
                receipts.push(json!({ "op": op, "delta": delta, "url": after.url }));
            }
            print_json(&json!({ "ok": true, "intent": reflex.intent_kind, "steps": receipts }))?;
        }
        "mcp" => run_stdio_mcp(port)?,
        _ => {
            println!(
                "Usage: counter-ztrike <fetch|read|rank|act|crystallize|replay|mcp> [options]\n\
                 \nCommands:\n\
                 \tfetch       --url <https://...> [--goal <text>]\n\
                 \tread        --debug-port 9222 [--url-contains <s>] [--goal <text>]\n\
                 \trank        --goal <text> [--controls-file <json> | --debug-port 9222]\n\
                 \tact         --debug-port 9222 --op <click|fill|press_key> [--backend-id N] [--value V] [--key K] [--confirm-irreversible]\n\
                 \tcrystallize --trace-file <json> --origin <origin> --intent <name> [--params-json '{{}}']\n\
                 \treplay      --debug-port 9222 --reflex-file <json> [--params-json '{{}}'] [--confirm-irreversible]\n\
                 \tmcp         [--debug-port 9222]   (stdio JSON-RPC 2.0 MCP server)"
            );
        }
    }
    Ok(())
}
