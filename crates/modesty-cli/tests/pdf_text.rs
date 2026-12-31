//! `read_file` and `search_files` on PDFs, with the real helper process.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, RwLock};

use modesty_core::tools_builtin::{BuiltinToolExecutor, ToolExecutionContext};
use modesty_core::{HindsightClient, ModestyConfig};
use modesty_effects::{AuditLog, EffectEngine, EffectPolicy};
use modesty_plugins::PluginRegistry;
use modesty_secrets::SecretRedactor;
use serde_json::{json, Value};

const MODESTY: &str = env!("CARGO_BIN_EXE_modesty");

fn papers() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../modesty-core/tests/fixtures/pdf")
}

/// A folder with papers and a note, as a person would have it.
fn folder() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for name in [
        "lease.pdf",
        "form.pdf",
        "scan.pdf",
        "locked.pdf",
        "no-changes.pdf",
    ] {
        std::fs::copy(papers().join(name), dir.path().join(name)).unwrap();
    }
    let lease = std::fs::read(papers().join("lease.pdf")).unwrap();
    std::fs::write(dir.path().join("damaged.pdf"), &lease[..lease.len() / 3]).unwrap();
    std::fs::write(
        dir.path().join("note.txt"),
        "Ask about the notice period.\n",
    )
    .unwrap();
    dir
}

async fn call(cwd: &Path, tool: &str, args: Value) -> (bool, String) {
    modesty_core::set_engine_guard_program(PathBuf::from(MODESTY));
    let redactor = Arc::new(RwLock::new(SecretRedactor::new(vec![])));
    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let effects = EffectEngine::new(EffectPolicy::default(), audit, Arc::clone(&redactor), None);
    let hindsight = HindsightClient::new(&ModestyConfig::default());
    let plugins = tokio::sync::Mutex::new(PluginRegistry::new());
    let cwd = cwd.to_string_lossy().into_owned();
    let ctx = ToolExecutionContext {
        session_id: "pdf-test",
        session_title: None,
        cwd: &cwd,
        data_dir: PathBuf::from(&cwd),
        scope: None,
        effects: &effects,
        plugins: &plugins,
        hindsight: &hindsight,
        hindsight_shared_bank: None,
        redactor: &redactor,
    };
    let out = match tool {
        "read_file" => BuiltinToolExecutor::execute_read_file(&ctx, &args).await,
        _ => BuiltinToolExecutor::execute_search_files(&ctx, &args).await,
    };
    (out.ok, out.output)
}

#[tokio::test]
async fn a_pdf_is_read_like_a_text_file() {
    let dir = folder();
    let (ok, all) = call(dir.path(), "read_file", json!({"path": "lease.pdf"})).await;
    assert!(ok, "{all}");
    assert!(
        all.starts_with("   1| [PDF, 2 page(s)]\n   2| [page 1 of 2]\n   3| RESIDENTIAL LEASE\n")
    );
    assert!(all.ends_with("0 line(s) remaining]"), "{all}");

    let (ok, part) = call(
        dir.path(),
        "read_file",
        json!({"path": "lease.pdf", "offset": 3, "limit": 1}),
    )
    .await;
    assert!(
        ok && part.starts_with("   3| RESIDENTIAL LEASE\n[lines 3-3 of "),
        "{part}"
    );
}

#[tokio::test]
async fn a_pdf_without_readable_text_says_why() {
    let dir = folder();
    for (name, why) in [
        ("scan.pdf", "probably a scan"),
        ("locked.pdf", "does not open without a password"),
        ("damaged.pdf", "damaged"),
    ] {
        let (ok, said) = call(dir.path(), "read_file", json!({"path": name})).await;
        assert!(!ok && said.contains(why), "{name}: {said}");
    }
}

#[tokio::test]
async fn a_search_looks_inside_pdfs_and_counts_the_lines_that_reading_shows() {
    let dir = folder();
    let search = |args: Value| call(dir.path(), "search_files", args);
    let (ok, found) = search(json!({"pattern": "written notice|notice period"})).await;
    assert!(ok, "{found}");
    let hit = found
        .lines()
        .find(|l| l.contains("lease.pdf:"))
        .expect(&found);
    assert!(
        found.contains("note.txt:1:Ask about the notice period."),
        "{found}"
    );
    assert!(
        found.contains("[3 PDF(s) have no text that can be searched"),
        "{found}"
    );
    let line: usize = hit
        .split("lease.pdf:")
        .nth(1)
        .unwrap()
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let (_, read) = call(
        dir.path(),
        "read_file",
        json!({"path": "lease.pdf", "offset": line, "limit": 1}),
    )
    .await;
    assert!(read.contains("60 days' written notice"), "{read}");

    // A glob picks the files, and the marks between pages are not text.
    let (_, form) = search(json!({"pattern": "dana", "glob": "form*", "ignore_case": true})).await;
    assert!(
        form.contains("form.pdf:") && !form.contains("lease.pdf") && !form.contains("note.txt"),
        "{form}"
    );
    let (_, marks) = search(json!({"pattern": "page 1 of", "glob": "lease.pdf"})).await;
    assert_eq!(marks, "");

    // One PDF by name.
    let (_, one) = search(json!({"pattern": "Harbor Row", "path": "lease.pdf"})).await;
    assert!(
        one.lines().count() >= 2 && one.lines().all(|l| l.contains("lease.pdf:")),
        "{one}"
    );
}

#[test]
fn the_helper_only_reads_what_it_is_handed() {
    let run = |input: Stdio| {
        let out = Command::new(MODESTY)
            .args(["pdf-text", "lease.pdf"])
            .current_dir(papers())
            .stdin(input)
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    assert_eq!(run(Stdio::null()), (Some(2), String::new()));
    let (code, text) = run(std::fs::File::open(papers().join("form.pdf"))
        .unwrap()
        .into());
    assert_eq!(code, Some(0));
    assert!(text.starts_with("1\nRental application\n"), "{text}");
}
