//! MOD-289 integration check: committed manifest.json on disk must satisfy
//! the same contract as the in-crate generator (120 unique, 20/family).

use std::collections::BTreeSet;
use std::path::PathBuf;

fn manifest_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("docs")
        .join("MOD-289")
        .join("manifest.json")
}

#[test]
fn bm_qualify_manifest_file_120_unique_20_per_family() {
    let text = std::fs::read_to_string(manifest_path()).expect("manifest.json exists");
    let cases: Vec<serde_json::Value> = serde_json::from_str(&text).expect("valid JSON");
    assert_eq!(cases.len(), 120);
    let mut ids = BTreeSet::new();
    for fam in [
        "reasoning",
        "executable_rust",
        "tool_selection",
        "error_recovery",
        "long_context",
        "uncertainty",
    ] {
        let sub: Vec<_> = cases.iter().filter(|c| c["family"] == fam).collect();
        assert_eq!(sub.len(), 20, "{fam}");
        let seeds: Vec<u64> = sub.iter().map(|c| c["seed"].as_u64().unwrap()).collect();
        assert_eq!(seeds.len(), 20);
        assert!(seeds.iter().all(|s| *s < 20));
        assert_eq!(seeds.iter().collect::<BTreeSet<_>>().len(), 20);
    }
    for c in &cases {
        assert!(ids.insert(c["id"].as_str().unwrap().to_string()));
    }
}
