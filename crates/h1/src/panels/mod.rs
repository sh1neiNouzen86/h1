//! Panels: Logs / Trace / Edits / Chat data model for the battlefield UI.
//! Types land here first; the daemon endpoints and UI will consume them next.
#![allow(dead_code)]

#[cfg(test)]
mod fixtures;

pub mod http;
pub mod parse;
pub mod record;
pub mod redact;
pub mod sse;
pub mod trace;
