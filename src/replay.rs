//! Strict Counter Ztrike Replay Verification & Lost-Ack Uncertainty Lock.

use crate::donk::{bind_reflex_step, BoundAction, DonkError, DonkOp, DonkStep};
use crate::projection::{Control, PageProjection};
use std::collections::BTreeMap;

/// Tracks lost acknowledgement state after a dispatched browser effect.
/// While latched, fallback JS clicks and blind Donk replays are refused until reconciled.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct UncertainActionLock {
    latched_reason: Option<String>,
}

impl UncertainActionLock {
    pub fn latch(&mut self, reason: impl Into<String>) {
        self.latched_reason = Some(reason.into());
    }

    pub fn reconcile(&mut self) {
        self.latched_reason = None;
    }

    pub fn reason(&self) -> Option<&str> {
        self.latched_reason.as_deref()
    }

    pub fn ensure_clear(&self) -> Result<(), DonkError> {
        if let Some(reason) = &self.latched_reason {
            return Err(DonkError::UncertainLockActive(reason.clone()));
        }
        Ok(())
    }
}

pub fn is_irreversible_control_name(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    [
        "place order",
        "complete order",
        "confirm order",
        "submit order",
        "pay now",
        "confirm payment",
        "request ride",
        "request uber",
        "confirm ride",
        "book ride",
        "delete account",
    ]
    .iter()
    .any(|kw| low.contains(kw))
}

/// Validates lock state, origin, absence of blocking walls, uniqueness/semantics of target
/// control, and irreversible-label guard before replaying a stored Donk step.
pub fn bind_reflex_step_strict(
    lock: &UncertainActionLock,
    expected_origin: &str,
    proj: &PageProjection,
    step: &DonkStep,
    params: &BTreeMap<String, String>,
) -> Result<(BoundAction, Option<Control>), DonkError> {
    lock.ensure_clear()?;
    if !expected_origin.is_empty() && proj.origin != expected_origin {
        return Err(DonkError::OriginMismatch {
            expected: expected_origin.to_string(),
            actual: proj.origin.clone(),
        });
    }
    if let Some(wall) = proj.wall_detected.as_deref() {
        return Err(DonkError::PreconditionFailed(format!("wall:{wall}")));
    }
    let act = bind_reflex_step(step, &proj.controls, params)?;
    let bound_ctrl = match &act {
        BoundAction::Click { element_id, .. } | BoundAction::Fill { element_id, .. } => {
            proj.controls.iter().find(|c| c.id == *element_id).cloned()
        }
        BoundAction::PressKey {
            backend_id: Some(bid),
            ..
        } => proj
            .controls
            .iter()
            .find(|c| c.backend_dom_node_id == *bid)
            .cloned(),
        BoundAction::PressKey {
            backend_id: None, ..
        } => None,
    };
    if let Some(ref c) = bound_ctrl {
        if is_irreversible_control_name(&c.name) {
            return Err(DonkError::PreconditionFailed(format!(
                "irreversible_control:{}",
                c.name
            )));
        }
    }
    Ok((act, bound_ctrl))
}

/// Re-observes the page projection after executing a Donk replay step and confirms the
/// intended change actually materialized on the DOM/projection.
pub fn verify_reflex_step_effect(
    step: &DonkStep,
    act: &BoundAction,
    before: &PageProjection,
    after: &PageProjection,
    delta: &str,
) -> Result<(), DonkError> {
    if let Some(wall) = after.wall_detected.as_deref() {
        return Err(DonkError::PreconditionFailed(format!(
            "wall_after_step:{wall}"
        )));
    }
    let visible_change = after.url != before.url
        || after.controls != before.controls
        || after.text != before.text
        || after.active_modal_title != before.active_modal_title
        || (!delta.trim().is_empty() && !delta.contains("NO_VISIBLE_CHANGE"));

    match (&step.op, act) {
        (
            DonkOp::Fill,
            BoundAction::Fill {
                element_id, value, ..
            },
        ) => {
            let value_observed = after.controls.iter().any(|c| {
                c.id == *element_id
                    && (!value.is_empty() && (c.value == *value || !c.value.trim().is_empty()))
            });
            if !value_observed && !visible_change {
                return Err(DonkError::PostEffectUnverified(format!(
                    "fill_not_reflected:{element_id}"
                )));
            }
        }
        (DonkOp::Click, _) | (DonkOp::PressKey, _) if !visible_change => {
            return Err(DonkError::PostEffectUnverified(
                "click_or_key_produced_no_observable_change".into(),
            ));
        }
        _ => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_proj(origin: &str, controls: Vec<Control>) -> PageProjection {
        PageProjection {
            url: format!("{origin}/app"),
            origin: origin.into(),
            title: "Shop".into(),
            headings: vec!["Shop".into()],
            text: "Ready".into(),
            truncated: false,
            active_modal_title: None,
            wall_detected: None,
            controls,
            context_hash: "h".into(),
        }
    }

    #[test]
    fn strict_replay_blocks_origin_mismatch_ambiguous_controls_and_lost_ack_lock() {
        let step = DonkStep {
            op: DonkOp::Click,
            role: "button".into(),
            anchor_hint: "Checkout".into(),
            value_template: None,
            key: None,
        };
        let proj = mk_proj(
            "https://shop.test",
            vec![Control {
                id: "e0".into(),
                role: "button".into(),
                name: "Checkout".into(),
                value: String::new(),
                disabled: false,
                backend_dom_node_id: 10,
            }],
        );
        let mut lock = UncertainActionLock::default();
        assert!(matches!(
            bind_reflex_step_strict(&lock, "https://other.test", &proj, &step, &BTreeMap::new()),
            Err(DonkError::OriginMismatch { .. })
        ));

        let ambiguous = mk_proj(
            "https://shop.test",
            vec![
                Control {
                    id: "e0".into(),
                    role: "button".into(),
                    name: "Checkout".into(),
                    value: String::new(),
                    disabled: false,
                    backend_dom_node_id: 10,
                },
                Control {
                    id: "e1".into(),
                    role: "button".into(),
                    name: "Checkout".into(),
                    value: String::new(),
                    disabled: false,
                    backend_dom_node_id: 11,
                },
            ],
        );
        assert!(matches!(
            bind_reflex_step_strict(
                &lock,
                "https://shop.test",
                &ambiguous,
                &step,
                &BTreeMap::new()
            ),
            Err(DonkError::AmbiguousControl(_))
        ));

        let (act, _) =
            bind_reflex_step_strict(&lock, "https://shop.test", &proj, &step, &BTreeMap::new())
                .unwrap();
        assert!(matches!(
            verify_reflex_step_effect(&step, &act, &proj, &proj, "NO_VISIBLE_CHANGE"),
            Err(DonkError::PostEffectUnverified(_))
        ));

        lock.latch("lost_ack_after_mouse_released");
        assert!(matches!(
            bind_reflex_step_strict(&lock, "https://shop.test", &proj, &step, &BTreeMap::new()),
            Err(DonkError::UncertainLockActive(_))
        ));
        lock.reconcile();
        assert!(bind_reflex_step_strict(
            &lock,
            "https://shop.test",
            &proj,
            &step,
            &BTreeMap::new()
        )
        .is_ok());
    }
}
