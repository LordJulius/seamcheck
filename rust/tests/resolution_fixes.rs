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

#[test]
fn cpp_multifile_class_resolves_sibling_methods_exact() {
    let (_d, g) = load(&[
        (
            "src/Client.h",
            "class Client {\npublic:\n  void api();\n  void extra();\n};\n",
        ),
        (
            "src/Client.cpp",
            "#include \"Client.h\"\nvoid Client::api() {}\n",
        ),
        (
            "src/ClientExtra.cpp",
            "#include \"Client.h\"\nvoid Client::extra() {\n  api();\n}\n",
        ),
    ]);
    let es = g.edges.get("src/ClientExtra.Client.extra").cloned().unwrap_or_default();
    assert_eq!(es, vec![("src/Client.api".to_string(), 3, true)], "multi-file C++ class method must be exact: {es:?}");
}

#[test]
fn rust_external_imported_type_shadows_unrelated_project_struct() {
    let (_d, g) = load(&[
        ("src/map.rs", "pub struct Map;\nimpl Map { pub fn get(&self, _k: &str) {} }\n"),
        (
            "src/ecalc.rs",
            "use serde_json::{Map, Value};\npub fn field(inputs: &Map<String, Value>, k: &str) -> Option<&Value> {\n    inputs.get(k)\n}\n",
        ),
    ]);
    let es = g.edges.get("src/ecalc.field").cloned().unwrap_or_default();
    assert!(es.is_empty(), "use serde_json::Map must not resolve to unrelated src/map.rs Map: {es:?}");
}

#[test]
fn kotlin_explicit_extension_import_and_computed_getter_and_ext_receiver() {
    let (_d, g) = load(&[
        ("app/util/JsonExt.kt", "package app.util\nimport org.json.JSONObject\nfun JSONObject.text(k: String): String = \"\"\n"),
        ("app/other/OtherExt.kt", "package app.other\nimport org.json.JSONObject\nfun JSONObject.text(k: String): String = \"\"\n"),
        ("app/Exec.kt", "package app\nclass DeviceExec { fun execute() {} }\nclass Gate { fun update() {} }\n"),
        (
            "app/Client.kt",
            "package app\nimport okhttp3.OkHttpClient\nimport kotlinx.coroutines.flow.MutableStateFlow\nclass HubClient { fun httpClient(): OkHttpClient = OkHttpClient() }\nclass Vm { val state: MutableStateFlow<Int> = MutableStateFlow(0) }\n",
        ),
        (
            "app/Use.kt",
            "package app.use\nimport org.json.JSONObject\nimport app.HubClient\nimport app.Vm\nimport app.util.text\nclass Sync(private val hub: HubClient) {\n  private val http get() = hub.httpClient()\n  fun fetch() { http.newCall(req).execute() }\n  fun read(row: JSONObject) { row.text(\"a\") }\n}\nfun Vm.bump() { state.update { it + 1 } }\n",
        ),
    ]);
    let read_es = g.edges.get("app/Use.Sync.read").cloned().unwrap_or_default();
    assert_eq!(read_es, vec![("app/util/JsonExt.text".to_string(), 9, true)], "explicitly imported Kotlin extension must be exact: {read_es:?}");
    let fetch_es = g.edges.get("app/Use.Sync.fetch").cloned().unwrap_or_default();
    assert!(!fetch_es.iter().any(|(t, _, _)| t.ends_with(".execute")), "computed getter http must be OkHttpClient (ext): {fetch_es:?}");
    let bump_es = g.edges.get("app/Use.bump").cloned().unwrap_or_default();
    assert!(!bump_es.iter().any(|(t, _, _)| t.ends_with(".update")), "Vm.bump extension must resolve Vm.state as MutableStateFlow (ext): {bump_es:?}");
}

#[test]
fn ts_array_hof_callback_and_zustand_get_state() {
    let (_d, g) = load(&[
        (
            "src/mapper.ts",
            "export const mapperClient = {\n  map: (id: number) => id,\n};\n",
        ),
        (
            "src/store.ts",
            "import { create } from \"zustand\";\nexport const usePanelStore = create((set) => ({\n  applyOp: (x: number) => x,\n}));\n",
        ),
        (
            "src/jotaiStore.ts",
            "import { createStore } from \"jotai\";\nexport const jotaiStore = createStore();\nexport const cache = { set: (k: string, v: number) => v };\n",
        ),
        (
            "src/use.ts",
            "import { usePanelStore } from \"./store\";\nimport { jotaiStore } from \"./jotaiStore\";\nexport function run(xs: any) {\n  const ys = xs.map((x: any) => x + 1);\n  usePanelStore.getState().applyOp(1);\n  jotaiStore.set(\"a\", 1);\n  return ys;\n}\n",
        ),
    ]);
    let es = g.edges.get("src/use.run").cloned().unwrap_or_default();
    assert!(!es.iter().any(|(t, _, _)| t.ends_with(".map")), "xs.map((x) => ...) must not guess mapperClient.map: {es:?}");
    assert!(!es.iter().any(|(t, _, _)| t.ends_with(".set")), "jotai createStore().set must stay external, not guess cache.set: {es:?}");
    assert!(es.contains(&("src/store.applyOp".to_string(), 5, true)), "usePanelStore.getState().applyOp must be exact: {es:?}");
}

#[test]
fn cargo_toml_array_before_name_and_rust_let_some_and_closure_typing() {
    let (_d, g) = load(&[
        (
            "Cargo.toml",
            "[package]\nauthors = [\"Someone <a@b.c>\"]\nname = \"mycrate\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde_json = \"1\"\n",
        ),
        (
            "src/lib.rs",
            "pub mod palette;\npub mod astro;\npub use astro::Astro;\n",
        ),
        (
            "src/palette.rs",
            "pub struct Palette;\nimpl Palette { pub fn get(&self, _k: &str) -> i32 { 0 } }\n",
        ),
        (
            "src/astro.rs",
            "use serde_json::Value;\npub struct Event { pub id: String }\npub struct Astro { pub events: Vec<Event> }\nimpl Astro { pub fn panel(&self) -> &Astro { self } }\npub fn parse(_v: &Value) -> Option<Astro> { None }\npub fn use_all(hit: &mut Value, places: &[Value]) {\n    let Some(detail) = hit.get_mut(\"setting\").and_then(Value::as_object_mut) else { return };\n    let _ = detail.get(\"control\");\n    let Some(a) = hit.get(\"astro\").and_then(parse) else { return };\n    let _ = a.panel().events.get(0);\n    let one = |o: &Value| { let _ = o.get(\"op\"); };\n    let _ = one(hit);\n    for p in places.iter().take(2) {\n        let _ = p.get(\"lat\");\n    }\n}\n",
        ),
        (
            "examples/demo.rs",
            "use mycrate::Astro;\npub fn run(a: &Astro) {\n    let _ = a.panel();\n}\n",
        ),
    ]);
    let use_es = g.edges.get("src/astro.use_all").cloned().unwrap_or_default();
    assert!(!use_es.iter().any(|(t, _, _)| t.ends_with(".get")), "Value/Vec .get must not guess Palette.get: {use_es:?}");
    assert!(use_es.contains(&("src/astro.panel".to_string(), 10, true)), "let Some(a) = ...and_then(parse) must resolve a.panel() exact: {use_es:?}");
    let demo_es = g.edges.get("examples/demo.run").cloned().unwrap_or_default();
    assert!(demo_es.contains(&("src/astro.panel".to_string(), 3, true)), "use mycrate::Astro with authors=[...] before name must resolve exact: {demo_es:?}");
}

#[test]
fn wave3_zustand_local_getstate_arrow_this_and_jsx() {
    let (_d, g) = load(&[
        (
            "src/store.ts",
            "import { create } from \"zustand\";\nexport const useStore = create((set) => ({\n  applyOp: (x: number) => x,\n}));\nconst getState = () => useStore.getState();\n",
        ),
        (
            "src/other.ts",
            "export const other = { get: (k: number) => k, map: (x: any) => x };\n",
        ),
        (
            "src/board.ts",
            "export class Helper {}\nexport class Board {\n  private spaces = new Map<number, string>();\n  build(xs: number[]) {\n    const by = (id: number) => this.spaces.get(id)!;\n    return xs.map(String).map((x) => by(Number(x)));\n  }\n}\n",
        ),
        (
            "src/use.ts",
            "import { useStore } from \"./store\";\nexport function go() {\n  useStore.getState().applyOp(1);\n}\n",
        ),
    ]);
    let use_es = g.edges.get("src/use.go").cloned().unwrap_or_default();
    assert!(use_es.contains(&("src/store.applyOp".to_string(), 3, true)), "zustand getState() with local const getState helper must still resolve exact: {use_es:?}");
    let by_es = g.edges.get("src/board.by").cloned().unwrap_or_default();
    assert!(!by_es.iter().any(|(t, _, _)| t.ends_with(".get")), "arrow fn inside Board must capture this.spaces (Map): {by_es:?}");
    let build_es = g.edges.get("src/board.Board.build").cloned().unwrap_or_default();
    assert!(!build_es.iter().any(|(t, _, _)| t.ends_with(".map")), "xs.map(String) must not guess other.map: {build_es:?}");
}

#[test]
fn wave3_rust_multicrate_impl_cell_tuple_struct_and_channel() {
    let (_d, g) = load(&[
        ("crates/a/Cargo.toml", "[package]\nname = \"crate_a\"\nversion = \"0.1.0\"\n"),
        (
            "crates/a/src/app.rs",
            "use std::cell::Cell;\nuse std::sync::mpsc;\npub struct Stats { pub frames: Cell<u64> }\npub struct Reply(pub mpsc::Sender<i32>);\nimpl Reply { pub fn send(&self, v: i32) { let _ = self.0.send(v); } }\npub struct App { pub stats: Stats }\nimpl App { pub fn toast(&self) {} }\npub fn with_app(f: impl FnOnce(&mut App) + 'static) {}\n",
        ),
        (
            "crates/a/src/use_a.rs",
            "use std::sync::mpsc;\nuse crate::app::{App, with_app};\npub fn run(a: &App) {\n    let _ = a.stats.frames.get();\n    with_app(move |app| app.toast());\n    let (tx, _rx) = mpsc::channel();\n    let _ = tx.send(1);\n}\n",
        ),
        ("crates/b/Cargo.toml", "[package]\nname = \"crate_b\"\nversion = \"0.1.0\"\n"),
        (
            "crates/b/src/app.rs",
            "pub struct App;\nimpl App { pub fn toast(&self) {} pub fn get(&self) {} }\n",
        ),
    ]);
    let run_es = g.edges.get("crates/a/src/use_a.run").cloned().unwrap_or_default();
    assert!(!run_es.iter().any(|(t, _, _)| t.ends_with(".get")), "Cell<u64>.get() must not guess unrelated get(): {run_es:?}");
    assert!(!run_es.iter().any(|(t, _, _)| t.ends_with(".send")), "mpsc::channel() tx.send() must not guess Reply.send: {run_es:?}");
    assert!(run_es.contains(&("crates/a/src/app.toast".to_string(), 5, true)), "with_app(|app| app.toast()) must isolate crate_a::App from crate_b::App: {run_es:?}");
    let rep_es = g.edges.get("crates/a/src/app.Reply.send").cloned().unwrap_or_default();
    assert!(rep_es.is_empty(), "tuple struct self.0.send() on mpsc::Sender must stay external: {rep_es:?}");
}

#[test]
fn wave3_java_kotlin_and_cpp_qt_json() {
    let (_d, g) = load(&[
        (
            "java/Builder.java",
            "package demo;\npublic class Builder {\n  public static <T> Builder builder() { return new Builder(); }\n  public void build() {}\n}\n",
        ),
        (
            "java/Util.java",
            "package demo;\npublic class Util {\n  public static Class<?> getComponentType(Class<?> c) { return c; }\n  public static boolean[] clone(final boolean[] array) { return array != null ? array.clone() : null; }\n  public static void test(boolean[] arr) {\n    arr.getClass().getComponentType();\n    Builder.<String>builder().build();\n  }\n}\n",
        ),
        ("kt/Call.kt", "package net\ninterface Call { fun enqueue() }\n"),
        ("kt/Dns.kt", "package net\ninterface Dns { interface Call { fun enqueue() } }\n"),
        (
            "kt/Client.kt",
            "package net\nclass Client {\n  fun newCall(): Call = TODO()\n  fun go(xs: List<Int>) {\n    newCall().enqueue()\n    val o = if (xs.isEmpty()) org.json.JSONObject() else org.json.JSONObject()\n    o.put(\"k\", 1)\n    org.json.JSONArray().put(1)\n    listOf(1, 2).filter { it > 0 }\n  }\n}\n",
        ),
        ("kt/Other.kt", "package other\nclass Store { fun put(k: String, v: Int) {} fun filter() {} }\n"),
        (
            "cpp/cache.cpp",
            "class CacheItem { public: void toString() {} };\nvoid read(const QJsonObject &obj) { obj[\"k\"].toString(); }\n",
        ),
    ]);
    let jt = g.edges.get("java/Util.test").cloned().unwrap_or_default();
    assert!(!jt.iter().any(|(t, _, _)| t.ends_with(".getComponentType")), "arr.getClass().getComponentType() must stay external: {jt:?}");
    assert!(jt.contains(&("java/Builder.builder".to_string(), 7, true)), "Builder.<String>builder() must resolve exact: {jt:?}");
    let jc = g.edges.get("java/Util.clone").cloned().unwrap_or_default();
    assert!(jc.is_empty(), "boolean[] array.clone() must stay external: {jc:?}");
    let kt = g.edges.get("kt/Client.go").cloned().unwrap_or_default();
    assert!(kt.contains(&("kt/Call.enqueue".to_string(), 5, true)), "top-level net.Call must shadow unimported nested Dns.Call: {kt:?}");
    assert!(!kt.iter().any(|(t, _, _)| t.ends_with(".put") || t.ends_with(".filter")), "Kotlin JSONObject if/else, org.json.JSONArray, listOf().filter must stay external: {kt:?}");
    let cp = g.edges.get("cpp/cache.read").cloned().unwrap_or_default();
    assert!(cp.is_empty(), "QJsonObject[\"k\"].toString() must not guess CacheItem.toString: {cp:?}");
}

#[test]
fn wave4_tuple_field_ext_closure_object_store_java_class_and_private_visibility() {
    let (_d, g) = load(&[
        ("Cargo.toml", "[package]\nname = \"w4\"\nversion = \"0.1.0\"\n\n[dependencies]\nserde_json = \"1\"\n"),
        (
            "src/lib.rs",
            "use serde_json::Value;\npub struct Inner;\nimpl Inner { pub fn ping(&self) {} }\npub struct Wrap(pub Inner);\nimpl Wrap { pub fn go(&self) { self.0.ping(); } }\npub struct Palette;\nimpl Palette { pub fn get(&self, _k: &str) {} }\npub fn scan(now: &Value) {\n    let _ = now.get(\"devices\").and_then(|v| v.as_array()).and_then(|xs| xs.iter().find(|d| d.get(\"name\").is_some()));\n}\n",
        ),
        (
            "js/a.ts",
            "const store = {\n  get: (k: string) => { return localStorage.getItem(k); },\n};\nexport function readA() { return store.get(\"k\"); }\n",
        ),
        (
            "js/b.ts",
            "const store = {\n  get: (k: string) => { return sessionStorage.getItem(k); },\n};\nexport function readB() { return store.get(\"k\"); }\n",
        ),
        (
            "java/Reflect.java",
            "package demo;\npublic class Reflect {\n  public static void getDeclaredField(String s) {}\n  public static void go() { Reflect.class.getDeclaredField(\"x\"); }\n}\n",
        ),
        ("kt/Other.kt", "package other\nclass Priv { private fun num(k: String): Double = 0.0 }\nclass HasContains { fun contains(s: String): Boolean = true }\n"),
        ("kt/Schema.kt", "package viz\ntypealias ParamValues = Map<String, Any>\nfun ParamValues.num(k: String): Double = 0.0\n"),
        (
            "kt/View.kt",
            "package viz\nfun render(parts: List<String?>, q: String): Boolean {\n  val (values, _) = rememberParams()\n  values.num(\"a\")\n  return parts.any { it.orEmpty().lowercase().contains(q) }\n}\n",
        ),
    ]);
    let wrap_es = g.edges.get("src/lib.Wrap.go").cloned().unwrap_or_default();
    assert_eq!(wrap_es, vec![("src/lib.Inner.ping".to_string(), 5, true)], "Rust self.0.ping() must resolve exact through tuple struct field 0: {wrap_es:?}");
    let scan_es = g.edges.get("src/lib.scan").cloned().unwrap_or_default();
    assert!(!scan_es.iter().any(|(t, _, _)| t.ends_with(".get")), "Rust Value.as_array().iter().find(|d| d.get(...)) must stay external: {scan_es:?}");
    let js_a = g.edges.get("js/a.readA").cloned().unwrap_or_default();
    assert_eq!(js_a, vec![("js/a.get".to_string(), 4, true)], "top-level object literal store.get() must resolve exact to own file: {js_a:?}");
    let j_ref = g.edges.get("java/Reflect.go").cloned().unwrap_or_default();
    assert!(j_ref.is_empty(), "Reflect.class.getDeclaredField() must stay external: {j_ref:?}");
    let kt_v = g.edges.get("kt/View.render").cloned().unwrap_or_default();
    assert_eq!(kt_v, vec![("kt/Schema.num".to_string(), 4, true)], "Kotlin private fun in other file must be excluded and it.orEmpty().lowercase().contains() must stay external: {kt_v:?}");
}
