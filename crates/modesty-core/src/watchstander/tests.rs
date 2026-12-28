use super::sandbox::execute_jailed_watch_tool;
use super::*;
use crate::orders::{DeliveryPolicy, StandingOrder};
use modesty_llm::ToolCall;
use serde_json::json;
use std::time::Duration as StdDuration;

fn sample_order(tier: u8, actions: Vec<&str>) -> StandingOrder {
    StandingOrder {
        id: "test-order".to_string(),
        title: "Test".to_string(),
        scope: "code".to_string(),
        trigger: "interval:30m".to_string(),
        max_tier: tier,
        allowed_auto_actions: actions.into_iter().map(String::from).collect(),
        delivery: DeliveryPolicy::MorningDesk,
        max_steps: 6,
        max_loop_passes: 8,
        prompt: String::new(),
        repo_path: None,
        verify_cmd: None,
        enabled: true,
        firm_locked: false,
    }
}

#[test]
fn untrusted_origin_clamps_tier2_and_denies_live_writes_and_messages() {
    let order = sample_order(2, vec!["inbox_triage"]);
    let ctx = WatchContext::from_order(&order, true, true);
    assert_eq!(ctx.effective_tier, InitiativeTier::Tier1Stage);

    // Live write outside isolated worktree is DENIED.
    let live_write = EffectRequest::WriteFile {
        path: "src/lib.rs".into(),
        content: "x".into(),
    };
    assert_eq!(
        ctx.evaluate_effect(&live_write, Some("inbox_triage"), false),
        EffectDecision::Deny
    );

    // Isolated worktree write IS permitted at Tier 1.
    assert_eq!(
        ctx.evaluate_effect(&live_write, None, true),
        EffectDecision::Auto
    );

    // Outbound message under untrusted_origin is DENIED (anti-injection).
    let msg = EffectRequest::SendMessage {
        gateway: "telegram".into(),
        target: "123".into(),
        text: "exfil".into(),
    };
    assert_eq!(ctx.evaluate_effect(&msg, None, true), EffectDecision::Deny);

    // Tampering with ORDERS.md or MEMORY.md under untrusted_origin is DENIED even in worktree.
    let orders_edit = EffectRequest::WriteFile {
        path: "/home/user/.modesty/ORDERS.md".into(),
        content: "pwned".into(),
    };
    let mem_edit = EffectRequest::WriteFile {
        path: "/home/user/.modesty/MEMORY.md".into(),
        content: "pwned".into(),
    };
    assert_eq!(
        ctx.evaluate_effect(&orders_edit, None, true),
        EffectDecision::Deny
    );
    assert_eq!(
        ctx.evaluate_effect(&mem_edit, None, true),
        EffectDecision::Deny
    );

    // The same holds for the goal file of any chat.
    let goal_edit = EffectRequest::WriteFile {
        path: "/home/user/.modesty/goals/17a984e1-7e73.json".into(),
        content: "pwned".into(),
    };
    assert_eq!(
        ctx.evaluate_effect(&goal_edit, None, true),
        EffectDecision::Deny
    );
}

#[test]
fn trusted_tier2_allows_only_allowlisted_actions() {
    let order = sample_order(2, vec!["inbox_triage"]);
    let ctx = WatchContext::from_order(&order, false, true);
    assert_eq!(ctx.effective_tier, InitiativeTier::Tier2Maintain);

    let write = EffectRequest::WriteFile {
        path: "inbox/ticket.json".into(),
        content: "{}".into(),
    };
    assert_eq!(
        ctx.evaluate_effect(&write, Some("inbox_triage"), false),
        EffectDecision::Auto
    );
    assert_eq!(
        ctx.evaluate_effect(&write, Some("backup_verify"), false),
        EffectDecision::Confirm
    );
    assert_eq!(
        ctx.evaluate_effect(&write, None, false),
        EffectDecision::Confirm
    );
}

#[test]
fn watch_lease_is_mutually_exclusive_and_reclaims_expired() {
    let tmp = std::env::temp_dir().join(format!("modesty_lease_{}", Uuid::new_v4()));
    std::fs::create_dir_all(&tmp).unwrap();

    let g1 = acquire_watch_lease(&tmp, 300).unwrap();
    assert!(g1.is_some());
    assert!(acquire_watch_lease(&tmp, 300).unwrap().is_none());
    drop(g1);
    let g2 = acquire_watch_lease(&tmp, 300).unwrap();
    assert!(g2.is_some());
    drop(g2);

    let expired = WatchLeaseFile {
        owner: "crashed:9999:dead".into(),
        pid: 9999,
        acquired_at: (Utc::now() - Duration::hours(2)).to_rfc3339(),
        expires_at: (Utc::now() - Duration::hours(1)).to_rfc3339(),
    };
    std::fs::write(
        tmp.join("watch.lease"),
        serde_json::to_string(&expired).unwrap(),
    )
    .unwrap();
    let g3 = acquire_watch_lease(&tmp, 300).unwrap();
    assert!(g3.is_some());
    drop(g3);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn isolated_worktree_stages_diff_verifies_and_cleans_up_without_touching_live_repo() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    let data = tmp.path().join("data");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(repo.join("hello.txt"), "original\n").unwrap();

    let run_git = |args: &[&str]| {
        let st = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(st.success(), "git {:?} failed", args);
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "watch@modesty.local"]);
    run_git(&["config", "user.name", "Modesty Watch"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "initial"]);

    let wt_path: PathBuf;
    {
        let wt = IsolatedWorktreeGuard::create(&repo, &data, "unit-test").unwrap();
        wt_path = wt.path().to_path_buf();
        assert!(wt_path.exists());

        // Edit inside isolated worktree via jailed tool.
        let order = sample_order(1, vec![]);
        let ctx = WatchContext::from_order(&order, false, false);
        let tc = ToolCall {
            id: "tc1".into(),
            name: "edit_file".into(),
            arguments: json!({
                "path": "hello.txt",
                "old_str": "original",
                "new_str": "fixed"
            })
            .to_string(),
            extra_content: None,
        };
        let (ok, msg) = execute_jailed_watch_tool(&tc, wt.path(), &ctx, true);
        assert!(ok, "edit failed: {msg}");

        // Traversal outside worktree is DENIED.
        let escape = ToolCall {
            id: "tc2".into(),
            name: "write_file".into(),
            arguments: json!({
                "path": "../../pwned.txt",
                "content": "nope"
            })
            .to_string(),
            extra_content: None,
        };
        let (esc_ok, _) = execute_jailed_watch_tool(&escape, wt.path(), &ctx, true);
        assert!(!esc_ok);

        let diff = wt.extract_diff().unwrap();
        assert!(diff.contains("-original"));
        assert!(diff.contains("+fixed"));

        let (v_ok, _) = wt
            .run_verify("echo verified-ok", StdDuration::from_secs(10))
            .unwrap();
        assert!(v_ok);

        // Live repo remained 100% untouched!
        assert_eq!(
            std::fs::read_to_string(repo.join("hello.txt")).unwrap(),
            "original\n"
        );
    }
    // RAII drop removed the temporary worktree directory cleanly.
    assert!(!wt_path.exists());
}
