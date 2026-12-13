//! Read-only DOM & open-Shadow-DOM fallback when `Accessibility.getFullAXTree` is empty or masked.

use crate::cdp::CdpClient;
use crate::projection::AxNode;
use serde_json::{json, Value};
use std::collections::BTreeMap;

const DOM_FALLBACK_EXPR: &str = r#"((wantEls)=>{
  const SKIP={SCRIPT:1,STYLE:1,NOSCRIPT:1,TEMPLATE:1,SVG:1};
  const IR={button:1,link:1,textbox:1,searchbox:1,combobox:1,checkbox:1,radio:1,tab:1,menuitem:1,option:1,switch:1};
  const vis=(el)=>{if(!el||el.nodeType!==1||SKIP[el.tagName])return false;const s=getComputedStyle(el);return s.display!=="none"&&s.visibility!=="hidden";};
  const roleOf=(el)=>{
    const r=(el.getAttribute("role")||"").trim().toLowerCase();
    if(IR[r])return r;
    const t=el.tagName;
    if(t==="A"&&el.hasAttribute("href"))return "link";
    if(t==="BUTTON")return "button";
    if(t==="SELECT")return "combobox";
    if(t==="TEXTAREA")return "textbox";
    if(t==="INPUT"){
      const ty=(el.type||"text").toLowerCase();
      if(ty==="checkbox")return "checkbox";
      if(ty==="radio")return "radio";
      if(ty==="button"||ty==="submit"||ty==="reset")return "button";
      if(ty==="search")return "searchbox";
      return "textbox";
    }
    return "";
  };
  const headings=[],texts=[],controls=[],els=[];
  let seen=0,tbytes=0;
  const walk=(root)=>{
    const st=[root];
    while(st.length&&seen<2500){
      const n=st.pop();
      if(!n)continue;
      if(n.nodeType===3){
        if(tbytes<8000){const v=(n.nodeValue||"").trim();if(v){texts.push(v);tbytes+=v.length+1;}}
        continue;
      }
      if(!vis(n))continue;
      seen++;
      if(n.shadowRoot){const ch=Array.from(n.shadowRoot.childNodes);for(let i=ch.length-1;i>=0;i--)st.push(ch[i]);}
      const r=roleOf(n),tag=n.tagName;
      if(controls.length<40&&r){
        const ty=tag==="INPUT"?(n.type||"text").toLowerCase():"";
        if(ty!=="hidden"){
          const rect=n.getBoundingClientRect();
          if(rect.width>0&&rect.height>0){
            if(wantEls){els.push(n);}else{
              const prot=ty==="password"||ty==="file";
              const name=(n.getAttribute("aria-label")||n.placeholder||n.innerText||n.alt||n.title||"").trim().slice(0,200);
              const val=(!prot&&(tag==="INPUT"||tag==="TEXTAREA"||tag==="SELECT"))?String(n.value||"").slice(0,200):"";
              controls.push({role:r,name,value:val,disabled:!!n.disabled,input_type:ty,protected:prot});
            }
          }
        }
      }
      if(!wantEls&&headings.length<40&&(/^H[1-6]$/.test(tag)||(n.getAttribute("role")||"").toLowerCase()==="heading")){
        const ht=(n.innerText||"").trim().slice(0,200);if(ht)headings.push(ht);
      }
      const ch=Array.from(n.childNodes);for(let i=ch.length-1;i>=0;i--)st.push(ch[i]);
    }
  };
  if(document.body)walk(document.body);
  return wantEls?els:{headings,texts,controls};
})"#;

pub fn fallback_dom_nodes(cdp: &mut CdpClient) -> (Vec<AxNode>, BTreeMap<i64, String>) {
    let Ok(snap) = cdp.send_command(
        "Runtime.evaluate",
        json!({
            "expression": format!("{DOM_FALLBACK_EXPR}(false)"),
            "returnByValue": true,
        }),
    ) else {
        return (Vec::new(), BTreeMap::new());
    };
    let Some(data) = snap.pointer("/result/value").filter(|v| v.is_object()) else {
        return (Vec::new(), BTreeMap::new());
    };
    let ctrl_len = data
        .get("controls")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    let backend_ids = if ctrl_len > 0 {
        resolve_control_backend_ids(cdp, ctrl_len)
    } else {
        Vec::new()
    };
    build_dom_fallback_nodes(data, &backend_ids)
}

fn resolve_control_backend_ids(cdp: &mut CdpClient, expected: usize) -> Vec<Option<i64>> {
    let mut ids = vec![None; expected];
    let Ok(arr_res) = cdp.send_command(
        "Runtime.evaluate",
        json!({
            "expression": format!("{DOM_FALLBACK_EXPR}(true)"),
            "returnByValue": false,
        }),
    ) else {
        return ids;
    };
    let Some(arr_oid) = arr_res
        .pointer("/result/objectId")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return ids;
    };
    if let Ok(props) = cdp.send_command(
        "Runtime.getProperties",
        json!({ "objectId": arr_oid, "ownProperties": true }),
    ) {
        if let Some(list) = props.get("result").and_then(Value::as_array) {
            for prop in list {
                let Some(idx) = prop
                    .get("name")
                    .and_then(Value::as_str)
                    .and_then(|s| s.parse::<usize>().ok())
                else {
                    continue;
                };
                if idx >= ids.len() {
                    continue;
                }
                if let Some(el_oid) = prop.pointer("/value/objectId").and_then(Value::as_str) {
                    if let Ok(desc) =
                        cdp.send_command("DOM.describeNode", json!({ "objectId": el_oid }))
                    {
                        ids[idx] = desc.pointer("/node/backendNodeId").and_then(Value::as_i64);
                    }
                    let _ =
                        cdp.send_command("Runtime.releaseObject", json!({ "objectId": el_oid }));
                }
            }
        }
    }
    let _ = cdp.send_command("Runtime.releaseObject", json!({ "objectId": arr_oid }));
    ids
}

pub fn build_dom_fallback_nodes(
    data: &Value,
    backend_ids: &[Option<i64>],
) -> (Vec<AxNode>, BTreeMap<i64, String>) {
    let mut nodes = Vec::new();
    let mut dom_types = BTreeMap::new();
    for (i, h) in data
        .get("headings")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        if let Some(name) = h.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            nodes.push(ax_leaf(
                format!("domfb:h{i}"),
                "heading",
                name,
                "",
                false,
                false,
                None,
            ));
        }
    }
    for (i, t) in data
        .get("texts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        if let Some(name) = t.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            nodes.push(ax_leaf(
                format!("domfb:t{i}"),
                "StaticText",
                name,
                "",
                false,
                false,
                None,
            ));
        }
    }
    for (i, c) in data
        .get("controls")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let role = c.get("role").and_then(Value::as_str).unwrap_or("button");
        let name = c.get("name").and_then(Value::as_str).unwrap_or("");
        let prot = c.get("protected").and_then(Value::as_bool).unwrap_or(false);
        let value = if prot {
            ""
        } else {
            c.get("value").and_then(Value::as_str).unwrap_or("")
        };
        let disabled = c.get("disabled").and_then(Value::as_bool).unwrap_or(false);
        let bid = backend_ids
            .get(i)
            .copied()
            .flatten()
            .or(Some(-(i as i64 + 1)));
        if let (Some(id), Some(ty)) = (
            bid,
            c.get("input_type")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty()),
        ) {
            dom_types.insert(id, ty.to_string());
        }
        nodes.push(ax_leaf(
            format!("domfb:c{i}"),
            role,
            name,
            value,
            prot,
            disabled,
            bid,
        ));
    }
    (nodes, dom_types)
}

fn ax_leaf(
    node_id: String,
    role: &str,
    name: &str,
    value: &str,
    protected: bool,
    disabled: bool,
    bid: Option<i64>,
) -> AxNode {
    AxNode {
        node_id,
        role: role.to_string(),
        name: name.to_string(),
        value: value.to_string(),
        ignored: false,
        protected,
        disabled,
        backend_dom_node_id: bid,
        modal: false,
        busy: false,
        child_ids: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::project_ax_tree;

    #[test]
    fn dom_fallback_projects_shadow_controls_and_scrubs_password() {
        let data = json!({
            "headings": ["Welcome Shadow Store"],
            "texts": ["Catalog ready"],
            "controls": [
                {"role": "button", "name": "Continue", "value": "", "disabled": false, "input_type": "", "protected": false},
                {"role": "textbox", "name": "Password", "value": "should-never-surface", "disabled": false, "input_type": "password", "protected": true}
            ]
        });
        let (nodes, dom_types) = build_dom_fallback_nodes(&data, &[Some(42), Some(99)]);
        assert_eq!(dom_types.get(&99).map(String::as_str), Some("password"));
        let proj = project_ax_tree(
            "https://shadow.example.test",
            "Shadow Store",
            &nodes,
            &dom_types,
        );
        assert_eq!(proj.headings, vec!["Welcome Shadow Store"]);
        assert_eq!(proj.controls.len(), 1);
        assert_eq!(proj.controls[0].name, "Continue");
        assert_eq!(proj.wall_detected.as_deref(), Some("auth_or_otp"));
    }
}
