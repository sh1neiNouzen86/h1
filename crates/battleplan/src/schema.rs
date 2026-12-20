//! Strict schema validation, cross-reference checks and defaults.
//!
//! Input: the resolved `ast::File`. Output: `spec::Spec` or all collected `Diagnostics`.

use crate::ast::{Expr, ExprKind, Span, Stmt, StrPart};
use crate::diag::{Diagnostic, Diagnostics, suggest};
use crate::refs::{self, Reference};
use crate::spec::*;
use std::collections::{HashMap, HashSet};

pub const KNOWN_KINDS: &[&str] = &[
    "variable",
    "defaults",
    "provider",
    "vault",
    "model",
    "system_one",
    "image",
    "api",
    "harness",
    "team",
    "workflow",
    "output",
    "prototype",
    "pool",
    "decision",
    "service",
    "upgrade",
];
const LABELLED: &[&str] = &[
    "variable",
    "provider",
    "vault",
    "model",
    "api",
    "harness",
    "team",
    "workflow",
    "output",
    "prototype",
    "pool",
    "decision",
    "service",
    "upgrade",
];
const SINGLETONS: &[&str] = &["defaults", "system_one", "image"];

type StrRef = (String, Span);
type HarnessRefs = (String, Option<StrRef>, Option<StrRef>, Vec<StrRef>, Span);
type TeamRefs = (String, StrRef, Vec<StrRef>);

struct Cx {
    file: String,
    diags: Diagnostics,
    /// vault label -> declared `secrets` keys (empty: any KEY is allowed). Pre-scanned from the AST.
    vault_keys: HashMap<String, Vec<String>>,
    /// True only while reading an `env` map: `${vault.*}` is allowed there and nowhere else.
    allow_vault: bool,
}

impl Cx {
    fn err(
        &mut self,
        at: Span,
        summary: &str,
        detail: String,
        ctx: Option<&str>,
        hint: Option<String>,
    ) {
        let mut d = Diagnostic::error(&self.file, at, summary, detail);
        if let Some(c) = ctx {
            d = d.with_context(c);
        }
        if let Some(h) = hint {
            d = d.with_hint(h);
        }
        self.diags.push(d);
    }
    fn type_err(&mut self, at: Span, key: &str, expected: &str, ctx: &str) {
        self.err(
            at,
            "Incorrect attribute value type",
            format!("Inappropriate value for attribute \"{key}\": {expected} is required."),
            Some(ctx),
            None,
        );
    }
    fn missing(&mut self, at: Span, key: &str, ctx: &str) {
        self.err(
            at,
            "Missing required argument",
            format!("The argument \"{key}\" is required, but no definition was found."),
            Some(ctx),
            None,
        );
    }
    fn unsupported(&mut self, at: Span, key: &str, allowed: &[&str], ctx: &str) {
        let hint = suggest(key, allowed.iter().copied()).map(|s| format!("Did you mean \"{s}\"?"));
        self.err(
            at,
            "Unsupported argument",
            format!("An argument named \"{key}\" is not expected here."),
            Some(ctx),
            hint,
        );
    }
    fn invalid_value(&mut self, at: Span, key: &str, detail: String, ctx: &str) {
        self.err(at, "Invalid value", detail, Some(ctx), None);
        let _ = key;
    }
    fn late_bound(&mut self, at: Span, key: &str, ctx: &str) {
        self.err(at, "Late-bound value not allowed here", format!("The attribute \"{key}\" must be a static value; late-bound references are not allowed here."), Some(ctx), None);
    }
    fn unknown_ref(
        &mut self,
        at: Span,
        detail: String,
        target: &str,
        candidates: &[String],
        ctx: &str,
    ) {
        let hint = suggest(target, candidates.iter().map(String::as_str))
            .map(|s| format!("Did you mean \"{s}\"?"));
        self.err(at, "Unknown reference", detail, Some(ctx), hint);
    }
}

fn block_ctx(kind: &str, label: Option<&str>) -> String {
    match label {
        Some(l) => format!("{kind} \"{l}\""),
        None => kind.to_string(),
    }
}

fn collect_body<'a>(
    cx: &mut Cx,
    block: &'a crate::ast::Block,
    allowed: &[&str],
    nested_allowed: &[&str],
    ctx: &str,
) -> (
    HashMap<String, &'a crate::ast::Assign>,
    Vec<&'a crate::ast::Block>,
) {
    let mut assigns: HashMap<String, &crate::ast::Assign> = HashMap::new();
    let mut nested: Vec<&crate::ast::Block> = Vec::new();
    for stmt in &block.body {
        match stmt {
            Stmt::Assign(a) => {
                if !allowed.contains(&a.key.as_str()) {
                    cx.unsupported(a.span, &a.key, allowed, ctx);
                } else if assigns.insert(a.key.clone(), a).is_some() {
                    cx.err(
                        a.span,
                        "Duplicate argument",
                        format!("The argument \"{}\" was already defined.", a.key),
                        Some(ctx),
                        None,
                    );
                }
            }
            Stmt::Block(b) => {
                if nested_allowed.contains(&b.kind.as_str()) {
                    nested.push(b);
                } else {
                    cx.err(
                        b.span,
                        "Unsupported argument",
                        format!("A block named \"{}\" is not expected here.", b.kind),
                        Some(ctx),
                        None,
                    );
                }
            }
        }
    }
    (assigns, nested)
}

fn static_string(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<String> {
    match &a.value.kind {
        ExprKind::Str(parts) => {
            let mut out = String::new();
            for p in parts {
                match p {
                    StrPart::Lit(s) => out.push_str(s),
                    StrPart::Interp(_, span) => {
                        cx.late_bound(*span, &a.key, ctx);
                        return None;
                    }
                }
            }
            Some(out)
        }
        ExprKind::Ref(_) => {
            cx.late_bound(a.value.span, &a.key, ctx);
            None
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a string", ctx);
            None
        }
    }
}

fn interp_part(
    cx: &mut Cx,
    path: &[String],
    span: Span,
    harnesses: &[String],
    key: &str,
    ctx: &str,
) -> Option<Part> {
    match Reference::parse(path) {
        Ok(Reference::Env(name)) => Some(Part::Env(name)),
        Ok(r @ (Reference::HarnessModel(_) | Reference::HarnessModelId(_))) => {
            let (harness, as_id) = match r {
                Reference::HarnessModel(h) => (h, false),
                Reference::HarnessModelId(h) => (h, true),
                _ => unreachable!("matched above"),
            };
            if !harnesses.contains(&harness) {
                cx.unknown_ref(
                    span,
                    format!(
                        "The reference \"harnesses.{}.{}\" names an unknown harness.",
                        harness, path[2]
                    ),
                    &harness,
                    harnesses,
                    ctx,
                );
                return None;
            }
            Some(if as_id {
                Part::HarnessModelId(harness)
            } else {
                Part::HarnessModel(harness)
            })
        }
        Ok(Reference::Vault { vault, key: secret }) => {
            let Some(keys) = cx.vault_keys.get(&vault).cloned() else {
                let mut names: Vec<String> = cx.vault_keys.keys().cloned().collect();
                names.sort();
                cx.unknown_ref(span, format!("The reference \"vault.{vault}.{secret}\" names a vault that is not declared in this file."), &vault, &names, ctx);
                return None;
            };
            if !cx.allow_vault {
                cx.err(span, "Vault reference not allowed here", format!("\"${{{}}}\" can only be the value of a key in an \"env\" map. A command line is visible to every process on the machine; an environment variable is not.", path.join(".")), Some(ctx), Some("Put it under env = { NAME = \"${vault.NAME.KEY}\" } and read NAME in the program.".to_owned()));
                return None;
            }
            if !keys.is_empty() && !keys.contains(&secret) {
                cx.unknown_ref(
                    span,
                    format!("The vault \"{vault}\" does not declare a secret named \"{secret}\"."),
                    &secret,
                    &keys,
                    ctx,
                );
                return None;
            }
            Some(Part::Vault(vault, secret))
        }
        // `var.*` is gone after resolve; anything else is not a reference form this position accepts.
        Ok(
            Reference::Var(_)
            | Reference::Defaults(_)
            | Reference::Index
            | Reference::Count
            | Reference::Name
            | Reference::Parent
            | Reference::Role
            | Reference::Member,
        )
        | Err(_) => {
            cx.err(
                span,
                "Unsupported reference",
                format!(
                    "The reference \"${{{}}}\" is not supported here. {}",
                    path.join("."),
                    refs::valid_forms()
                ),
                Some(ctx),
                None,
            );
            let _ = key;
            None
        }
    }
}

fn expr_as_templ(
    cx: &mut Cx,
    e: &Expr,
    key: &str,
    harnesses: &[String],
    ctx: &str,
) -> Option<Templ> {
    match &e.kind {
        ExprKind::Str(parts) => {
            let mut out: Vec<Part> = Vec::new();
            for p in parts {
                match p {
                    StrPart::Lit(s) => {
                        if !s.is_empty() {
                            out.push(Part::Lit(s.clone()));
                        }
                    }
                    StrPart::Interp(path, span) => {
                        out.push(interp_part(cx, path, *span, harnesses, key, ctx)?);
                    }
                }
            }
            Some(Templ(out))
        }
        ExprKind::Ref(path) => {
            let part = interp_part(cx, path, e.span, harnesses, key, ctx)?;
            Some(Templ(vec![part]))
        }
        _ => {
            cx.type_err(e.span, key, "a string", ctx);
            None
        }
    }
}

fn string_list(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<Vec<String>> {
    match &a.value.kind {
        ExprKind::List(items) => {
            let mut out = Vec::new();
            for it in items {
                match &it.kind {
                    ExprKind::Str(parts) => {
                        let mut s = String::new();
                        for p in parts {
                            match p {
                                StrPart::Lit(t) => s.push_str(t),
                                StrPart::Interp(_, span) => {
                                    cx.late_bound(*span, &a.key, ctx);
                                    return None;
                                }
                            }
                        }
                        out.push(s);
                    }
                    ExprKind::Ref(_) => {
                        cx.late_bound(it.span, &a.key, ctx);
                        return None;
                    }
                    _ => {
                        cx.type_err(it.span, &a.key, "a string", ctx);
                        return None;
                    }
                }
            }
            Some(out)
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a list", ctx);
            None
        }
    }
}

fn templ_list(
    cx: &mut Cx,
    a: &crate::ast::Assign,
    harnesses: &[String],
    ctx: &str,
) -> Option<Vec<Templ>> {
    match &a.value.kind {
        ExprKind::List(items) => {
            let mut out = Vec::new();
            for it in items {
                out.push(expr_as_templ(cx, it, &a.key, harnesses, ctx)?);
            }
            Some(out)
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a list", ctx);
            None
        }
    }
}

fn bool_value(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<bool> {
    match &a.value.kind {
        ExprKind::Bool(b) => Some(*b),
        _ => {
            cx.type_err(a.value.span, &a.key, "a boolean", ctx);
            None
        }
    }
}

fn u16_value(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<u16> {
    match &a.value.kind {
        ExprKind::Num(v) => {
            if v.fract() == 0.0 && *v >= 1.0 && *v <= 65535.0 {
                Some(*v as u16)
            } else {
                cx.invalid_value(a.value.span, &a.key, format!("Invalid value for attribute \"{}\": expected an integer between 1 and 65535, got {v}.", a.key), ctx);
                None
            }
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a number", ctx);
            None
        }
    }
}

fn map_templ(
    cx: &mut Cx,
    a: &crate::ast::Assign,
    harnesses: &[String],
    ctx: &str,
) -> Option<Vec<(String, Templ)>> {
    match &a.value.kind {
        ExprKind::Map(entries) => {
            let mut out: Vec<(String, Templ)> = Vec::new();
            for e in entries {
                if out.iter().any(|(k, _)| *k == e.key) {
                    cx.err(
                        e.span,
                        "Duplicate argument",
                        format!("The argument \"{}\" was already defined.", e.key),
                        Some(ctx),
                        None,
                    );
                    continue;
                }
                let v = expr_as_templ(cx, &e.value, &e.key, harnesses, ctx)?;
                out.push((e.key.clone(), v));
            }
            Some(out)
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a map", ctx);
            None
        }
    }
}

fn json_value(cx: &mut Cx, e: &Expr, key: &str, ctx: &str) -> Option<serde_json::Value> {
    match &e.kind {
        ExprKind::Str(parts) => {
            let mut s = String::new();
            for p in parts {
                match p {
                    StrPart::Lit(t) => s.push_str(t),
                    StrPart::Interp(_, span) => {
                        cx.late_bound(*span, key, ctx);
                        return None;
                    }
                }
            }
            Some(serde_json::Value::String(s))
        }
        ExprKind::Num(v) => {
            if v.fract() == 0.0 && *v >= -9.0e15 && *v <= 9.0e15 {
                Some(serde_json::json!(*v as i64))
            } else {
                serde_json::Number::from_f64(*v).map(serde_json::Value::Number)
            }
        }
        ExprKind::Bool(b) => Some(serde_json::Value::Bool(*b)),
        ExprKind::Null => Some(serde_json::Value::Null),
        ExprKind::List(items) => {
            let mut out = Vec::new();
            for it in items {
                out.push(json_value(cx, it, key, ctx)?);
            }
            Some(serde_json::Value::Array(out))
        }
        ExprKind::Map(entries) => {
            let mut map = serde_json::Map::new();
            for en in entries {
                let v = json_value(cx, &en.value, key, ctx)?;
                map.insert(en.key.clone(), v);
            }
            Some(serde_json::Value::Object(map))
        }
        ExprKind::Cond(_) => {
            cx.err(
                e.span,
                "Unexpected condition",
                format!("The argument \"{key}\" takes a value, not a condition; conditions are only valid as \"when\"."),
                Some(ctx),
                None,
            );
            None
        }
        ExprKind::Ref(_) => {
            cx.late_bound(e.span, key, ctx);
            None
        }
    }
}

fn enum_value(cx: &mut Cx, a: &crate::ast::Assign, allowed: &[&str], ctx: &str) -> Option<String> {
    let v = static_string(cx, a, ctx)?;
    if allowed.contains(&v.as_str()) {
        Some(v)
    } else {
        let list = allowed
            .iter()
            .map(|s| format!("\\\"{s}\\\""))
            .collect::<Vec<_>>()
            .join(", ");
        cx.invalid_value(
            a.value.span,
            &a.key,
            format!(
                "Invalid value for attribute \"{}\": expected one of {list}, got \\\"{v}\\\".",
                a.key
            ),
            ctx,
        );
        None
    }
}

pub fn build(file: &crate::ast::File, scope: &crate::scope::Scope) -> Result<Spec, Diagnostics> {
    let mut cx = Cx {
        file: file.name.clone(),
        diags: Diagnostics::default(),
        vault_keys: scope.vault_keys.clone(),
        allow_vault: false,
    };
    let mut spec = Spec {
        version: file.version,
        file: file.name.clone(),
        variables: Vec::new(),
        defaults: Defaults::default(),
        providers: Vec::new(),
        vaults: Vec::new(),
        models: Vec::new(),
        system_one: None,
        image: None,
        apis: Vec::new(),
        harnesses: Vec::new(),
        teams: Vec::new(),
        workflows: Vec::new(),
        outputs: Vec::new(),
        prototypes: Vec::new(),
        pools: Vec::new(),
        decisions: Vec::new(),
        services: Vec::new(),
        asks: Vec::new(),
        uses: Vec::new(),
    };
    let mut seen_labelled: HashSet<(String, String)> = HashSet::new();
    let mut seen_single: HashSet<String> = HashSet::new();
    let mut model_refs: Vec<(String, String, Span)> = Vec::new();
    let mut defaults_policy: Option<(String, Span)> = None;
    let mut system_one_ref: Option<(String, Span)> = None;
    let mut image_ref: Option<(String, Span)> = None;
    let mut harness_refs: Vec<HarnessRefs> = Vec::new();
    let mut team_refs: Vec<TeamRefs> = Vec::new();
    let mut workflow_refs: Vec<(String, (String, Span))> = Vec::new();
    let raw_protos: HashMap<String, &crate::ast::Block> = file
        .stmts
        .iter()
        .filter_map(|st| match st {
            Stmt::Block(b) if b.kind == "prototype" => b.label.clone().map(|l| (l, b)),
            _ => None,
        })
        .collect();
    let flat_protos = flatten_prototypes(&mut cx, &raw_protos);
    let protos: HashMap<String, &crate::ast::Block> =
        flat_protos.iter().map(|(k, v)| (k.clone(), v)).collect();
    let mut ask_refs: Vec<(String, StrRef)> = Vec::new();
    let mut use_refs: Vec<(String, StrRef)> = Vec::new();
    let mut pool_refs: Vec<(String, Option<StrRef>, Option<StrRef>)> = Vec::new();
    let mut decision_refs: Vec<(String, Option<StrRef>, Option<StrRef>)> = Vec::new();
    // MARKER_STATE
    for stmt in &file.stmts {
        match stmt {
            Stmt::Assign(a) => {
                cx.err(
                    a.span,
                    "Unsupported argument",
                    format!("An argument named \"{}\" is not expected here.", a.key),
                    None,
                    None,
                );
            }
            Stmt::Block(block) => {
                let kind = block.kind.as_str();
                if !KNOWN_KINDS.contains(&kind) {
                    let hint = suggest(kind, KNOWN_KINDS.iter().copied())
                        .map(|s| format!("Did you mean \"{s}\"?"));
                    cx.err(
                        block.span,
                        "Unknown block kind",
                        format!("The block kind \"{kind}\" is not supported."),
                        None,
                        hint,
                    );
                    continue;
                }
                if SINGLETONS.contains(&kind) && !seen_single.insert(kind.to_string()) {
                    cx.err(
                        block.span,
                        "Duplicate block",
                        format!("Only one \"{kind}\" block is allowed."),
                        Some(&block_ctx(kind, None)),
                        None,
                    );
                    continue;
                }
                if let Some(l) = &block.label
                    && !seen_labelled.insert((kind.to_string(), l.clone()))
                {
                    cx.err(
                        block.span,
                        "Duplicate block",
                        format!("A \"{kind}\" block labelled \"{l}\" is already defined."),
                        Some(&block_ctx(kind, Some(l))),
                        None,
                    );
                    continue;
                }
                if LABELLED.contains(&kind) && block.label.is_none() {
                    cx.err(
                        block.span,
                        "Missing label",
                        format!("The block \"{kind}\" requires a label."),
                        Some(kind),
                        None,
                    );
                    continue;
                }
                if !LABELLED.contains(&kind) && block.label.is_some() {
                    cx.err(
                        block.span,
                        "Unexpected label",
                        format!("The block \"{kind}\" does not take a label."),
                        Some(kind),
                        None,
                    );
                    continue;
                }
                match kind {
                    "variable" => parse_variable(&mut cx, block, &mut spec),
                    "defaults" => {
                        if let Some(p) = parse_defaults(&mut cx, block, &mut spec) {
                            defaults_policy = Some(p);
                        }
                    }
                    "provider" => parse_provider(&mut cx, block, &mut spec),
                    "vault" => parse_vault(&mut cx, block, &mut spec),
                    "model" => {
                        if let Some(r) = parse_model(&mut cx, block, &mut spec) {
                            model_refs.push(r);
                        }
                    }
                    "system_one" => {
                        if let Some(r) = parse_system_one(&mut cx, block, &mut spec) {
                            system_one_ref = Some(r);
                        }
                    }
                    "image" => {
                        if let Some(r) = parse_image(&mut cx, block, &mut spec) {
                            image_ref = Some(r);
                        }
                    }
                    "api" => parse_api(&mut cx, block, &mut spec, &scope.harnesses),
                    "harness" => {
                        let mut eff = effective_harness(
                            &mut cx,
                            block,
                            &protos,
                            &mut ask_refs,
                            &mut use_refs,
                        );
                        let label = eff.label.clone().unwrap_or_default();
                        for d in crate::expand::substitute_names(&cx.file, &mut eff, false) {
                            cx.diags.push(d);
                        }
                        for d in crate::expand::filter_hook_steps(&cx.file, &mut eff, &label) {
                            cx.diags.push(d);
                        }
                        if let Some(r) = parse_harness(&mut cx, &eff, &mut spec, &scope.harnesses) {
                            harness_refs.push(r);
                        }
                    }
                    "prototype" => {
                        let n = spec.harnesses.len();
                        let flat = block
                            .label
                            .as_ref()
                            .and_then(|l| protos.get(l).copied())
                            .unwrap_or(block);
                        let mut plain = effective_harness(
                            &mut cx,
                            flat,
                            &HashMap::new(),
                            &mut Vec::new(),
                            &mut Vec::new(),
                        );
                        // Validate only lifecycle templates with representative replica values. The
                        // original remains intact for stamping into each consumer.
                        for stmt in &mut plain.body {
                            if let Stmt::Block(hook) = stmt
                                && ["setup", "mount", "unmount"].contains(&hook.kind.as_str())
                            {
                                crate::expand::stamp_templates(hook, 1, 1);
                            }
                        }
                        // Step conditions are checked here with replica 1's values; each consumer
                        // evaluates them again with its own.
                        let label = plain.label.clone().unwrap_or_default();
                        for d in crate::expand::substitute_names(&cx.file, &mut plain, true) {
                            cx.diags.push(d);
                        }
                        for d in crate::expand::filter_hook_steps(&cx.file, &mut plain, &label) {
                            cx.diags.push(d);
                        }
                        if let Some(mut r) =
                            parse_harness(&mut cx, &plain, &mut spec, &scope.harnesses)
                        {
                            r.1 = None;
                            harness_refs.push(r);
                        }
                        spec.harnesses.truncate(n);
                        spec.prototypes
                            .push(block.label.clone().unwrap_or_default());
                    }
                    "pool" => {
                        if let Some((pool, refs)) = parse_pool(&mut cx, block) {
                            for i in 1..=pool.min {
                                let synth = synth_member(block, &pool, i);
                                let eff = effective_harness(
                                    &mut cx,
                                    &synth,
                                    &protos,
                                    &mut ask_refs,
                                    &mut use_refs,
                                );
                                if let Some(r) =
                                    parse_harness(&mut cx, &eff, &mut spec, &scope.harnesses)
                                {
                                    harness_refs.push(r);
                                }
                            }
                            pool_refs.push((pool.name.clone(), refs.0, refs.1));
                            spec.pools.push(pool);
                        }
                    }
                    "decision" => {
                        if let Some((d, refs)) = parse_decision(&mut cx, block) {
                            decision_refs.push((d.name.clone(), refs.0, refs.1));
                            spec.decisions.push(d);
                        }
                    }
                    "service" | "upgrade" => {
                        if let Some(s) = parse_service(&mut cx, block, kind) {
                            spec.services.push(s);
                        }
                    }
                    "team" => {
                        if let Some(r) = parse_team(&mut cx, block, &mut spec) {
                            team_refs.push(r);
                        }
                    }
                    "workflow" => {
                        if let Some(r) = parse_workflow(&mut cx, block, &mut spec) {
                            workflow_refs.push(r);
                        }
                    }
                    "output" => parse_output(&mut cx, block, &mut spec, &scope.harnesses),
                    // MARKER_DISPATCH
                    _ => {}
                }
            }
        }
    }
    // Finalize: cross-reference validation + defaults application.
    let provider_labels: Vec<String> = spec.providers.iter().map(|p| p.name.clone()).collect();
    let model_labels: Vec<String> = spec.models.iter().map(|m| m.name.clone()).collect();
    let api_labels: Vec<String> = spec.apis.iter().map(|a| a.name.clone()).collect();
    let spec_harnesses: Vec<String> = spec.harnesses.iter().map(|h| h.name.clone()).collect();
    let team_labels: Vec<String> = spec.teams.iter().map(|t| t.name.clone()).collect();
    if let Some((v, span)) = &defaults_policy {
        if v != "system-one" && !model_labels.contains(v) {
            cx.unknown_ref(
                *span,
                format!("The defaults model_policy refers to an unknown model \"{v}\"."),
                v,
                &model_labels,
                "defaults",
            );
        } else if v != "system-one" {
            let no_model: Vec<String> = harness_refs
                .iter()
                .filter(|(_, _, m, _, _)| m.is_none())
                .map(|(l, _, _, _, _)| l.clone())
                .collect();
            for h in spec.harnesses.iter_mut() {
                if no_model.contains(&h.name) {
                    h.model = ModelRef::Catalog(v.clone());
                }
            }
        }
    }
    for (label, prov, span) in &model_refs {
        if !provider_labels.contains(prov) {
            cx.unknown_ref(
                *span,
                format!("The model \"{label}\" refers to an unknown provider \"{prov}\"."),
                prov,
                &provider_labels,
                &block_ctx("model", Some(label)),
            );
        }
    }
    if let Some((v, span)) = &system_one_ref
        && !model_labels.contains(v)
    {
        cx.unknown_ref(
            *span,
            format!("The system_one fallback refers to an unknown model \"{v}\"."),
            v,
            &model_labels,
            "system_one",
        );
    }
    if let Some((v, span)) = &image_ref
        && !provider_labels.contains(v)
    {
        cx.unknown_ref(
            *span,
            format!("The image block refers to an unknown provider \"{v}\"."),
            v,
            &provider_labels,
            "image",
        );
    }
    for (label, parent_ref, model_raw, tools_refs, span) in &harness_refs {
        let ctx = block_ctx("harness", Some(label));
        if let Some((p, s)) = parent_ref
            && !spec_harnesses.contains(p)
        {
            cx.unknown_ref(
                *s,
                format!("The harness \"{label}\" refers to an unknown parent harness \"{p}\"."),
                p,
                &spec_harnesses,
                &ctx,
            );
        }
        if let Some((m, s)) = model_raw
            && m != "system-one"
            && !model_labels.contains(m)
        {
            cx.unknown_ref(
                *s,
                format!("The harness \"{label}\" refers to an unknown model \"{m}\"."),
                m,
                &model_labels,
                &ctx,
            );
        }
        for (t, s) in tools_refs {
            if t != "image" && !api_labels.contains(t) {
                let mut cands = api_labels.clone();
                cands.push("image".to_string());
                cx.unknown_ref(
                    *s,
                    format!("The harness \"{label}\" refers to an unknown tool \"{t}\"."),
                    t,
                    &cands,
                    &ctx,
                );
            }
        }
        let parent_map: std::collections::HashMap<String, String> = spec
            .harnesses
            .iter()
            .filter_map(|h| h.parent.clone().map(|p| (h.name.clone(), p)))
            .collect();
        let mut visited: HashSet<String> = HashSet::new();
        let mut path: Vec<&str> = vec![label.as_str()];
        let mut cur = label.clone();
        visited.insert(cur.clone());
        while let Some(p) = parent_map.get(&cur) {
            if !visited.insert(p.clone()) {
                let start = path.iter().position(|n| *n == p).unwrap_or(0);
                let mut cycle = path[start..].to_vec();
                cycle.push(p.as_str());
                cx.err(
                    *span,
                    "Cycle detected",
                    format!(
                        "The parent chain of harness \"{label}\" contains a cycle: {}.",
                        cycle.join(" -> ")
                    ),
                    Some(&ctx),
                    None,
                );
                break;
            }
            path.push(p.as_str());
            cur = p.clone();
        }
    }
    for (label, (root, root_span), members) in &team_refs {
        let ctx = block_ctx("team", Some(label));
        if !spec_harnesses.contains(root) {
            cx.unknown_ref(
                *root_span,
                format!("The team \"{label}\" refers to an unknown root harness \"{root}\"."),
                root,
                &spec_harnesses,
                &ctx,
            );
        }
        for (m, s) in members {
            if !spec_harnesses.contains(m) {
                cx.unknown_ref(
                    *s,
                    format!("The team \"{label}\" refers to an unknown member harness \"{m}\"."),
                    m,
                    &spec_harnesses,
                    &ctx,
                );
            }
        }
    }
    for (label, (team, span)) in &workflow_refs {
        if !team_labels.contains(team) {
            cx.unknown_ref(
                *span,
                format!("The workflow \"{label}\" refers to an unknown team \"{team}\"."),
                team,
                &team_labels,
                &block_ctx("workflow", Some(label)),
            );
        }
    }
    let decision_labels: Vec<String> = spec.decisions.iter().map(|d| d.name.clone()).collect();
    let pool_labels: Vec<String> = spec.pools.iter().map(|p| p.name.clone()).collect();
    for (h, (d, span)) in &ask_refs {
        if !decision_labels.contains(d) {
            cx.unknown_ref(
                *span,
                format!("The harness \"{h}\" can_ask an unknown decision \"{d}\"."),
                d,
                &decision_labels,
                &block_ctx("harness", Some(h)),
            );
        } else {
            spec.asks.push((h.clone(), d.clone()));
        }
    }
    let service_labels: Vec<String> = spec.services.iter().map(|s| s.name.clone()).collect();
    for (h, (s, span)) in &use_refs {
        if !service_labels.contains(s) {
            cx.unknown_ref(
                *span,
                format!("The harness \"{h}\" can_use an unknown service \"{s}\"."),
                s,
                &service_labels,
                &block_ctx("harness", Some(h)),
            );
        } else if !spec.uses.contains(&(h.clone(), s.clone())) {
            spec.uses.push((h.clone(), s.clone()));
        }
    }
    for (label, proto, parent) in &pool_refs {
        let ctx = block_ctx("pool", Some(label));
        if let Some((p, s)) = proto
            && !spec.prototypes.contains(p)
        {
            cx.unknown_ref(
                *s,
                format!("The pool \"{label}\" refers to an unknown prototype \"{p}\"."),
                p,
                &spec.prototypes,
                &ctx,
            );
        }
        if let Some((p, s)) = parent
            && !spec_harnesses.contains(p)
        {
            cx.unknown_ref(
                *s,
                format!("The pool \"{label}\" refers to an unknown parent harness \"{p}\"."),
                p,
                &spec_harnesses,
                &ctx,
            );
        }
    }
    for (label, pool, model) in &decision_refs {
        let ctx = block_ctx("decision", Some(label));
        if let Some((p, s)) = pool
            && !pool_labels.contains(p)
        {
            cx.unknown_ref(
                *s,
                format!("The decision \"{label}\" refers to an unknown pool \"{p}\"."),
                p,
                &pool_labels,
                &ctx,
            );
        }
        if let Some((m, s)) = model
            && m != "system-one"
            && !model_labels.contains(m)
        {
            cx.unknown_ref(
                *s,
                format!("The decision \"{label}\" refers to an unknown model \"{m}\"."),
                m,
                &model_labels,
                &ctx,
            );
        }
    }
    // A team without `members` owns its whole tree: every harness whose parent chain reaches the root.
    {
        let parents: HashMap<String, String> = spec
            .harnesses
            .iter()
            .filter_map(|h| h.parent.clone().map(|p| (h.name.clone(), p)))
            .collect();
        let names: Vec<String> = spec.harnesses.iter().map(|h| h.name.clone()).collect();
        for team in spec.teams.iter_mut().filter(|t| t.members.is_empty()) {
            for n in &names {
                let (mut cur, mut hops) = (n.clone(), 0);
                while let Some(p) = parents.get(&cur) {
                    hops += 1;
                    if *p == team.root {
                        team.members.push(n.clone());
                        break;
                    }
                    if hops > names.len() {
                        break;
                    }
                    cur = p.clone();
                }
            }
        }
    }
    // Pool members join every team that already holds the pool's parent (root or member);
    // repeat so a pool whose parent is another pool's member is picked up whatever the order.
    let pools = spec.pools.clone();
    loop {
        let mut changed = false;
        for pool in &pools {
            let Some(parent) = &pool.parent else { continue };
            for team in spec
                .teams
                .iter_mut()
                .filter(|t| &t.root == parent || t.members.contains(parent))
            {
                for i in 1..=pool.min {
                    let name = format!("{}-{i}", pool.name);
                    if !team.members.contains(&name) {
                        team.members.push(name);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    cx.diags.0.sort_by_key(|d| (d.line, d.col));
    cx.diags.into_result(spec)
}

fn parse_variable(cx: &mut Cx, block: &crate::ast::Block, spec: &mut Spec) {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("variable", Some(&label));
    let (assigns, _) = collect_body(cx, block, &["type", "default", "description"], &[], &ctx);
    let mut var_type = "string".to_string();
    if let Some(a) = assigns.get("type")
        && let Some(v) = enum_value(cx, a, &["string", "number", "bool", "list", "map"], &ctx)
    {
        var_type = v;
    }
    let mut value = serde_json::Value::Null;
    if let Some(a) = assigns.get("default") {
        if let Some(v) = json_value(cx, &a.value, "default", &ctx) {
            let ok = matches!(
                (var_type.as_str(), &v),
                ("string", serde_json::Value::String(_))
                    | ("number", serde_json::Value::Number(_))
                    | ("bool", serde_json::Value::Bool(_))
                    | ("list", serde_json::Value::Array(_))
                    | ("map", serde_json::Value::Object(_))
            );
            if !ok {
                cx.type_err(
                    a.value.span,
                    "default",
                    match var_type.as_str() {
                        "string" => "a string",
                        "number" => "a number",
                        "bool" => "a boolean",
                        "list" => "a list",
                        _ => "a map",
                    },
                    &ctx,
                );
            }
            value = v;
        }
    } else {
        cx.missing(block.span, "default", &ctx);
    }
    let description = assigns
        .get("description")
        .and_then(|a| static_string(cx, a, &ctx));
    spec.variables.push(Variable {
        name: label,
        var_type,
        value,
        description,
        line: block.span.line,
    });
}
fn parse_defaults(
    cx: &mut Cx,
    block: &crate::ast::Block,
    spec: &mut Spec,
) -> Option<(String, Span)> {
    let ctx = block_ctx("defaults", None);
    let (assigns, _) = collect_body(
        cx,
        block,
        &[
            "model_policy",
            "sandbox",
            "worktree_root",
            "status_dir",
            "target_dir",
            "max_sessions",
            "max_tokens",
        ],
        &[],
        &ctx,
    );
    if let Some(a) = assigns.get("max_tokens") {
        spec.defaults.max_tokens = token_limit_value(cx, a, &ctx);
    }
    if let Some(a) = assigns.get("max_sessions") {
        spec.defaults.max_sessions = uint_value(cx, a, &ctx).filter(|&n| {
            let ok = n >= 1;
            if !ok {
                cx.err(
                    a.value.span,
                    "Invalid value",
                    "\"max_sessions\" must be at least 1.".to_owned(),
                    Some(&ctx),
                    None,
                );
            }
            ok
        });
    }
    spec.defaults.worktree_root = assigns
        .get("worktree_root")
        .and_then(|a| static_string(cx, a, &ctx));
    spec.defaults.status_dir = assigns
        .get("status_dir")
        .and_then(|a| static_string(cx, a, &ctx));
    spec.defaults.target_dir = assigns
        .get("target_dir")
        .and_then(|a| static_string(cx, a, &ctx));
    let mut policy = None;
    if let Some(a) = assigns.get("model_policy")
        && let Some(v) = static_string(cx, a, &ctx)
    {
        spec.defaults.model_policy = Some(v.clone());
        policy = Some((v, a.span));
    }
    if let Some(a) = assigns.get("sandbox") {
        spec.defaults.sandbox = enum_value(cx, a, &["local", "container"], &ctx);
    }
    policy
}

/// The variable name of an `env.NAME` reference path, if that is what the path is.
fn env_ref(path: &[String]) -> Option<String> {
    match Reference::parse(path) {
        Ok(Reference::Env(name)) => Some(name),
        _ => None,
    }
}

fn api_key_value(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<String> {
    match &a.value.kind {
        ExprKind::Ref(path) if env_ref(path).is_some() => env_ref(path),
        ExprKind::Str(parts) if parts.len() == 1 => match &parts[0] {
            StrPart::Interp(path, _) if env_ref(path).is_some() => env_ref(path),
            _ => {
                cx.err(
                    a.value.span,
                    "Secrets are never stored",
                    "The argument \"api_key\" must be a bare env.NAME reference.".to_string(),
                    Some(ctx),
                    Some("Use env.NAME instead.".to_string()),
                );
                None
            }
        },
        ExprKind::Str(_) => {
            cx.err(
                a.value.span,
                "Secrets are never stored",
                "The argument \"api_key\" must be a bare env.NAME reference.".to_string(),
                Some(ctx),
                Some("Use env.NAME instead.".to_string()),
            );
            None
        }
        _ => {
            cx.type_err(a.value.span, "api_key", "an env.NAME reference", ctx);
            None
        }
    }
}

fn parse_provider(cx: &mut Cx, block: &crate::ast::Block, spec: &mut Spec) {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("provider", Some(&label));
    let (assigns, _) = collect_body(cx, block, &["type", "api_key", "base_url"], &[], &ctx);
    let provider_type = match assigns.get("type") {
        Some(a) => static_string(cx, a, &ctx),
        None => {
            cx.missing(block.span, "type", &ctx);
            None
        }
    };
    let api_key_env = assigns
        .get("api_key")
        .and_then(|a| api_key_value(cx, a, &ctx));
    let base_url = assigns
        .get("base_url")
        .and_then(|a| static_string(cx, a, &ctx));
    spec.providers.push(Provider {
        name: label,
        provider_type: provider_type.unwrap_or_default(),
        api_key_env,
        base_url,
        line: block.span.line,
    });
}

/// Vault label -> the KEYs of its `secrets` map, read straight from the AST so references can be
/// checked before the vault block itself is validated.
fn parse_vault(cx: &mut Cx, block: &crate::ast::Block, spec: &mut Spec) {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("vault", Some(&label));
    let (assigns, _) = collect_body(
        cx,
        block,
        &[
            "provider", "path", "account", "command", "plugin", "options", "secrets",
        ],
        &[],
        &ctx,
    );
    let provider = match assigns.get("provider") {
        Some(a) => static_string(cx, a, &ctx).map(|p| (p, a.value.span)),
        None => {
            cx.missing(block.span, "provider", &ctx);
            None
        }
    };
    let mut info = None;
    if let Some((p, span)) = &provider {
        match crate::vault::provider(p) {
            Some(i) => info = Some(i),
            None => {
                let names: Vec<String> = crate::vault::provider_names()
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
                let hint = suggest(p, names.iter().map(String::as_str))
                    .map(|s| format!("Did you mean \"{s}\"?"));
                cx.err(
                    *span,
                    "Unknown vault provider",
                    format!(
                        "The vault provider \"{p}\" is not supported. Available: {}.",
                        names.join(", ")
                    ),
                    Some(&ctx),
                    hint,
                );
            }
        }
    }
    if let Some(info) = info {
        // Keys the selected provider does not use are accepted and ignored on purpose, so one block can
        // carry the settings of every backend and `provider = var.backend` can switch between them.
        for key in info.required {
            if !assigns.contains_key(*key) {
                cx.missing(block.span, key, &ctx);
            }
        }
    }
    let path = assigns.get("path").and_then(|a| static_string(cx, a, &ctx));
    let account = assigns
        .get("account")
        .and_then(|a| static_string(cx, a, &ctx));
    let command = assigns
        .get("command")
        .and_then(|a| string_list(cx, a, &ctx));
    if let (Some(a), Some(list)) = (assigns.get("command"), &command)
        && list.is_empty()
    {
        cx.invalid_value(
            a.value.span,
            "command",
            "Invalid value for attribute \"command\": expected a non-empty list.".to_string(),
            &ctx,
        );
    }
    let plugin = assigns
        .get("plugin")
        .and_then(|a| static_string(cx, a, &ctx));
    if let (Some(a), Some(name)) = (assigns.get("plugin"), &plugin)
        && !crate::vault::valid_plugin_name(name)
    {
        cx.invalid_value(
            a.value.span,
            "plugin",
            format!("Invalid value for attribute \"plugin\": \"{name}\" must be lowercase letters, digits, \"-\" or \"_\", starting with a letter or digit."),
            &ctx,
        );
    }
    let options = parse_vault_options(cx, block, &assigns, plugin.as_deref(), &ctx);
    let mut secrets: Vec<(String, String)> = Vec::new();
    if let Some(a) = assigns.get("secrets") {
        match &a.value.kind {
            ExprKind::Map(entries) => {
                for e in entries {
                    if secrets.iter().any(|(k, _)| *k == e.key) {
                        cx.err(
                            e.span,
                            "Duplicate argument",
                            format!("The secret \"{}\" was already defined.", e.key),
                            Some(&ctx),
                            None,
                        );
                        continue;
                    }
                    if let Some(reference) = static_string(cx, e, &ctx) {
                        let name_like = !reference.is_empty()
                            && reference
                                .chars()
                                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'));
                        if matches!(info.map(|i| i.name), Some("dotenv" | "env")) && !name_like {
                            cx.err(e.value.span, "Secrets are never stored", format!("The reference for \"{}\" must be the name of a variable in the {} source, not a value.", e.key, info.map(|i| i.name).unwrap_or("vault")), Some(&ctx), Some("Write the variable name here and keep the value in the .env file or the vault.".to_owned()));
                            continue;
                        }
                        secrets.push((e.key.clone(), reference));
                    }
                }
            }
            _ => cx.type_err(a.value.span, "secrets", "a map", &ctx),
        }
    }
    spec.vaults.push(Vault {
        name: label,
        provider: provider.map(|(p, _)| p).unwrap_or_default(),
        path,
        account,
        command: command.unwrap_or_default(),
        plugin,
        options,
        secrets,
        line: block.span.line,
    });
}

/// `options = { KEY = "value" }` of a `plugin` vault: static, non-secret settings. A plugin that
/// h1 knows (see `vault::KNOWN_PLUGINS`) gets its option names checked at check time; any other
/// plugin accepts any well-formed option name and validates its own settings when it runs.
/// Nothing here looks for the helper program or runs it.
fn parse_vault_options(
    cx: &mut Cx,
    block: &crate::ast::Block,
    assigns: &HashMap<String, &crate::ast::Assign>,
    plugin: Option<&str>,
    ctx: &str,
) -> Vec<(String, String)> {
    let mut options: Vec<(String, String)> = Vec::new();
    if let Some(a) = assigns.get("options") {
        match &a.value.kind {
            ExprKind::Map(entries) => {
                for e in entries {
                    let well_formed = e
                        .key
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_ascii_alphabetic())
                        && e.key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
                    if !well_formed {
                        cx.invalid_value(
                            e.span,
                            "options",
                            format!("Invalid option name \"{}\": use letters, digits and \"_\", starting with a letter.", e.key),
                            ctx,
                        );
                        continue;
                    }
                    if options.iter().any(|(k, _)| *k == e.key) {
                        cx.err(
                            e.span,
                            "Duplicate argument",
                            format!("The option \"{}\" was already defined.", e.key),
                            Some(ctx),
                            None,
                        );
                        continue;
                    }
                    if let Some(v) = static_string(cx, e, ctx) {
                        options.push((e.key.clone(), v));
                    }
                }
            }
            _ => cx.type_err(a.value.span, "options", "a map", ctx),
        }
    }
    let provider_is_plugin = assigns
        .get("provider")
        .and_then(|a| static_string(cx, a, ctx))
        .is_some_and(|p| p == "plugin");
    if provider_is_plugin && let Some(info) = plugin.and_then(crate::vault::known_plugin) {
        for (k, _) in &options {
            if !info.options.contains(&k.as_str()) {
                let hint = suggest(k, info.options.iter().copied())
                    .map(|s| format!("Did you mean \"{s}\"?"));
                cx.err(
                    assigns["options"].value.span,
                    "Unknown plugin option",
                    format!(
                        "The \"{}\" plugin has no option \"{k}\". Options: {}.",
                        info.name,
                        info.options.join(", ")
                    ),
                    Some(ctx),
                    hint,
                );
            }
        }
        for req in info.required_options {
            if !options.iter().any(|(k, _)| k == req) {
                cx.missing(block.span, &format!("options.{req}"), ctx);
            }
        }
        if info.needs_account && !assigns.contains_key("account") {
            cx.missing(block.span, "account", ctx);
        }
    }
    options
}

fn parse_model(
    cx: &mut Cx,
    block: &crate::ast::Block,
    spec: &mut Spec,
) -> Option<(String, String, Span)> {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("model", Some(&label));
    let (assigns, _) = collect_body(cx, block, &["provider", "id", "capabilities"], &[], &ctx);
    let mut provider_ref = None;
    let provider = match assigns.get("provider") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v {
                provider_ref = Some((label.clone(), s.clone(), a.span));
            }
            v
        }
        None => {
            cx.missing(block.span, "provider", &ctx);
            None
        }
    };
    let id = assigns
        .get("id")
        .and_then(|a| static_string(cx, a, &ctx))
        .unwrap_or_else(|| label.clone());
    let capabilities = assigns
        .get("capabilities")
        .and_then(|a| string_list(cx, a, &ctx))
        .unwrap_or_default();
    spec.models.push(Model {
        name: label,
        provider: provider.unwrap_or_default(),
        id,
        capabilities,
        line: block.span.line,
    });
    provider_ref
}
fn parse_system_one(
    cx: &mut Cx,
    block: &crate::ast::Block,
    spec: &mut Spec,
) -> Option<(String, Span)> {
    let ctx = block_ctx("system_one", None);
    let (assigns, _) = collect_body(cx, block, &["fallback", "student"], &[], &ctx);
    let mut fallback_ref = None;
    let fallback = match assigns.get("fallback") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v {
                fallback_ref = Some((s.clone(), a.span));
            }
            v
        }
        None => {
            cx.missing(block.span, "fallback", &ctx);
            None
        }
    };
    let student = assigns
        .get("student")
        .and_then(|a| static_string(cx, a, &ctx));
    spec.system_one = Some(SystemOne {
        fallback: fallback.unwrap_or_default(),
        student,
        line: block.span.line,
    });
    fallback_ref
}
fn parse_image(cx: &mut Cx, block: &crate::ast::Block, spec: &mut Spec) -> Option<(String, Span)> {
    let ctx = block_ctx("image", None);
    let (assigns, _) = collect_body(cx, block, &["provider", "generate", "vision"], &[], &ctx);
    let mut provider_ref = None;
    let provider = match assigns.get("provider") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v {
                provider_ref = Some((s.clone(), a.span));
            }
            v
        }
        None => {
            cx.missing(block.span, "provider", &ctx);
            None
        }
    };
    let generate = assigns
        .get("generate")
        .and_then(|a| static_string(cx, a, &ctx));
    let vision = assigns
        .get("vision")
        .and_then(|a| static_string(cx, a, &ctx));
    spec.image = Some(Image {
        provider: provider.unwrap_or_default(),
        generate,
        vision,
        line: block.span.line,
    });
    provider_ref
}
fn parse_api(cx: &mut Cx, block: &crate::ast::Block, spec: &mut Spec, harnesses: &[String]) {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("api", Some(&label));
    let (assigns, _) = collect_body(cx, block, &["type", "command", "url", "env"], &[], &ctx);
    let api_type = match assigns.get("type") {
        Some(a) => enum_value(cx, a, &["mcp", "http"], &ctx),
        None => {
            cx.missing(block.span, "type", &ctx);
            None
        }
    };
    let mut command: Vec<Templ> = Vec::new();
    let mut url: Option<Templ> = None;
    match api_type.as_deref() {
        Some("mcp") => {
            match assigns.get("command") {
                Some(a) => {
                    if let Some(list) = templ_list(cx, a, harnesses, &ctx) {
                        if list.is_empty() {
                            cx.invalid_value(a.value.span, "command", "Invalid value for attribute \"command\": expected a non-empty list.".to_string(), &ctx);
                        }
                        command = list;
                    }
                }
                None => {
                    cx.missing(block.span, "command", &ctx);
                }
            }
            if let Some(a) = assigns.get("url") {
                url = expr_as_templ(cx, &a.value, "url", harnesses, &ctx);
            }
        }
        Some("http") => {
            match assigns.get("url") {
                Some(a) => {
                    url = expr_as_templ(cx, &a.value, "url", harnesses, &ctx);
                }
                None => {
                    cx.missing(block.span, "url", &ctx);
                }
            }
            if let Some(a) = assigns.get("command")
                && let Some(list) = templ_list(cx, a, harnesses, &ctx)
            {
                command = list;
            }
        }
        _ => {}
    }
    cx.allow_vault = true;
    let env = assigns
        .get("env")
        .and_then(|a| map_templ(cx, a, harnesses, &ctx))
        .unwrap_or_default();
    cx.allow_vault = false;
    spec.apis.push(Api {
        name: label,
        api_type: if api_type.as_deref() == Some("http") {
            ApiType::Http
        } else {
            ApiType::Mcp
        },
        command,
        url,
        env,
        line: block.span.line,
    });
}
fn parse_open(cx: &mut Cx, block: &crate::ast::Block, harnesses: &[String], hctx: &str) -> Open {
    let ctx = format!("{hctx} > open");
    let (assigns, _) = collect_body(
        cx,
        block,
        &[
            "command",
            "cols",
            "rows",
            "cwd",
            "env",
            "title",
            "detached",
            "brief",
            "resume_log",
            "auto_rearm",
        ],
        &[],
        &ctx,
    );
    let mut command: Vec<Templ> = Vec::new();
    match assigns.get("command") {
        Some(a) => {
            if let Some(list) = templ_list(cx, a, harnesses, &ctx) {
                if list.is_empty() {
                    cx.invalid_value(
                        a.value.span,
                        "command",
                        "Invalid value for attribute \"command\": expected a non-empty list."
                            .to_string(),
                        &ctx,
                    );
                }
                command = list;
            }
        }
        None => {
            cx.missing(block.span, "command", &ctx);
        }
    }
    let cols = assigns.get("cols").and_then(|a| u16_value(cx, a, &ctx));
    let rows = assigns.get("rows").and_then(|a| u16_value(cx, a, &ctx));
    let cwd = assigns
        .get("cwd")
        .and_then(|a| expr_as_templ(cx, &a.value, "cwd", harnesses, &ctx));
    cx.allow_vault = true;
    let env = assigns
        .get("env")
        .and_then(|a| map_templ(cx, a, harnesses, &ctx))
        .unwrap_or_default();
    cx.allow_vault = false;
    let title = assigns
        .get("title")
        .and_then(|a| expr_as_templ(cx, &a.value, "title", harnesses, &ctx));
    let detached = assigns
        .get("detached")
        .and_then(|a| bool_value(cx, a, &ctx))
        .unwrap_or(false);
    let brief = assigns
        .get("brief")
        .and_then(|a| expr_as_templ(cx, &a.value, "brief", harnesses, &ctx));
    let resume_log = assigns
        .get("resume_log")
        .and_then(|a| expr_as_templ(cx, &a.value, "resume_log", harnesses, &ctx));
    let auto_rearm = assigns
        .get("auto_rearm")
        .and_then(|a| bool_value(cx, a, &ctx))
        .unwrap_or(false);
    Open {
        command,
        cols,
        rows,
        cwd,
        env,
        title,
        detached,
        brief,
        resume_log,
        auto_rearm,
    }
}
fn hook_value(
    cx: &mut Cx,
    expr: &Expr,
    key: &str,
    harnesses: &[String],
    ctx: &str,
    env_map: bool,
) -> Option<HookValue> {
    match &expr.kind {
        ExprKind::Str(_) | ExprKind::Ref(_) => {
            expr_as_templ(cx, expr, key, harnesses, ctx).map(HookValue::Text)
        }
        ExprKind::Num(n) if !env_map => Some(HookValue::Number(n.to_string())),
        ExprKind::Bool(b) if !env_map => Some(HookValue::Bool(*b)),
        ExprKind::Null if !env_map => Some(HookValue::Null),
        ExprKind::List(items) if !env_map => items
            .iter()
            .map(|item| hook_value(cx, item, key, harnesses, ctx, false))
            .collect::<Option<Vec<_>>>()
            .map(HookValue::List),
        ExprKind::Map(items) if !env_map => {
            let mut seen = HashSet::new();
            let mut result = Vec::new();
            for item in items {
                if !seen.insert(&item.key) {
                    cx.err(
                        item.span,
                        "Duplicate argument",
                        format!("The argument {:?} was already defined.", item.key),
                        Some(ctx),
                        None,
                    );
                    continue;
                }
                if let Some(value) = hook_value(cx, &item.value, &item.key, harnesses, ctx, false) {
                    result.push((item.key.clone(), value));
                }
            }
            Some(HookValue::Map(result))
        }
        _ => {
            cx.type_err(
                expr.span,
                key,
                if env_map { "a string" } else { "a value" },
                ctx,
            );
            None
        }
    }
}

fn parse_hook(
    cx: &mut Cx,
    block: &crate::ast::Block,
    harnesses: &[String],
    hctx: &str,
) -> LifecycleHook {
    let ctx = format!("{hctx} > {}", block.kind);
    let mut steps = Vec::new();
    if block.label.is_some() {
        cx.err(
            block.span,
            "Unexpected label",
            format!("The {} hook does not take a label.", block.kind),
            Some(&ctx),
            None,
        );
    }
    for item in &block.body {
        let Stmt::Block(step) = item else {
            let Stmt::Assign(a) = item else {
                unreachable!()
            };
            cx.unsupported(a.span, &a.key, &[], &ctx);
            continue;
        };
        if !["alloc", "run", "send", "signal", "relation", "release"].contains(&step.kind.as_str())
        {
            cx.err(
                step.span,
                "Unknown hook step",
                format!("A hook step named {:?} is not supported.", step.kind),
                Some(&ctx),
                None,
            );
            continue;
        }
        let mut attributes = Vec::new();
        let mut seen = HashSet::new();
        for item in &step.body {
            let Stmt::Assign(a) = item else {
                let Stmt::Block(b) = item else { unreachable!() };
                cx.err(
                    b.span,
                    "Unsupported block",
                    format!(
                        "A nested block named {:?} is not supported in a hook step.",
                        b.kind
                    ),
                    Some(&ctx),
                    None,
                );
                continue;
            };
            if !seen.insert(&a.key) {
                cx.err(
                    a.span,
                    "Duplicate argument",
                    format!("The argument {:?} was already defined.", a.key),
                    Some(&ctx),
                    None,
                );
                continue;
            }
            // Vault values are only permitted in an environment map, never in an argv-like attribute.
            let value = if a.key == "env" {
                if let ExprKind::Map(items) = &a.value.kind {
                    let mut env = Vec::new();
                    let mut env_keys = HashSet::new();
                    for item in items {
                        if !env_keys.insert(&item.key) {
                            cx.err(
                                item.span,
                                "Duplicate argument",
                                format!("The argument {:?} was already defined.", item.key),
                                Some(&ctx),
                                None,
                            );
                            continue;
                        }
                        cx.allow_vault = true;
                        let value = hook_value(cx, &item.value, &item.key, harnesses, &ctx, true);
                        cx.allow_vault = false;
                        if let Some(value) = value {
                            env.push((item.key.clone(), value));
                        }
                    }
                    Some(HookValue::Map(env))
                } else {
                    // alloc's env attribute names the port variable, rather than providing a map.
                    hook_value(cx, &a.value, &a.key, harnesses, &ctx, false)
                }
            } else {
                hook_value(cx, &a.value, &a.key, harnesses, &ctx, false)
            };
            if let Some(value) = value {
                attributes.push((a.key.clone(), value));
            }
        }
        steps.push(LifecycleStep {
            kind: step.kind.clone(),
            label: step.label.clone(),
            attributes,
            line: step.span.line,
        });
    }
    LifecycleHook {
        name: block.kind.clone(),
        steps,
        line: block.span.line,
    }
}

fn parse_harness(
    cx: &mut Cx,
    block: &crate::ast::Block,
    spec: &mut Spec,
    harnesses: &[String],
) -> Option<HarnessRefs> {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("harness", Some(&label));
    let (assigns, nested) = collect_body(
        cx,
        block,
        &[
            "kind",
            "role",
            "parent",
            "model",
            "tools",
            "complexity",
            "owns",
            "done_when",
        ],
        &["open", "setup", "mount", "unmount"],
        &ctx,
    );
    let kind = match assigns.get("kind") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v
                && s != "h1"
            {
                cx.invalid_value(
                    a.value.span,
                    "kind",
                    format!("Invalid value for attribute \"kind\": expected \"h1\", got \"{s}\"."),
                    &ctx,
                );
            }
            v
        }
        None => {
            cx.missing(block.span, "kind", &ctx);
            None
        }
    };
    let role = match assigns.get("role") {
        Some(a) => static_string(cx, a, &ctx),
        None => {
            cx.missing(block.span, "role", &ctx);
            None
        }
    };
    let mut parent_ref = None;
    let parent = match assigns.get("parent") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v {
                parent_ref = Some((s.clone(), a.span));
            }
            v
        }
        None => None,
    };
    let mut model_raw = None;
    let model_str = match assigns.get("model") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v {
                model_raw = Some((s.clone(), a.span));
            }
            v
        }
        None => None,
    };
    let model = match model_str.as_deref() {
        Some("system-one") | None => ModelRef::SystemOne,
        Some(other) => ModelRef::Catalog(other.to_string()),
    };
    let mut tools_refs: Vec<(String, Span)> = Vec::new();
    let tools = match assigns.get("tools") {
        Some(a) => {
            let v = string_list(cx, a, &ctx).unwrap_or_default();
            for t in &v {
                tools_refs.push((t.clone(), a.span));
            }
            v
        }
        None => Vec::new(),
    };
    let owns = assigns
        .get("owns")
        .and_then(|a| string_list(cx, a, &ctx))
        .unwrap_or_default();
    let done_when = assigns
        .get("done_when")
        .and_then(|a| static_string(cx, a, &ctx));
    let complexity = assigns
        .get("complexity")
        .and_then(|a| enum_value(cx, a, &["low", "medium", "high"], &ctx))
        .map(|s| match s.as_str() {
            "low" => Complexity::Low,
            "medium" => Complexity::Medium,
            _ => Complexity::High,
        });
    let mut open = None;
    let mut hooks = Vec::new();
    let mut seen = HashSet::new();
    for part in nested {
        if !seen.insert(part.kind.as_str()) {
            cx.err(
                part.span,
                "Duplicate block",
                format!("Only one {:?} block is allowed.", part.kind),
                Some(&ctx),
                None,
            );
        } else if part.kind == "open" {
            open = Some(parse_open(cx, part, harnesses, &ctx));
        } else {
            hooks.push(parse_hook(cx, part, harnesses, &ctx));
        }
    }
    let open = open.unwrap_or_else(|| {
        cx.missing(block.span, "open", &ctx);
        Open::default()
    });
    spec.harnesses.push(Harness {
        name: label.clone(),
        kind: kind.unwrap_or_default(),
        role: role.unwrap_or_default(),
        parent,
        model,
        tools,
        complexity,
        open,
        hooks,
        owns,
        done_when,
        line: block.span.line,
    });
    Some((label, parent_ref, model_raw, tools_refs, block.span))
}
fn parse_team(cx: &mut Cx, block: &crate::ast::Block, spec: &mut Spec) -> Option<TeamRefs> {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("team", Some(&label));
    let (assigns, _) = collect_body(cx, block, &["root", "members", "graph"], &[], &ctx);
    let mut root_ref = None;
    let root = match assigns.get("root") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v {
                root_ref = Some((s.clone(), a.span));
            }
            v
        }
        None => {
            cx.missing(block.span, "root", &ctx);
            None
        }
    };
    let mut member_refs: Vec<(String, Span)> = Vec::new();
    let members = match assigns.get("members") {
        Some(a) => {
            let v = string_list(cx, a, &ctx).unwrap_or_default();
            for m in &v {
                member_refs.push((m.clone(), a.span));
            }
            v
        }
        None => Vec::new(),
    };
    let graph = assigns
        .get("graph")
        .and_then(|a| bool_value(cx, a, &ctx))
        .unwrap_or(true);
    spec.teams.push(Team {
        name: label.clone(),
        root: root.unwrap_or_default(),
        members,
        graph,
        line: block.span.line,
    });
    root_ref.map(|r| (label, r, member_refs))
}
fn parse_workflow(
    cx: &mut Cx,
    block: &crate::ast::Block,
    spec: &mut Spec,
) -> Option<(String, (String, Span))> {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("workflow", Some(&label));
    let (assigns, _) = collect_body(cx, block, &["team", "steps"], &[], &ctx);
    let mut team_ref = None;
    let team = match assigns.get("team") {
        Some(a) => {
            let v = static_string(cx, a, &ctx);
            if let Some(s) = &v {
                team_ref = Some((s.clone(), a.span));
            }
            v
        }
        None => {
            cx.missing(block.span, "team", &ctx);
            None
        }
    };
    let steps = match assigns.get("steps") {
        Some(a) => string_list(cx, a, &ctx).unwrap_or_default(),
        None => {
            cx.missing(block.span, "steps", &ctx);
            Vec::new()
        }
    };
    spec.workflows.push(Workflow {
        name: label.clone(),
        team: team.unwrap_or_default(),
        steps,
        line: block.span.line,
    });
    team_ref.map(|r| (label, r))
}
fn parse_output(cx: &mut Cx, block: &crate::ast::Block, spec: &mut Spec, harnesses: &[String]) {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("output", Some(&label));
    let (assigns, _) = collect_body(cx, block, &["value", "description"], &[], &ctx);
    let value = match assigns.get("value") {
        Some(a) => match &a.value.kind {
            ExprKind::Str(_) | ExprKind::Ref(_) => {
                expr_as_templ(cx, &a.value, "value", harnesses, &ctx)
            }
            _ => match json_value(cx, &a.value, "value", &ctx) {
                Some(v) if v.is_number() || v.is_boolean() => {
                    Some(crate::spec::Templ::lit(&v.to_string()))
                }
                Some(_) => {
                    cx.type_err(
                        a.value.span,
                        "value",
                        "a string, number, bool or reference",
                        &ctx,
                    );
                    None
                }
                None => None,
            },
        },
        None => {
            cx.missing(block.span, "value", &ctx);
            None
        }
    };
    let description = assigns
        .get("description")
        .and_then(|a| static_string(cx, a, &ctx));
    spec.outputs.push(crate::spec::Output {
        name: label.clone(),
        value: value.unwrap_or_default(),
        description,
        line: block.span.line,
    });
}

fn str_expr(text: &str, span: Span) -> Expr {
    Expr {
        kind: ExprKind::Str(vec![StrPart::Lit(text.to_owned())]),
        span,
    }
}

fn plain_assign(key: &str, value: Expr, span: Span) -> Stmt {
    Stmt::Assign(crate::ast::Assign {
        key: key.to_owned(),
        value,
        span,
        leading: Vec::new(),
        trailing: None,
    })
}

/// A pool member is a harness cut from the pool's prototype.
fn synth_member(block: &crate::ast::Block, pool: &Pool, i: u32) -> crate::ast::Block {
    let mut body = vec![plain_assign(
        "prototype",
        str_expr(&pool.prototype, block.span),
        block.span,
    )];
    if let Some(p) = &pool.parent {
        body.push(plain_assign("parent", str_expr(p, block.span), block.span));
    }
    crate::ast::Block {
        kind: "harness".to_owned(),
        label: Some(format!("{}-{i}", pool.name)),
        body,
        span: block.span,
        leading: Vec::new(),
        trailing: None,
    }
}

/// Resolve every prototype's `extends` chain into one block without `extends`. Chains are walked
/// in a loop, never recursed into, and each prototype is folded once: a 1000-link chain costs
/// 1000 merges. A child's keys override its parent's, `open` merges key by key, and a child's
/// lifecycle hook replaces the parent's hook of the same name. An unknown target or a cycle is an
/// error that names the path; the prototype then keeps only its own keys.
fn flatten_prototypes(
    cx: &mut Cx,
    raw: &HashMap<String, &crate::ast::Block>,
) -> HashMap<String, crate::ast::Block> {
    let mut parent: HashMap<&str, (String, Span)> = HashMap::new();
    let mut own: HashMap<&str, crate::ast::Block> = HashMap::new();
    let mut names: Vec<&str> = raw.keys().map(String::as_str).collect();
    names.sort_unstable();
    for name in &names {
        let block = raw[*name];
        let ctx = block_ctx("prototype", Some(name));
        let mut body = Vec::new();
        for st in &block.body {
            match st {
                Stmt::Assign(a) if a.key == "extends" => {
                    if let Some(v) = static_string(cx, a, &ctx) {
                        parent.insert(name, (v, a.span));
                    }
                }
                other => body.push(other.clone()),
            }
        }
        own.insert(
            name,
            crate::ast::Block {
                body,
                ..(*block).clone()
            },
        );
    }
    let mut flat: HashMap<String, crate::ast::Block> = HashMap::new();
    for name in names {
        if flat.contains_key(name) {
            continue;
        }
        // Walk up until a resolved prototype, a root, an unknown target or a cycle.
        let mut chain: Vec<&str> = vec![name];
        let mut base: Option<crate::ast::Block> = None;
        loop {
            let cur = *chain.last().unwrap_or(&name);
            let Some((target, span)) = parent.get(cur) else {
                break;
            };
            let ctx = block_ctx("prototype", Some(cur));
            if let Some(done) = flat.get(target) {
                base = Some(done.clone());
                break;
            }
            if let Some(start) = chain.iter().position(|n| n == target) {
                let mut cycle: Vec<&str> = chain[start..].to_vec();
                cycle.push(target);
                cx.err(
                    *span,
                    "Cycle detected",
                    format!(
                        "The extends chain of prototype \"{cur}\" contains a cycle: {}.",
                        cycle.join(" -> ")
                    ),
                    Some(&ctx),
                    None,
                );
                // Resolve the cycle members on their own keys so later errors stay quiet.
                for n in chain.drain(start..) {
                    flat.insert(n.to_string(), own[n].clone());
                }
                base = chain
                    .last()
                    .and_then(|n| parent.get(n))
                    .and_then(|(t, _)| flat.get(t))
                    .cloned();
                break;
            }
            match raw.get_key_value(target.as_str()) {
                Some((key, _)) => chain.push(key.as_str()),
                None => {
                    let cands: Vec<String> = raw.keys().cloned().collect();
                    cx.unknown_ref(
                        *span,
                        format!(
                            "The prototype \"{cur}\" extends an unknown prototype \"{target}\"."
                        ),
                        target,
                        &cands,
                        &ctx,
                    );
                    break;
                }
            }
        }
        while let Some(n) = chain.pop() {
            let merged = match base.take() {
                Some(b) => merge_prototype(&own[n], &b),
                None => own[n].clone(),
            };
            flat.insert(n.to_string(), merged.clone());
            base = Some(merged);
        }
    }
    flat
}

/// One `extends` link: the child's keys and hooks win, `open` merges key by key.
fn merge_prototype(child: &crate::ast::Block, base: &crate::ast::Block) -> crate::ast::Block {
    let keys = |b: &crate::ast::Block| -> HashSet<String> {
        b.body
            .iter()
            .filter_map(|x| match x {
                Stmt::Assign(a) => Some(a.key.clone()),
                _ => None,
            })
            .collect()
    };
    let own_keys = keys(child);
    let own_open = child.body.iter().find_map(|st| match st {
        Stmt::Block(b) if b.kind == "open" => Some(b),
        _ => None,
    });
    let mut body: Vec<Stmt> = Vec::new();
    for st in &base.body {
        match st {
            Stmt::Assign(a) if !own_keys.contains(&a.key) => body.push(st.clone()),
            Stmt::Block(b) if b.kind == "open" => {
                let mut merged = b.clone();
                if let Some(o) = own_open {
                    let over = keys(o);
                    merged.body.retain(|x| match x {
                        Stmt::Assign(a) => !over.contains(&a.key),
                        _ => true,
                    });
                    merged.body.extend(o.body.iter().cloned());
                }
                body.push(Stmt::Block(merged));
            }
            Stmt::Block(b)
                if !child
                    .body
                    .iter()
                    .any(|s| matches!(s, Stmt::Block(o) if o.kind == b.kind)) =>
            {
                body.push(st.clone());
            }
            _ => {}
        }
    }
    let base_has_open = body
        .iter()
        .any(|s| matches!(s, Stmt::Block(b) if b.kind == "open"));
    for st in &child.body {
        match st {
            Stmt::Block(b) if b.kind == "open" && base_has_open => {}
            _ => body.push(st.clone()),
        }
    }
    crate::ast::Block {
        body,
        ..child.clone()
    }
}

/// Fold `prototype` into a harness block: the prototype's keys fill what the harness leaves out
/// (`open` merges key by key), then `prototype`, `can_ask` and `can_use` are stripped so the ordinary
/// harness parser sees a complete block. `can_ask` names go to `asks`, `can_use` names to `uses`.
fn effective_harness(
    cx: &mut Cx,
    block: &crate::ast::Block,
    protos: &HashMap<String, &crate::ast::Block>,
    asks: &mut Vec<(String, StrRef)>,
    uses: &mut Vec<(String, StrRef)>,
) -> crate::ast::Block {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("harness", Some(&label));
    let mut own: Vec<Stmt> = Vec::new();
    let mut proto_name: Option<StrRef> = None;
    let mut own_has_ask = false;
    let mut own_has_use = false;
    for st in &block.body {
        match st {
            Stmt::Assign(a) if a.key == "prototype" => {
                if let Some(v) = static_string(cx, a, &ctx) {
                    proto_name = Some((v, a.span));
                }
            }
            Stmt::Assign(a) if a.key == "can_ask" => {
                own_has_ask = true;
                for d in string_list(cx, a, &ctx).unwrap_or_default() {
                    asks.push((label.clone(), (d, a.span)));
                }
            }
            Stmt::Assign(a) if a.key == "can_use" => {
                own_has_use = true;
                for s in string_list(cx, a, &ctx).unwrap_or_default() {
                    uses.push((label.clone(), (s, a.span)));
                }
            }
            other => own.push(other.clone()),
        }
    }
    let Some((pname, pspan)) = proto_name else {
        return crate::ast::Block {
            body: own,
            ..block.clone()
        };
    };
    let Some(proto) = protos.get(&pname) else {
        let cands: Vec<String> = protos.keys().cloned().collect();
        cx.unknown_ref(
            pspan,
            format!("The harness \"{label}\" refers to an unknown prototype \"{pname}\"."),
            &pname,
            &cands,
            &ctx,
        );
        return crate::ast::Block {
            body: own,
            ..block.clone()
        };
    };
    let own_keys: HashSet<String> = own
        .iter()
        .filter_map(|st| match st {
            Stmt::Assign(a) => Some(a.key.clone()),
            _ => None,
        })
        .collect();
    let own_open: Option<&crate::ast::Block> = own.iter().find_map(|st| match st {
        Stmt::Block(b) if b.kind == "open" => Some(b),
        _ => None,
    });
    let mut body: Vec<Stmt> = Vec::new();
    for st in &proto.body {
        match st {
            Stmt::Assign(a) if a.key == "can_ask" => {
                if !own_has_ask {
                    for d in string_list(cx, a, &ctx).unwrap_or_default() {
                        asks.push((label.clone(), (d, a.span)));
                    }
                }
            }
            Stmt::Assign(a) if a.key == "can_use" => {
                if !own_has_use {
                    for s in string_list(cx, a, &ctx).unwrap_or_default() {
                        uses.push((label.clone(), (s, a.span)));
                    }
                }
            }
            Stmt::Assign(a) if !own_keys.contains(&a.key) => body.push(st.clone()),
            Stmt::Block(b) if ["setup", "mount", "unmount"].contains(&b.kind.as_str()) => {
                if !own
                    .iter()
                    .any(|s| matches!(s, Stmt::Block(o) if o.kind == b.kind))
                {
                    body.push(st.clone());
                }
            }
            Stmt::Block(b) if b.kind == "open" => {
                let mut merged = b.clone();
                if let Some(o) = own_open {
                    let over: HashSet<String> = o
                        .body
                        .iter()
                        .filter_map(|x| match x {
                            Stmt::Assign(a) => Some(a.key.clone()),
                            _ => None,
                        })
                        .collect();
                    merged.body.retain(|x| match x {
                        Stmt::Assign(a) => !over.contains(&a.key),
                        _ => true,
                    });
                    merged.body.extend(o.body.iter().cloned());
                }
                body.push(Stmt::Block(merged));
            }
            _ => {}
        }
    }
    for st in own {
        match &st {
            Stmt::Block(b) if b.kind == "open" => {}
            _ => body.push(st),
        }
    }
    crate::ast::Block {
        body,
        ..block.clone()
    }
}

type PoolRefs = (Option<StrRef>, Option<StrRef>);

/// Largest token limit accepted; far below where an `f64` stops holding whole numbers.
const MAX_TOKEN_LIMIT: f64 = 1e12;

/// A token limit: a whole number from 1 to [`MAX_TOKEN_LIMIT`]. `uint_value` stops at 1000, which
/// is too small for tokens.
fn token_limit_value(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<u64> {
    match &a.value.kind {
        ExprKind::Num(v) if v.fract() == 0.0 && *v >= 1.0 && *v <= MAX_TOKEN_LIMIT => {
            Some(*v as u64)
        }
        ExprKind::Num(v) => {
            cx.invalid_value(
                a.value.span,
                &a.key,
                format!("Invalid value for attribute \"{}\": expected a whole number from 1 to 1000000000000, got {v}.", a.key),
                ctx,
            );
            None
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a number", ctx);
            None
        }
    }
}

fn uint_value(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<u32> {
    match &a.value.kind {
        ExprKind::Num(v) if v.fract() == 0.0 && *v >= 0.0 && *v <= 1000.0 => Some(*v as u32),
        ExprKind::Num(v) => {
            cx.invalid_value(a.value.span, &a.key, format!("Invalid value for attribute \"{}\": expected an integer between 0 and 1000, got {v}.", a.key), ctx);
            None
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a number", ctx);
            None
        }
    }
}

fn u64_value(cx: &mut Cx, a: &crate::ast::Assign, ctx: &str) -> Option<u64> {
    match &a.value.kind {
        ExprKind::Num(v) if v.fract() == 0.0 && *v >= 0.0 && *v <= 9007199254740991.0 => {
            Some(*v as u64)
        }
        ExprKind::Num(v) => {
            cx.invalid_value(
                a.value.span,
                &a.key,
                format!(
                    "Invalid value for attribute \"{}\": expected a non-negative integer, got {v}.",
                    a.key
                ),
                ctx,
            );
            None
        }
        _ => {
            cx.type_err(a.value.span, &a.key, "a number", ctx);
            None
        }
    }
}

fn parse_pool(cx: &mut Cx, block: &crate::ast::Block) -> Option<(Pool, PoolRefs)> {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("pool", Some(&label));
    let (assigns, _) = collect_body(
        cx,
        block,
        &[
            "prototype",
            "parent",
            "min",
            "max",
            "idle_ttl",
            "facility",
            "rally",
            "quota",
            "zone",
            "constraints",
        ],
        &[],
        &ctx,
    );
    let proto = assigns
        .get("prototype")
        .and_then(|a| static_string(cx, a, &ctx).map(|v| (v, a.span)));
    if proto.is_none() && !assigns.contains_key("prototype") {
        cx.missing(block.span, "prototype", &ctx);
    }
    let parent = assigns
        .get("parent")
        .and_then(|a| static_string(cx, a, &ctx).map(|v| (v, a.span)));
    let min = assigns
        .get("min")
        .and_then(|a| uint_value(cx, a, &ctx))
        .unwrap_or(1);
    let max = assigns.get("max").and_then(|a| uint_value(cx, a, &ctx));
    if let Some(m) = max
        && m < min
    {
        cx.err(
            block.span,
            "Invalid value",
            format!("The pool \"{label}\" has max {m} below min {min}."),
            Some(&ctx),
            None,
        );
    }
    let idle_ttl = assigns
        .get("idle_ttl")
        .and_then(|a| static_string(cx, a, &ctx));
    let facility = assigns
        .get("facility")
        .and_then(|a| static_string(cx, a, &ctx));
    let rally = assigns
        .get("rally")
        .and_then(|a| static_string(cx, a, &ctx));
    let quota = assigns
        .get("quota")
        .and_then(|a| static_string(cx, a, &ctx));
    let zone = assigns.get("zone").and_then(|a| static_string(cx, a, &ctx));
    let constraints = assigns
        .get("constraints")
        .and_then(|a| json_value(cx, &a.value, "constraints", &ctx))
        .unwrap_or(serde_json::Value::Null);
    let pool = Pool {
        name: label,
        prototype: proto.as_ref().map(|p| p.0.clone()).unwrap_or_default(),
        parent: parent.as_ref().map(|p| p.0.clone()),
        min,
        max,
        idle_ttl,
        facility,
        rally,
        quota,
        zone,
        constraints,
        line: block.span.line,
    };
    Some((pool, (proto, parent)))
}

fn parse_decision(cx: &mut Cx, block: &crate::ast::Block) -> Option<(Decision, PoolRefs)> {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx("decision", Some(&label));
    let (assigns, _) = collect_body(
        cx,
        block,
        &["pool", "model", "input", "output", "constraints"],
        &[],
        &ctx,
    );
    let pool = assigns
        .get("pool")
        .and_then(|a| static_string(cx, a, &ctx).map(|v| (v, a.span)));
    let model = assigns
        .get("model")
        .and_then(|a| static_string(cx, a, &ctx).map(|v| (v, a.span)));
    let val = |k: &str, cx: &mut Cx| {
        assigns
            .get(k)
            .and_then(|a| json_value(cx, &a.value, k, &ctx))
            .unwrap_or(serde_json::Value::Null)
    };
    let d = Decision {
        name: label,
        pool: pool.as_ref().map(|p| p.0.clone()),
        model: model.as_ref().map(|p| p.0.clone()),
        input: val("input", cx),
        output: val("output", cx),
        constraints: val("constraints", cx),
        line: block.span.line,
    };
    Some((d, (pool, model)))
}
fn parse_service(cx: &mut Cx, block: &crate::ast::Block, kind: &str) -> Option<Service> {
    let label = block.label.clone().unwrap_or_default();
    let ctx = block_ctx(kind, Some(&label));
    let (assigns, _) = collect_body(
        cx,
        block,
        &[
            "command",
            "cwd",
            "env",
            "singleton",
            "restart",
            "max_restarts",
            "backoff_ms",
            "health",
            "health_interval_ms",
        ],
        &[],
        &ctx,
    );
    let mut command: Vec<String> = Vec::new();
    match assigns.get("command") {
        Some(a) => {
            let v = match &a.value.kind {
                ExprKind::Str(_) => static_string(cx, a, &ctx).map(|s| vec![s]),
                ExprKind::List(_) => string_list(cx, a, &ctx),
                _ => {
                    cx.type_err(
                        a.value.span,
                        "command",
                        "a string or a list of strings",
                        &ctx,
                    );
                    None
                }
            };
            match v {
                Some(list) if !list.is_empty() => command = list,
                Some(_) => cx.invalid_value(
                    a.value.span,
                    "command",
                    "Invalid value for attribute \"command\": expected a non-empty list."
                        .to_string(),
                    &ctx,
                ),
                None => {}
            }
        }
        None => cx.missing(block.span, "command", &ctx),
    }
    let cwd = assigns.get("cwd").and_then(|a| static_string(cx, a, &ctx));
    let mut env: Vec<(String, String)> = Vec::new();
    if let Some(a) = assigns.get("env") {
        match &a.value.kind {
            ExprKind::Map(entries) => {
                for e in entries {
                    if env.iter().any(|(k, _)| *k == e.key) {
                        cx.err(
                            e.span,
                            "Duplicate argument",
                            format!("The env var \"{}\" was already defined.", e.key),
                            Some(&ctx),
                            None,
                        );
                        continue;
                    }
                    if let Some(v) = static_string(cx, e, &ctx) {
                        env.push((e.key.clone(), v));
                    }
                }
            }
            _ => cx.type_err(a.value.span, "env", "a map", &ctx),
        }
    }
    let singleton = assigns
        .get("singleton")
        .and_then(|a| bool_value(cx, a, &ctx))
        .unwrap_or(false);
    let restart = assigns
        .get("restart")
        .and_then(|a| static_string(cx, a, &ctx))
        .unwrap_or_else(|| "never".to_string());
    if !matches!(restart.as_str(), "never" | "on-failure" | "always") {
        let span = assigns
            .get("restart")
            .map(|a| a.value.span)
            .unwrap_or(block.span);
        cx.err(
            span,
            "Invalid value",
            format!("The service \"{label}\" has an unknown restart \"{restart}\": expected \"never\", \"on-failure\" or \"always\"."),
            Some(&ctx),
            None,
        );
    }
    let max_restarts = assigns
        .get("max_restarts")
        .and_then(|a| uint_value(cx, a, &ctx));
    let backoff_ms = assigns
        .get("backoff_ms")
        .and_then(|a| u64_value(cx, a, &ctx));
    let health = assigns
        .get("health")
        .and_then(|a| static_string(cx, a, &ctx));
    if let Some(h) = &health
        && !(h.starts_with("http://") || h.starts_with("https://") || h.starts_with("tcp:"))
    {
        let span = assigns
            .get("health")
            .map(|a| a.value.span)
            .unwrap_or(block.span);
        cx.err(
            span,
            "Invalid value",
            format!("The service \"{label}\" has an invalid health \"{h}\": expected an http://, https:// or tcp: address."),
            Some(&ctx),
            None,
        );
    }
    let health_interval_ms = assigns
        .get("health_interval_ms")
        .and_then(|a| u64_value(cx, a, &ctx));
    Some(Service {
        name: label,
        command,
        cwd,
        env,
        singleton,
        restart,
        max_restarts,
        backoff_ms,
        health,
        health_interval_ms,
        line: block.span.line,
    })
}

// MARKER_PARSERS
