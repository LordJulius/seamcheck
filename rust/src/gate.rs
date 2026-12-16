//! The land gate (tidy.gate): rule errors anywhere, names new code may not
//! use (`[gate] forbid_added`), checks pinned to a file the change split up,
//! and, from the call graph, dead code, copies and do-nothing tests in the
//! lines the change touched (`tidy/`), plus the exactness guard's warnings.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::process::Command;

use serde_json::Value;

use crate::config::{list_or, s, Rule};
use crate::glob::{match_any, Globs};
use crate::project::{Finding, Mode, Project};
use crate::pyre::Rx;
use crate::rules::{run_rules, suppressed};

pub const DEFAULT_TESTS: &[&str] = &[
    "test/**", "tests/**", "**/test/**", "**/tests/**", "autotests/**", "**/autotests/**", "**/__tests__/**", "**/src/test/**", "**/src/androidTest/**",
    "**/*.test.*", "**/*.spec.*", "**/*_test.*", "**/test_*.py", "**/*Test.kt", "**/*Test.java", "**/*_spec.rb",
    "**/spec/**/*.rb", "**/test_*.rb", "Tests/**", "**/Tests/**", "**/*Tests.swift", "**/*Tests.kt", "**/*Tests.java",
    "**/*.Tests/**", "**/*.Specs/**", "**/*Tests.cs", "**/*Test.cs", "test-helpers/**", "**/test-helpers/**",
    "test_helpers/**", "**/test_helpers/**", "test-utils/**", "**/test-utils/**", "testutils/**", "**/testutils/**",
];

const MANIFESTS: &[&str] = &[
    "mix.exs", "mix.lock", "package.json", "package-lock.json", "build.gradle", "build.gradle.kts",
    "libs.versions.toml", "Cargo.toml", "Cargo.lock", "pyproject.toml", "go.mod",
];

pub type Lines = BTreeMap<String, BTreeSet<usize>>;

pub(crate) fn git(root: &std::path::Path, args: &[&str]) -> Option<String> {
    let o = Command::new("git").args(args).current_dir(root).output().ok()?;
    Some(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The files of a NUL-separated git listing (`-z`): names with spaces stay whole.
pub(crate) fn z_list(out: &str) -> Vec<String> {
    out.split('\0').filter(|l| !l.is_empty()).map(String::from).collect()
}

/// Untracked files under the project root, relative to it.
pub(crate) fn untracked(root: &std::path::Path) -> Vec<String> {
    z_list(&git(root, &["ls-files", "-z", "--others", "--exclude-standard"]).unwrap_or_default())
}

/// The path in a `--- a/...` / `+++ b/...` diff header line (`rest`: after "--- " or "+++ "), without the side
/// prefix: git ends the line with a tab when the name holds a space, and quotes a name with unusual bytes
/// ("b/caf\303\251.py"). None for /dev/null.
pub(crate) fn diff_header_path(rest: &str, side: &str) -> Option<String> {
    let rest = rest.trim_end_matches(['\t', '\r']);
    let name = if rest.starts_with('"') && rest.ends_with('"') && rest.len() >= 2 {
        unquote_c(&rest[1..rest.len() - 1])
    } else {
        rest.to_string()
    };
    name.strip_prefix(side).map(String::from)
}

/// Git's C-style quoting of a path (core.quotePath): \\ \" \t \n and octal bytes.
fn unquote_c(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'\\' && i + 1 < b.len() {
            let c = b[i + 1];
            // \ooo: three octal digits, one byte (UTF-8 names come as several of these)
            if i + 3 < b.len() && b[i + 1..i + 4].iter().all(|d| (b'0'..=b'7').contains(d)) {
                let v = (b[i + 1] - b'0') as u32 * 64 + (b[i + 2] - b'0') as u32 * 8 + (b[i + 3] - b'0') as u32;
                if v <= 255 {
                    out.push(v as u8);
                    i += 4;
                    continue;
                }
            }
            out.push(match c {
                b'n' => b'\n',
                b't' => b'\t',
                b'r' => b'\r',
                b'a' => 7,
                b'b' => 8,
                b'f' => 12,
                b'v' => 11,
                other => other,
            });
            i += 2;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn is_test(p: &Project, rel: &str) -> bool {
    match p.config.table("tidy").get("tests") {
        Some(_) => match_any(rel, &list_or(p.config.table("tidy"), "tests", &[])),
        None => tests_default().any(rel),
    }
}

fn tests_default() -> &'static Globs {
    static G: std::sync::OnceLock<Globs> = std::sync::OnceLock::new();
    G.get_or_init(|| Globs::new(DEFAULT_TESTS))
}

fn hunk() -> &'static Rx {
    static R: std::sync::OnceLock<Rx> = std::sync::OnceLock::new();
    R.get_or_init(|| Rx::lit(r"\+(\d+)(?:,(\d+))?"))
}

/// Lines added or changed since `ref` (committed, staged, unstaged), per
/// file; an untracked file counts whole. `staged`: only what is staged.
pub fn changed_lines(p: &Project, r: &str, staged: bool) -> Lines {
    changed_lines_with(p, r, staged, false)
}

/// `changed_lines`, and with `deletions` a pure deletion marks the line it
/// happened after (impact: a function that lost lines changed too).
pub fn changed_lines_with(p: &Project, r: &str, staged: bool, deletions: bool) -> Lines {
    let mut out: Lines = BTreeMap::new();
    // --relative: paths relative to the project root (and only its files) when seamcheck.toml sits in a subfolder
    // of the git work tree; the project's own paths are relative to that root
    let mut args = vec!["diff", "-U0", "--no-color", "--relative"];
    if staged {
        args.push("--cached");
    }
    args.push(r);
    let Some(diff) = git(&p.root, &args) else { return out };
    let untracked: Vec<String> = if staged { vec![] } else { untracked(&p.root) };
    let mut cur: Option<String> = None;
    for line in diff.split('\n') {
        if let Some(rest) = line.strip_prefix("+++ ") {
            cur = diff_header_path(rest, "b/");
        } else if line.starts_with("@@") {
            if let Some(c) = &cur {
                if let Some(m) = hunk().search(line) {
                    let start: usize = m.s(1).parse().unwrap_or(0);
                    let n: usize = m.get(2).map(|x| x.parse().unwrap_or(0)).unwrap_or(1);
                    out.entry(c.clone()).or_default().extend(start..start + n);
                    if n == 0 && deletions {
                        out.entry(c.clone()).or_default().extend([start.max(1), start + 1]);
                    }
                }
                out.entry(c.clone()).or_default();
            }
        }
    }
    for rel in untracked {
        if let Some(t) = crate::project::read_text(&p.path(&rel)) {
            let n = t.matches('\n').count();
            out.entry(rel).or_default().extend(1..n + 2);
        }
    }
    out
}

/// Added lines whose text the same change removed somewhere (moved code),
/// and the files code moved out of.
pub fn moved_lines(p: &Project, r: &str, staged: bool, lines: &Lines) -> (HashMap<String, HashSet<usize>>, BTreeSet<String>) {
    let mut args = vec!["diff", "-U0", "--no-color", "-M", "--relative"];
    if staged {
        args.push("--cached");
    }
    args.push(r);
    let mut out: HashMap<String, HashSet<usize>> = HashMap::new();
    let mut sources = BTreeSet::new();
    let Some(diff) = git(&p.root, &args) else { return (out, sources) };
    // stripped text -> [(origin file, count)] in first-seen order
    let mut removed: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    let mut src: Option<String> = None;
    for line in diff.split('\n') {
        if let Some(rest) = line.strip_prefix("--- ") {
            src = diff_header_path(rest, "a/");
        } else if let (Some(body), Some(sf)) = (line.strip_prefix('-'), &src) {
            let t = crate::pyre::strip(body);
            if !t.is_empty() {
                let pool = removed.entry(t.to_string()).or_default();
                match pool.iter_mut().find(|(f, _)| f == sf) {
                    Some(slot) => slot.1 += 1,
                    None => pool.push((sf.clone(), 1)),
                }
            }
        }
    }
    if removed.is_empty() {
        return (out, sources);
    }
    for (rel, lns) in lines {
        let Some(text) = crate::project::read_text(&p.path(rel)) else { continue };
        let text: Vec<&str> = text.split('\n').collect();
        for &ln in lns {
            let t = if ln >= 1 && ln <= text.len() { crate::pyre::strip(text[ln - 1]) } else { "" };
            if t.is_empty() {
                continue;
            }
            if let Some(pool) = removed.get_mut(t) {
                if pool.iter().map(|x| x.1).sum::<i64>() > 0 {
                    let slot = pool.iter_mut().find(|x| x.1 > 0).unwrap();
                    slot.1 -= 1;
                    let origin = slot.0.clone();
                    out.entry(rel.clone()).or_default().insert(ln);
                    if origin != *rel && t.chars().count() > 12 {
                        sources.insert(origin);
                    }
                }
            }
        }
    }
    (out, sources)
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct MovedRef {
    pub file: String,
    pub line: usize,
    pub moved_from: String,
}

/// Tests and scripts that name a file code just moved out of, by path.
pub fn moved_refs(p: &Project, sources: &BTreeSet<String>, changed: &HashSet<String>) -> Vec<MovedRef> {
    if sources.is_empty() {
        return vec![];
    }
    let names: Vec<(String, Vec<String>)> = sources
        .iter()
        .map(|s| {
            let short = match s.find('/') {
                Some(k) => s[k + 1..].to_string(),
                None => s.clone(),
            };
            (s.clone(), vec![s.clone(), short])
        })
        .collect();
    let mut out = Vec::new();
    for rel in &p.files {
        if changed.contains(rel)
            || !(is_test(p, rel) || rel.starts_with("scripts/") || rel.starts_with("test/") || rel.starts_with("tests/"))
        {
            continue;
        }
        let Some(raw) = crate::project::read_text(&p.path(rel)) else { continue };
        let raw: Vec<String> = raw.split('\n').map(String::from).collect();
        for (i, text) in raw.iter().enumerate() {
            for (s, forms) in &names {
                if forms.iter().any(|f| text.contains(f.as_str())) && !suppressed(&raw, i + 1, "moved-ref") {
                    out.push(MovedRef { file: rel.clone(), line: i + 1, moved_from: s.clone() });
                }
            }
        }
    }
    out
}

/// Generated-file banner in the first few comment lines: `@generated`,
/// `DO NOT EDIT`, `auto-generated`, `Generated from/by ...`, or all-caps
/// `GENERATED` — never matching ordinary prose that merely mentions "generated".
pub fn is_generated_head(head: &str) -> bool {
    static R: std::sync::OnceLock<Rx> = std::sync::OnceLock::new();
    let rx = R.get_or_init(|| {
        Rx::lit(
            r"(?i)^\s*(?://|#|/\*+|\*|--|<!--)\s*(?:@generated\b|(?:auto-?)?(?:code\s+)?generated\b.*\b(?:do\s+not\s+edit|from\b|by\b)|do\s+not\s+edit\b|(?-i:\bGENERATED\b))",
        )
    });
    head.lines().take(5).any(|line| rx.is_match(line))
}

pub fn is_generated(p: &Project, rel: &str) -> bool {
    let Some(t) = crate::project::read_text(&p.path(rel)) else { return false };
    is_generated_head(crate::pyre::take_chars(&t, 600))
}

fn version_only(p: &Project, rel: &str, changed: &BTreeSet<usize>) -> bool {
    static R: std::sync::OnceLock<Rx> = std::sync::OnceLock::new();
    let rx = R.get_or_init(|| {
        Rx::lit(r#"^\s*(?:version\s*[:=]|"version"\s*:|versionCode\s*=|versionName\s*=|@version\b|@app_version\b)"#)
    });
    let base = rel.rsplit('/').next().unwrap_or(rel);
    if changed.is_empty() || base.ends_with(".lock") || base.ends_with("-lock.json") {
        return false;
    }
    let Some(text) = crate::project::read_text(&p.path(rel)) else { return false };
    let text: Vec<&str> = text.split('\n').collect();
    changed.iter().all(|&ln| ln >= 1 && ln <= text.len() && rx.match_start(text[ln - 1]).is_some())
}

/// A changed file outside `[project] include` that a rule still reads.
fn rule_scoped(p: &Project, lines: &Lines) -> bool {
    for r in p.config.rules() {
        let kind = s(r, "kind").unwrap_or("forbid");
        let globs: Vec<String> = if kind == "lint" {
            let name = s(r, "lint").unwrap_or("");
            let def = crate::lint::get(name);
            if def.map(|d| d.repo_wide).unwrap_or(false) || crate::config::truthy(r.get("repo")) {
                match r.get("in") {
                    Some(_) => list_or(r, "in", &[]),
                    None => def.map(|d| d.default_in.iter().map(|s| s.to_string()).collect()).unwrap_or_default(),
                }
            } else {
                vec![]
            }
        } else if (kind == "forbid" || kind == "require" || kind == "design") && (crate::config::truthy(r.get("repo")) || kind == "require") {
            list_or(r, "in", &[])
        } else if kind == "command" {
            list_or(r, "when", &["**/*"])
        } else {
            vec![]
        };
        if !globs.is_empty() && lines.keys().any(|rel| match_any(rel, &globs)) {
            return true;
        }
    }
    false
}

/// Identifiers one of whose parts (split at _ and camelCase) is a word, or
/// the word with a plain ending: fallback, fallbacks, compatibility.
pub struct NamePart {
    word: Rx,
}

impl NamePart {
    pub fn new(words: &[String]) -> NamePart {
        let alt: Vec<String> = words.iter().map(|w| regex::escape(w)).collect();
        NamePart { word: Rx::lit(&format!("(?i)(?:{})(?:s|es|ed|ing|ity|ibility|ible|able)?", alt.join("|"))) }
    }
    fn ident() -> &'static Rx {
        static R: std::sync::OnceLock<Rx> = std::sync::OnceLock::new();
        R.get_or_init(|| Rx::lit(r"\b[A-Za-z_]\w*\b"))
    }
    fn part() -> &'static Rx {
        static R: std::sync::OnceLock<Rx> = std::sync::OnceLock::new();
        R.get_or_init(|| Rx::lit(r"[A-Z]+(?![a-z])|[A-Z]?[a-z0-9]+"))
    }
    pub fn finditer<'t>(&self, text: &'t str) -> Vec<&'t str> {
        NamePart::ident()
            .find_iter(text)
            .into_iter()
            .map(|m| m.group0())
            .filter(|id| NamePart::part().findall(id).iter().any(|p| self.word.fullmatch(p).is_some()))
            .collect()
    }
    pub fn search<'t>(&self, text: &'t str) -> Option<&'t str> {
        self.finditer(text).into_iter().next()
    }
}

pub struct Forbidden {
    pub file: String,
    pub line: usize,
    pub word: String,
}

#[derive(Default)]
pub struct Report {
    pub changed_files: Vec<String>,
    pub rules: Vec<Finding>,
    pub forbidden: Vec<Forbidden>,
    pub unused: Vec<crate::tidy::dead::Row>,
    pub test_only: Vec<crate::tidy::dead::Row>,
    pub dups: Vec<crate::tidy::dups::Pair>,
    pub tests: Vec<crate::tidy::audit::TestRow>,
    pub moved_refs: Vec<MovedRef>,
    pub exactness: Vec<crate::tidy::exactness::Drop>,
}

impl Report {
    pub fn failed(&self) -> bool {
        !self.rules.is_empty()
            || !self.forbidden.is_empty()
            || !self.unused.is_empty()
            || !self.test_only.is_empty()
            || !self.dups.is_empty()
            || !self.tests.is_empty()
            || !self.moved_refs.is_empty()
    }
}

pub fn gate(p: &mut Project, r: &str, staged: bool) -> Report {
    gate_with(p, r, staged, &[], &crate::tidy::exactness::Book::default())
}

/// `extra`: the run's --config files (the exactness guard measures a
/// commit under them); `book`: where its records live.
pub fn gate_with(p: &mut Project, r: &str, staged: bool, extra: &[String], book: &crate::tidy::exactness::Book) -> Report {
    let timing = std::env::var_os("SEAMCHECK_RS_TIMING").is_some();
    let t_gate = std::time::Instant::now();
    // (the graph loads once, when something asks for it: the rules that walk it share it)
    let graph: std::cell::OnceCell<std::sync::Arc<crate::graph::Graph>> = std::cell::OnceCell::new();
    let lines = changed_lines(p, r, staged);
    let touched: BTreeSet<String> = lines.keys().filter(|rel| p.file_set.contains(*rel)).cloned().collect();
    let (moved, moved_from) = moved_lines(p, r, staged, &lines);
    let fresh: HashMap<String, BTreeSet<usize>> = lines
        .iter()
        .map(|(rel, ln)| {
            let mv = moved.get(rel);
            (rel.clone(), ln.iter().copied().filter(|x| mv.map(|m| !m.contains(x)).unwrap_or(true)).collect())
        })
        .collect();
    let manifest_changed: Vec<String> = lines
        .iter()
        .filter(|(rel, ln)| MANIFESTS.contains(&rel.rsplit('/').next().unwrap_or(rel)) && !version_only(p, rel, ln))
        .map(|(rel, _)| rel.clone())
        .collect();
    let mut report = Report { changed_files: lines.keys().cloned().collect(), ..Default::default() };
    {
        let t_ex = std::time::Instant::now();
        let pr: &Project = p;
        let g = || &**graph.get_or_init(|| pr.graph());
        let changed: BTreeSet<String> = lines.keys().cloned().collect();
        report.exactness = book.drops(pr, &g, r, &changed, extra);
        if timing {
            eprintln!("gate-phase {:>7} ms  exactness", t_ex.elapsed().as_millis());
        }
    }
    if touched.is_empty() && manifest_changed.is_empty() && !rule_scoped(p, &lines) {
        return report;
    }
    let all_rules: Vec<Rule> = p.config.rules().cloned().collect();
    let deps_ids: HashSet<String> =
        all_rules.iter().filter(|r| s(r, "kind") == Some("deps")).map(|r| crate::config::id(r).to_string()).collect();
    let mode: HashMap<String, String> = all_rules
        .iter()
        .map(|r| (crate::config::id(r).to_string(), r.get("gate").map(crate::config::py_str).unwrap_or_else(|| "all".into())))
        .collect();
    let mut skip: Vec<String> = if manifest_changed.is_empty() { deps_ids.iter().cloned().collect() } else { vec![] };
    for (rid, m) in &mode {
        if m == "off" && !skip.contains(rid) {
            skip.push(rid.clone());
        }
    }
    let changed: HashSet<String> = lines.keys().cloned().collect();
    p.gate_changed = Some(changed.clone());
    let owners: HashSet<String> = manifest_changed
        .iter()
        .map(|m| match m.rfind('/') {
            Some(k) => m[..k].to_string(),
            None => String::new(),
        })
        .collect();
    let blocks = |f: &Finding| -> bool {
        let m = mode.get(&f.rule).map(|s| s.as_str()).unwrap_or("all");
        if m == "off" || f.message.contains(" not checked here: ") {
            return false;
        }
        if m == "changed" {
            return (f.severity == "error" || f.severity == "warn")
                && fresh.get(&f.file).map(|s| s.contains(&f.line)).unwrap_or(false);
        }
        if m == "touched" {
            return (f.severity == "error" || f.severity == "warn") && (f.file.is_empty() || lines.contains_key(&f.file));
        }
        f.severity == "error"
    };
    let t_rules = std::time::Instant::now();
    let found = run_rules(p, None, Some(&skip));
    if timing {
        eprintln!("gate-phase {:>7} ms  run_rules", t_rules.elapsed().as_millis());
    }
    report.rules = found
        .into_iter()
        .filter(|f| {
            blocks(f)
                && (!deps_ids.contains(&f.rule) || owners.contains(match f.file.rfind('/') {
                    Some(k) => &f.file[..k],
                    None => "",
                }))
        })
        .collect();

    // [gate] forbid_added: words new code may not name, in identifiers on changed lines
    let words: Vec<String> = match p.config.table("gate").get("forbid_added") {
        Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        _ => vec![],
    };
    if !words.is_empty() {
        let rx = NamePart::new(&words);
        let mut generated_names: HashSet<String> = HashSet::new();
        for rel in &p.files {
            if rel.to_lowercase().contains("generated") && is_generated(p, rel) {
                for w in rx.finditer(&p.joined(rel, Mode::Code)) {
                    generated_names.insert(w.to_string());
                }
            }
        }
        for rel in &touched {
            if is_test(p, rel) || is_generated(p, rel) {
                continue;
            }
            let code = p.text_for(rel, Mode::Code);
            let raw = p.text_for(rel, Mode::Raw);
            for &ln in fresh.get(rel).into_iter().flatten() {
                if ln >= 1 && ln <= code.len() {
                    if let Some(w) = rx.search(&code[ln - 1]) {
                        if !suppressed(&raw, ln, "gate") && !generated_names.contains(w) {
                            report.forbidden.push(Forbidden { file: rel.clone(), line: ln, word: w.to_string() });
                        }
                    }
                }
            }
        }
    }
    let p: &Project = p;
    let t_g = std::time::Instant::now();
    let g = graph.get_or_init(|| p.graph());
    if timing {
        eprintln!("gate-phase {:>7} ms  graph_init", t_g.elapsed().as_millis());
    }
    let t_gh = std::time::Instant::now();
    graph_half(p, g, &touched, &fresh, &mut report);
    if timing {
        eprintln!("gate-phase {:>7} ms  graph_half", t_gh.elapsed().as_millis());
    }
    report.moved_refs = moved_refs(p, &moved_from, &changed);
    if timing {
        eprintln!("gate-phase {:>7} ms  gate_total", t_gate.elapsed().as_millis());
    }
    report
}

/// Dead code, test-only code, copies and do-nothing tests in what the change touched.
fn graph_half(p: &Project, g: &crate::graph::Graph, touched: &BTreeSet<String>, fresh: &HashMap<String, BTreeSet<usize>>, report: &mut Report) {
    use crate::tidy::{audit, dead, dups, Corpus, Tidy};
    let mut t = Tidy::new(p, g);
    // gate already excludes generated files from `hit` (changed targets), while
    // still catching a hand-written file that copies from a generated one.
    t.include_generated = true;
    let mut new: HashSet<String> = HashSet::new();
    let mut hit: HashSet<String> = HashSet::new();
    for rel in touched {
        let fr = fresh.get(rel).cloned().unwrap_or_default();
        let raw = p.text_for(rel, Mode::Raw);
        let generated = std::cell::OnceCell::new();
        for m in g.by_file.get(rel).into_iter().flatten().filter_map(|n| g.modules.get(n)) {
            for f in &m.funcs {
                if f.kind == "top" || suppressed(&raw, f.start, "gate") {
                    continue;
                }
                // new (or re-declared): judged for dead code and do-nothing tests; an edit
                // inside an old function doesn't make its old debt yours
                if fr.contains(&f.start) {
                    new.insert(f.id.clone());
                }
                // touched anywhere (moved code aside): judged for copies; generated
                // files repeat their generator's shapes by design
                if fr.range(f.start..=f.end).next().is_some() && !*generated.get_or_init(|| is_generated(p, rel)) {
                    hit.insert(f.id.clone());
                }
            }
        }
    }
    if !new.is_empty() {
        let corpus = Corpus::new(p);
        report.unused = dead::unused(&t, &corpus).into_iter().filter(|r| new.contains(&r.id)).collect();
        report.test_only = dead::test_only(&t, &corpus).into_iter().filter(|r| new.contains(&r.id)).collect();
        report.tests = audit::test_audit(&t, Some(&new))
            .into_iter()
            .filter(|r| r.reach == 0 || !r.reads_source.is_empty() || !r.tautological.is_empty())
            .collect();
    }
    if !hit.is_empty() {
        report.dups = dups::dups(&t, 12, 0.45, Some(&hit)).into_iter().flat_map(|gr| gr.pairs).collect();
    }
}
