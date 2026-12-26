//! Recall: passages of finished units' work, searchable by meaning.
//! The store is behind the `recall` Cargo feature (on by default); without it
//! the types stay so plans still parse, and opening the store fails.

use std::fs;
use std::path::Path;

#[cfg(feature = "recall")]
mod store;
#[cfg(feature = "recall")]
pub use store::{Recall, embed, passages};

#[cfg(not(feature = "recall"))]
mod off;
#[cfg(not(feature = "recall"))]
pub use off::Recall;

/// Whether this build has recall (and the vector store) compiled in.
pub const ENABLED: bool = cfg!(feature = "recall");

/// Said wherever recall is asked for in a build without the feature.
pub const OFF: &str = "recall is not in this build: it was built without the recall feature; rebuild with default features";

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Embedder {
    pub url: String,
    pub model: String,
    pub dim: usize,
    /// Units may search too, not only whoever runs the plan.
    #[serde(default)]
    pub units: bool,
}
#[derive(Debug, serde::Serialize)]
pub struct Found {
    pub unit: String,
    pub score: f32,
    pub text: String,
}

pub fn transcript(unit_dir: &Path) -> Option<String> {
    // Same newest-session rule as the rest of the app (mtime, not
    // file name): a resumed older session is the live transcript.
    let newest = crate::session::newest(&unit_dir.join("session"))?;
    let text = fs::read_to_string(newest).ok()?;
    let mut parts = Vec::new();
    let values = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok());
    for value in values {
        if value["message"]["role"] != "assistant" {
            continue;
        }
        let Some(items) = value["message"]["content"].as_array() else {
            continue;
        };
        for item in items {
            let name = item["name"].as_str().unwrap_or_default();
            let call = format!("{name} {}", item["arguments"]);
            let text = item["text"].as_str().unwrap_or_default();
            if item["type"] == "text" && !text.is_empty() {
                parts.push(text.to_owned());
            } else if item["type"] == "toolCall" {
                parts.push(call.chars().take(2000).collect());
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}
