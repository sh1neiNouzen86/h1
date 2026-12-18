//! battleplan: the Battleplan (`.bp`) vault and the launcher that turns a `team` block into
//! `h1 open` calls.
//!
//! Pipeline (docs/battleplan.md, "Parser requirements"):
//!
//! ```text
//! source --lexer--> tokens --parser--> ast::File
//!        --resolve--> ast::File (variables substituted, references checked)
//!        --schema---> spec::Spec (strict validation, defaults applied)
//!        --pick-----> pick::Resolved per harness (system-one decides `model = "system-one"`)
//!        --plan-----> plan::Plan (h1 open argv, edges)
//!        --cli------> `h1 up` opens the labs, writes a manifest external UIs draw
//! ```
//!
//! The types in `ast`, `spec`, `diag`, `pick` (the data types) and `manifest` are the stable
//! interface between the stages; change them deliberately.

pub mod ast;
pub mod cli;
pub mod diag;
pub mod envfile;
pub mod expand;
pub mod fleet;
pub mod fmt;
pub mod hooks;
pub mod journal;
pub mod lexer;
pub mod load;
pub mod manifest;
pub mod parser;
pub mod pick;
pub mod plan;
pub mod preview;
pub mod refs;
pub mod resolve;
pub mod schema;
pub mod scope;
pub mod spec;
pub mod vault;
pub mod visit;
