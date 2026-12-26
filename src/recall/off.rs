//! Recall in a build without the vector store: it cannot be opened.

use super::{Embedder, Found, OFF};
use std::path::Path;

pub struct Recall;

impl Recall {
    pub fn open(_dir: &Path, _embedder: Embedder) -> Result<Recall, String> {
        Err(OFF.into())
    }

    pub fn open_to_units(&self) -> bool {
        false
    }

    pub fn index(&self, _unit: &str, _text: &str, _secrets: &[String]) -> Result<usize, String> {
        Err(OFF.into())
    }

    pub fn find(&self, _query: &str, _k: usize) -> Result<Vec<Found>, String> {
        Err(OFF.into())
    }
}
