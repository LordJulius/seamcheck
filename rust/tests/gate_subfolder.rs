//! The gate when the project (seamcheck.toml) sits in a subfolder of the git work tree, with spaces in the paths:
//! git names changed files from the work tree's top, ends a diff header that holds a space with a tab, and lists
//! untracked files one per line. Before the fix the gate matched none of them and passed every change.

mod common;

use std::path::Path;

use common::{commit_all, git, load, write};
use seamcheck::gate::changed_lines;
use seamcheck::tidy::changed_files;

const CFG: &str = "[project]\nname = \"t\"\ninclude = [\"app/**\"]\n";

fn repo() -> tempfile::TempDir {
    let d = tempfile::tempdir().unwrap();
    let project = d.path().join("V2 - Edit");
    std::fs::create_dir_all(&project).unwrap();
    write(&project, &[("seamcheck.toml", CFG), ("app/one file.py", "def a():\n    return 1\n")]);
    write(d.path(), &[("elsewhere/other.py", "x = 1\n")]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    d
}

fn project(d: &tempfile::TempDir) -> std::path::PathBuf {
    d.path().join("V2 - Edit")
}

#[test]
fn changed_lines_are_relative_to_the_project_root() {
    let d = repo();
    let root = project(&d);
    write(&root, &[("app/one file.py", "def a():\n    return 1\n\n\ndef b():\n    return 2\n")]);
    write(d.path(), &[("elsewhere/other.py", "x = 2\n")]); // outside the project: not its change
    let p = load(&root);
    let lines = changed_lines(&p, "HEAD", false);
    assert_eq!(lines.keys().cloned().collect::<Vec<_>>(), vec!["app/one file.py".to_string()]);
    assert!(lines["app/one file.py"].contains(&5));
}

#[test]
fn staged_changes_are_seen() {
    let d = repo();
    let root = project(&d);
    write(&root, &[("app/one file.py", "def a():\n    return 3\n")]);
    git(d.path(), &["add", "-A"]);
    let p = load(&root);
    let lines = changed_lines(&p, "HEAD", true);
    assert!(lines.contains_key("app/one file.py"), "{lines:?}");
}

#[test]
fn untracked_files_with_spaces_stay_whole() {
    let d = repo();
    let root = project(&d);
    write(&root, &[("app/new module.py", "def c():\n    return 4\n")]);
    let p = load(&root);
    let lines = changed_lines(&p, "HEAD", false);
    assert!(lines.contains_key("app/new module.py"), "{lines:?}");
    let files = changed_files(&p, "HEAD");
    assert!(files.contains("app/new module.py"), "{files:?}");
    assert!(!files.iter().any(|f| f == "app/new" || f == "module.py"), "{files:?}");
}

#[test]
fn a_project_at_the_top_still_works() {
    let d = tempfile::tempdir().unwrap();
    write(d.path(), &[("seamcheck.toml", CFG), ("app/x.py", "def a():\n    return 1\n")]);
    git(d.path(), &["init", "-q"]);
    commit_all(d.path(), "base");
    write(d.path(), &[("app/x.py", "def a():\n    return 2\n")]);
    let p = load(Path::new(d.path()));
    assert!(changed_lines(&p, "HEAD", false).contains_key("app/x.py"));
}
