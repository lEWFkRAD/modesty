#[test]
fn queued_work_is_visible_only_in_the_owning_scope() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = modesty_core::ModestyConfig {
        data_dir: dir.path().display().to_string(),
        ..Default::default()
    };
    let run = |scope: &str, args: &str| {
        modesty_tui::durable::command(&cfg, scope, "fixture", args).unwrap()
    };
    let receipt = run("alpha", "queue 20 Summarize the fixture");
    let id = receipt.split_whitespace().nth(1).unwrap();
    assert!(run("alpha", "list").contains(id));
    assert!(!run("beta", "list").contains(id));
    assert!(
        modesty_tui::durable::command(&cfg, "beta", "fixture", &format!("attach {id}")).is_err()
    );
}
