//! Regression tests for static call-graph precision across Kotlin, Rust, and JS/TS.

mod common;

use common::write;
use seamcheck::graph::Graph;
use seamcheck::project::Project;

fn load(files: &[(&str, &str)]) -> (tempfile::TempDir, Graph) {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), files);
    write(d.path(), &[("seamcheck.toml", "[project]\nname = \"r\"\ninclude = [\"**\"]\n")]);
    let p = Project::load(d.path(), &[]);
    let g = Graph::load(&p);
    (d, g)
}

#[test]
fn kotlin_local_nested_fn_and_data_class_copy_not_guessed() {
    let (_d, g) = load(&[
        (
            "app/Merge.kt",
            "package app\nfun merge() {\n  fun copy(vararg keys: String) {}\n  copy(\"a\")\n}\n",
        ),
        (
            "app/Vm.kt",
            "package app\ndata class UiState(val toast: String? = null)\nclass Vm {\n  fun clear(s: UiState) = s.copy(toast = null)\n}\n",
        ),
    ]);
    let es = g.edges.get("app/Vm.Vm.clear").cloned().unwrap_or_default();
    assert!(es.is_empty(), "UiState.copy must not guess nested Merge.copy: {es:?}");
}

#[test]
fn rust_option_and_then_closure_and_method_vs_free_fn() {
    let (_d, g) = load(&[
        (
            "src/data.rs",
            "pub struct Data;\nimpl Data { pub fn get(&self, _k: &str) {} }\npub fn clamp(v: f64) -> f64 { v }\n",
        ),
        (
            "src/use_it.rs",
            "pub struct Dive { pub raw: Option<serde_json::Value> }\npub fn atoms(d: &Dive) -> Option<&serde_json::Value> {\n    d.raw.as_ref().and_then(|s| s.get(\"atoms\"))\n}\npub fn vol(v: f64) -> f64 { v.clamp(0.0, 1.0) }\n",
        ),
    ]);
    let atoms_es = g.edges.get("src/use_it.atoms").cloned().unwrap_or_default();
    assert!(!atoms_es.iter().any(|(t, _, _)| t.ends_with(".get")), "Option<Value> closure must not guess Data::get: {atoms_es:?}");
    let vol_es = g.edges.get("src/use_it.vol").cloned().unwrap_or_default();
    assert!(!vol_es.iter().any(|(t, _, _)| t.ends_with(".clamp")), "dot-method v.clamp must not guess free fn clamp: {vol_es:?}");
}

#[test]
fn js_local_const_fn_and_canvas_ctx_not_guessed() {
    let (_d, g) = load(&[
        (
            "src/other.js",
            "export function X(v) { return v; }\nexport function PhotoEditor() {\n  const moveTo = (e) => e;\n  return moveTo;\n}\n",
        ),
        (
            "src/plot.js",
            "function drawPlot(ctx) {\n  const X = function(x) { return x; };\n  ctx.beginPath();\n  ctx.moveTo(X(0), 0);\n  ctx.stroke();\n}\n",
        ),
    ]);
    let es = g.edges.get("src/plot.drawPlot").cloned().unwrap_or_default();
    assert!(!es.iter().any(|(t, _, _)| t.starts_with("src/other.")), "must not guess other files: {es:?}");
    assert!(es.iter().all(|(_, _, exact)| *exact), "must have no fuzzy guesses: {es:?}");
}
