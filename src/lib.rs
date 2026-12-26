//! h1: one runtime per scope. Outside in: environment, terminals, services,
//! productions, agent units.

pub mod acp;
pub mod bp;
pub mod bunker;
pub mod bus;
pub mod client;
pub mod context;
pub mod daemon;
pub mod doctor;
pub mod endpoint;
pub mod engine;
pub mod env;
pub mod feed;
pub mod health;
pub mod history;
pub mod hub;
pub mod init;
pub mod logs;
pub mod mcp;
pub mod mem;
pub mod mux;
pub mod outbox;
pub mod plan;
pub mod pool;
pub mod probe;
pub mod recall;
pub mod recap;
pub mod rules;
pub mod run;
pub mod sandbox;
pub mod scope;
mod screen_mask;
pub mod secrets;
pub mod services;
pub mod session;
pub mod sessions;
pub mod signin;
pub mod tally;
#[cfg(feature = "usage")]
pub mod tracker;
pub mod transfer;
pub mod trust;
pub mod units;
#[cfg(feature = "usage")]
pub mod usage;
pub mod versions;

pub mod agents;
