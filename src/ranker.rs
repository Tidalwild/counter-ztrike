//! Zero-LLM Fuzzy & Synonym Control Ranker.

use crate::projection::Control;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "at", "by", "for", "from", "in", "into", "is", "it", "me", "my", "of", "on",
    "or", "please", "the", "this", "to", "with", "its", "page", "site", "open",
];

const SYNONYM_GROUPS: &[&[&str]] = &[
    &[
        "checkout", "payment", "pay", "cart", "bag", "basket", "order", "review",
    ],
    &["search", "find", "query", "lookup", "filter"],
    &["drink", "beverage", "cola", "coke", "soda"],
    &["login", "signin", "account", "auth", "profile"],
    &[
        "submit", "continue", "next", "confirm", "apply", "go", "save",
    ],
    &["close", "dismiss", "accept", "ok", "agree", "allow"],
    &[
        "address", "location", "deliver", "delivery", "street", "office",
    ],
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RankedControl {
    pub control: Control,
    pub score: i32,
}

pub fn tokenize_general(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| t.len() >= 2 && !STOPWORDS.contains(&t.as_str()))
        .collect()
}

pub fn expand_synonyms(tokens: &[String]) -> BTreeSet<String> {
    let mut expanded: BTreeSet<String> = tokens.iter().cloned().collect();
    for tok in tokens {
        for group in SYNONYM_GROUPS {
            if group.contains(&tok.as_str()) {
                for &syn in *group {
                    expanded.insert(syn.to_string());
                }
            }
        }
    }
    expanded
}

pub fn rank_controls_for_goal(
    goal: &str,
    controls: &[Control],
    limit: usize,
) -> Vec<RankedControl> {
    let raw_tokens = tokenize_general(goal);
    let syn_tokens = expand_synonyms(&raw_tokens);
    let wants_search = syn_tokens.contains("search");

    let mut ranked: Vec<RankedControl> = controls
        .iter()
        .map(|c| {
            let mut score = 0i32;
            let hay_low = format!("{} {}", c.name, c.value).to_ascii_lowercase();
            let ctrl_tokens = tokenize_general(&c.name);
            for tok in &raw_tokens {
                if ctrl_tokens.contains(tok) {
                    score += 12;
                } else if tok.len() >= 3 && hay_low.contains(tok.as_str()) {
                    score += 8;
                } else if tok.len() >= 3
                    && ctrl_tokens
                        .iter()
                        .any(|ct| ct.starts_with(tok) || tok.starts_with(ct))
                {
                    score += 6;
                }
            }
            for syn in &syn_tokens {
                if !raw_tokens.contains(syn)
                    && (ctrl_tokens.contains(syn)
                        || (syn.len() >= 4 && hay_low.contains(syn.as_str())))
                {
                    score += 5;
                }
            }
            if wants_search && matches!(c.role.as_str(), "searchbox" | "textbox" | "combobox") {
                score += 6;
            }
            if matches!(c.role.as_str(), "button" | "link" | "menuitem" | "tab") && score > 0 {
                score += 2;
            }
            if c.disabled {
                score -= 20;
            }
            RankedControl {
                control: c.clone(),
                score,
            }
        })
        .collect();

    ranked.sort_by_key(|a| std::cmp::Reverse(a.score));
    ranked.truncate(limit);
    ranked
}
