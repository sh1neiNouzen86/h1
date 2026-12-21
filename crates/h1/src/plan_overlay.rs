//! `--plan` / `H1_PLAN` overlay for `h1 daemon run --http`.
//!
//! Loads an optional `.bp` battleplan once at daemon start and exposes its
//! declared spec so `/v1/map` can overlay houses and productions onto the
//! live battlefield JSON exactly like `h1 map FILE.bp --json` does.
//! No plan means `None`: today's behaviour, unchanged.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use battleplan::spec::Spec;

/// Resolve the plan path: explicit `--plan FILE.bp` wins over `H1_PLAN`.
pub(crate) fn resolve_plan_path(cli_plan: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = cli_plan {
        return Some(path.to_path_buf());
    }
    std::env::var_os("H1_PLAN")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
}

/// Load a `.bp` file into a battleplan spec (same path `h1 map FILE.bp` takes).
pub(crate) fn load_spec(path: &Path) -> anyhow::Result<Spec> {
    battleplan::load::load_file(path, &BTreeMap::new())
        .with_context(|| format!("failed to load battleplan {}", path.display()))
}

/// Plan overlay shared across HTTP listener threads. `None` = no plan.
#[derive(Debug, Clone, Default)]
pub(crate) struct PlanOverlay(Option<Arc<Spec>>);

impl PlanOverlay {
    /// Load the plan from `path` (already resolved), or `None` if absent.
    pub(crate) fn from_path(path: Option<PathBuf>) -> anyhow::Result<Self> {
        let spec = match path {
            Some(p) => Some(Arc::new(load_spec(&p)?)),
            None => None,
        };
        Ok(Self(spec))
    }

    /// The declared spec, if a plan was loaded.
    pub(crate) fn spec(&self) -> Option<&Spec> {
        self.0.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_path_no_plan() {
        let overlay = PlanOverlay::from_path(None).unwrap();
        assert!(overlay.spec().is_none());
    }
}
