//! Parameterized "Donk" Crystallized Reflexes with Strict Generality Validation.

use crate::projection::Control;
use crate::ranker::{expand_synonyms, tokenize_general};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DonkOp {
    Click,
    Fill,
    PressKey,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DonkStep {
    pub op: DonkOp,
    pub role: String,
    pub anchor_hint: String,
    #[serde(default)]
    pub value_template: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DonkTraceStep {
    pub op: DonkOp,
    pub role: String,
    pub anchor_label: String,
    pub value: Option<String>,
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DonkReflex {
    pub origin: String,
    pub intent_kind: String,
    pub steps: Vec<DonkStep>,
    #[serde(default)]
    pub hits: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundAction {
    Click { backend_id: i64, element_id: String },
    Fill { backend_id: i64, element_id: String, value: String },
    PressKey { backend_id: Option<i64>, key: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DonkError {
    LiteralValueForbidden(String),
    EmptyTrace,
    MissingParam(String),
    DriftDetected(String),
}

pub fn validate_general_reflex(reflex: &DonkReflex) -> Result<(), DonkError> {
    if reflex.steps.is_empty() {
        return Err(DonkError::EmptyTrace);
    }
    for s in &reflex.steps {
        if s.op == DonkOp::Fill {
            let tpl = s.value_template.as_deref().unwrap_or("");
            if !tpl.is_empty() && !(tpl.contains("{{") && tpl.contains("}}")) {
                return Err(DonkError::LiteralValueForbidden(tpl.to_string()));
            }
        }
    }
    Ok(())
}

pub fn crystallize_from_trace(
    origin: impl Into<String>,
    intent_kind: impl Into<String>,
    trace: &[DonkTraceStep],
    params: &BTreeMap<String, String>,
) -> Result<DonkReflex, DonkError> {
    if trace.is_empty() {
        return Err(DonkError::EmptyTrace);
    }
    let mut steps = Vec::with_capacity(trace.len());
    for t in trace {
        let mut tpl = None;
        if t.op == DonkOp::Fill {
            let raw_val = t.value.as_deref().unwrap_or("");
            let mut substituted = raw_val.to_string();
            for (k, v) in params {
                if !v.is_empty() && substituted.to_ascii_lowercase().contains(&v.to_ascii_lowercase()) {
                    substituted = format!("{{{{{k}}}}}");
                    break;
                }
            }
            if substituted == raw_val && !raw_val.is_empty() {
                return Err(DonkError::LiteralValueForbidden(raw_val.to_string()));
            }
            tpl = Some(substituted);
        }
        steps.push(DonkStep {
            op: t.op,
            role: t.role.clone(),
            anchor_hint: t.anchor_label.clone(),
            value_template: tpl,
            key: t.key.clone(),
        });
    }
    let reflex = DonkReflex {
        origin: origin.into(),
        intent_kind: intent_kind.into(),
        steps,
        hits: 0,
    };
    validate_general_reflex(&reflex)?;
    Ok(reflex)
}

pub fn bind_reflex_step(
    step: &DonkStep,
    live_controls: &[Control],
    params: &BTreeMap<String, String>,
) -> Result<BoundAction, DonkError> {
    if step.op == DonkOp::PressKey {
        let key = step.key.clone().unwrap_or_else(|| "Enter".to_string());
        let backend_id = (!step.anchor_hint.is_empty())
            .then(|| best_control_match(&step.role, &step.anchor_hint, live_controls).ok())
            .flatten()
            .map(|c| c.backend_dom_node_id);
        return Ok(BoundAction::PressKey { backend_id, key });
    }
    let target = best_control_match(&step.role, &step.anchor_hint, live_controls)?;
    match step.op {
        DonkOp::Click => Ok(BoundAction::Click {
            backend_id: target.backend_dom_node_id,
            element_id: target.id,
        }),
        DonkOp::Fill => {
            let tpl = step.value_template.as_deref().unwrap_or("");
            let mut val = tpl.to_string();
            for (k, v) in params {
                val = val.replace(&format!("{{{{{k}}}}}"), v);
            }
            if val.contains("{{") && val.contains("}}") {
                return Err(DonkError::MissingParam(val));
            }
            Ok(BoundAction::Fill {
                backend_id: target.backend_dom_node_id,
                element_id: target.id,
                value: val,
            })
        }
        DonkOp::PressKey => unreachable!(),
    }
}

fn best_control_match(
    expected_role: &str,
    anchor_hint: &str,
    controls: &[Control],
) -> Result<Control, DonkError> {
    let hint_toks = expand_synonyms(&tokenize_general(anchor_hint));
    let mut best: Option<(i32, &Control)> = None;
    for c in controls {
        if c.disabled || (!expected_role.is_empty() && c.role != expected_role) {
            continue;
        }
        let mut score = 5;
        if !anchor_hint.is_empty() && c.name.eq_ignore_ascii_case(anchor_hint) {
            score += 50;
        } else {
            let ctrl_toks = tokenize_general(&c.name);
            for ht in &hint_toks {
                if ctrl_toks.contains(ht) {
                    score += 12;
                }
            }
        }
        if best.is_none_or(|(bs, _)| score > bs) {
            best = Some((score, c));
        }
    }
    match best {
        Some((score, ctrl)) if score >= 5 => Ok(ctrl.clone()),
        _ => Err(DonkError::DriftDetected(format!("{expected_role}:{anchor_hint}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::{project_ax_tree, AxNode};
    use crate::ranker::rank_controls_for_goal;

    #[test]
    fn standalone_ranker_and_donk_generalization_hold() {
        let mut ctrls: Vec<Control> = (0..250)
            .map(|i| Control {
                id: format!("e{i}"),
                role: "button".into(),
                name: format!("Item {i}"),
                value: String::new(),
                disabled: false,
                backend_dom_node_id: 100 + i as i64,
            })
            .collect();
        ctrls[201].name = "Coca-Cola (L) - Add to cart".into();
        let top = rank_controls_for_goal("find large Coke", &ctrls, 3);
        assert_eq!(top[0].control.id, "e201");

        let mut p = BTreeMap::new();
        p.insert("query".into(), "Rust".into());
        let trace = vec![DonkTraceStep {
            op: DonkOp::Fill,
            role: "searchbox".into(),
            anchor_label: "Search".into(),
            value: Some("Rust".into()),
            key: None,
        }];
        let r = crystallize_from_trace("https://en.wikipedia.org", "search", &trace, &p).unwrap();
        assert_eq!(r.steps[0].value_template.as_deref(), Some("{{query}}"));

        let nodes = vec![AxNode {
            node_id: "1".into(), role: "dialog".into(), name: "Alert".into(), value: "".into(),
            ignored: false, protected: false, disabled: false, backend_dom_node_id: Some(1),
            modal: true, busy: false, child_ids: vec!["2".into()],
        }, AxNode {
            node_id: "2".into(), role: "button".into(), name: "Continue".into(), value: "".into(),
            ignored: false, protected: false, disabled: false, backend_dom_node_id: Some(2),
            modal: false, busy: false, child_ids: vec![],
        }];
        let proj = project_ax_tree("https://shop.test", "Shop", &nodes, &BTreeMap::new());
        assert_eq!(proj.active_modal_title.as_deref(), Some("Alert"));
    }
}
