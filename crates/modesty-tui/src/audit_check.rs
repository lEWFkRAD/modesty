//! Full audit chain verification, run beside the UI loop instead of inside it.

use crate::input::format_audit_verify_report;
use crate::{sanitize_single_line, AppState};
use anyhow::Result;
use modesty_effects::{AuditRecord, AuditVerifyReport, EffectEngine};
use std::sync::Arc;
use tokio::sync::oneshot;

/// What the transcript gets when a check ends. A later variant includes the earlier ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Reply {
    /// Only the seal in the header changes.
    Seal,
    /// `/verify`: also print the verdict.
    Verdict,
    /// `/audit`: also print the verdict and the last entries.
    Recent,
}

pub(crate) struct Outcome {
    report: Result<AuditVerifyReport>,
    recent: Option<Result<Vec<AuditRecord>>>,
}

/// At most one verification runs at a time. A request that arrives during a check starts another
/// one when that check ends, because the running one may already have read past what changed.
#[derive(Default)]
pub(crate) struct AuditCheck {
    running: Option<(Reply, oneshot::Receiver<Outcome>)>,
    queued: Option<Reply>,
}

impl AuditCheck {
    pub(crate) fn in_flight(&self) -> bool {
        self.running.is_some()
    }

    pub(crate) fn request(&mut self, effects: &Arc<EffectEngine>, reply: Reply) {
        if self.in_flight() {
            self.queued = self.queued.max(Some(reply));
            return;
        }
        let (tx, rx) = oneshot::channel();
        self.running = Some((reply, rx));
        let effects = effects.clone();
        // A plain thread, not `spawn_blocking`: the async runtime waits for its blocking tasks
        // when it shuts down, so quitting during a check would hang until the check was done.
        // If the thread cannot start, `tx` is dropped and `wait` reports the failed check.
        let _ = std::thread::Builder::new()
            .name("audit-check".into())
            .spawn(move || {
                let report = effects.audit_verify();
                let recent = (reply == Reply::Recent).then(|| effects.audit_recent(10));
                let _ = tx.send(Outcome { report, recent });
            });
    }

    /// Resolves when the running check ends, and never while none is running.
    pub(crate) async fn wait(&mut self) -> Outcome {
        match &mut self.running {
            Some((_, rx)) => rx.await.unwrap_or_else(|_| Outcome {
                report: Err(anyhow::anyhow!("the check stopped before it finished")),
                recent: None,
            }),
            None => std::future::pending().await,
        }
    }
}

/// Apply a finished check, then start the next one if something asked for it meanwhile.
pub(crate) fn finish(state: &mut AppState, effects: &Arc<EffectEngine>, outcome: Outcome) {
    let reply = state.audit_check.running.take().map(|(reply, _)| reply);
    if reply > Some(Reply::Seal) {
        let mut text = match &outcome.report {
            Ok(report) => format_audit_verify_report(report),
            Err(e) => format!("⚠ Audit verify error: {e}"),
        };
        match outcome.recent {
            Some(Ok(records)) if !records.is_empty() => {
                text.push_str("\n── Audit (last 10) ──");
                for r in records {
                    text.push_str(&format!(
                        "\n• [{}] {} ({}) {}",
                        r.decision,
                        r.kind,
                        if r.ok { "ok" } else { "err" },
                        sanitize_single_line(&r.summary)
                    ));
                }
            }
            Some(Err(e)) => text.push_str(&format!("\n/audit recent error: {e}")),
            _ => {}
        }
        state.push_system(text);
    }
    // A check that failed proves nothing: "checked" goes back to "unchecked", but a seal that was
    // found broken stays broken until a full check passes.
    state.audit_report = outcome
        .report
        .ok()
        .or_else(|| state.audit_report.take().filter(|r| !r.ok));
    if let Some(reply) = state.audit_check.queued.take() {
        state.audit_check.request(effects, reply);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render;
    use modesty_core::ModestyConfig;
    use modesty_effects::{AuditLog, EffectPolicy};
    use ratatui::{backend::TestBackend, Terminal};
    use std::path::Path;
    use std::sync::RwLock;

    fn engine(dir: &Path) -> Arc<EffectEngine> {
        let log = AuditLog::open(dir.join("audit.db")).unwrap();
        for i in 1..=3 {
            log.record(&AuditRecord {
                id: format!("r{i}"),
                ts: "2026-12-01T00:00:00Z".into(),
                session_id: "s".into(),
                kind: "k".into(),
                summary: format!("step {i}"),
                decision: "auto".into(),
                ok: true,
                output_preview: "ok".into(),
                prev_hash: String::new(),
                entry_hash: String::new(),
            })
            .unwrap();
        }
        Arc::new(EffectEngine::new(
            EffectPolicy::default(),
            Arc::new(log),
            Arc::new(RwLock::new(modesty_secrets::SecretRedactor::new(vec![]))),
            None,
        ))
    }

    fn screen(state: &mut AppState) -> String {
        let mut term = Terminal::new(TestBackend::new(140, 24)).unwrap();
        term.draw(|f| render(f, state)).unwrap();
        let buf = term.backend().buffer();
        buf.content().iter().map(|c| c.symbol()).collect()
    }

    // Not a tokio test on purpose: the check must not depend on the async runtime, which would
    // wait for it at shutdown.
    fn settle(state: &mut AppState, fx: &Arc<EffectEngine>) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let outcome = rt.block_on(state.audit_check.wait());
        finish(state, fx, outcome);
    }

    #[test]
    fn header_says_checking_then_checked_then_flags_a_tampered_row() {
        let tmp = tempfile::tempdir().unwrap();
        let fx = engine(tmp.path());
        let mut state = AppState::default();
        assert!(screen(&mut state).contains("Unchecked"));

        state.audit_check.request(&fx, Reply::Seal);
        let during = screen(&mut state);
        assert!(during.contains("Checking"), "{during}");
        assert!(!during.contains("Checked"), "{during}");
        settle(&mut state, &fx);
        assert!(screen(&mut state).contains("✓ Checked"));

        rusqlite::Connection::open(tmp.path().join("audit.db"))
            .unwrap()
            .execute_batch(
                "DROP TRIGGER audit_log_no_update;
                 UPDATE audit_log SET summary = 'TAMPERED' WHERE id = 'r2';",
            )
            .unwrap();
        state.audit_check.request(&fx, Reply::Seal);
        settle(&mut state, &fx);
        let broken = screen(&mut state);
        assert!(broken.contains("Seal Broken"), "{broken}");
        assert!(broken.contains("This recording does not check out"));

        // Neither a running re-check nor one that cannot read the file hides a broken seal.
        #[cfg(unix)] // Windows does not delete an open file.
        std::fs::remove_file(tmp.path().join("audit.db")).unwrap();
        state.audit_check.request(&fx, Reply::Seal);
        assert!(screen(&mut state).contains("Seal Broken"));
        settle(&mut state, &fx);
        assert!(screen(&mut state).contains("Seal Broken"));
    }

    #[test]
    fn requests_during_a_check_become_one_later_check() {
        let tmp = tempfile::tempdir().unwrap();
        let fx = engine(tmp.path());
        let mut state = AppState::default();
        state.audit_check.request(&fx, Reply::Seal);
        state.audit_check.request(&fx, Reply::Recent);
        state.audit_check.request(&fx, Reply::Seal);
        assert_eq!(state.audit_check.queued, Some(Reply::Recent));

        settle(&mut state, &fx);
        assert!(state.messages.is_empty(), "the first check was silent");
        assert!(
            state.audit_check.in_flight(),
            "the later request still runs"
        );
        settle(&mut state, &fx);
        assert!(!state.audit_check.in_flight());
        assert_eq!(state.messages.len(), 1);
        let text = &state.messages[0].text;
        assert!(text.contains("3/3 entries verified"), "{text}");
        assert!(text.contains("Audit (last 10)") && text.contains("step 3"));
    }

    #[test]
    fn a_failed_check_is_never_shown_as_checked() {
        let tmp = tempfile::tempdir().unwrap();
        let fx = engine(tmp.path());
        let mut state = AppState::default();
        state.audit_check.request(&fx, Reply::Seal);
        settle(&mut state, &fx);
        assert!(state.audit_report.is_some());

        // The worker went away without an answer.
        let (tx, rx) = oneshot::channel();
        drop(tx);
        state.audit_check.running = Some((Reply::Verdict, rx));
        settle(&mut state, &fx);
        assert!(!state.audit_check.in_flight(), "later checks can still run");
        assert!(screen(&mut state).contains("Unchecked"));
        assert!(state.messages[0].text.contains("Audit verify error"));
    }

    #[tokio::test]
    async fn verify_and_audit_commands_answer_from_the_background_check() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: tmp.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(tmp.path(), None).unwrap();
        let runtime = modesty_core::ModestyRuntime::init_with_passphrase(cfg, vault, None).unwrap();
        let (ev_tx, _ev_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AppState::default();
        for (cmd, reply) in [
            ("/verify", Reply::Verdict),
            ("/audit verify", Reply::Verdict),
            ("/audit", Reply::Recent),
        ] {
            state.messages.clear();
            crate::handle_command(&mut state, cmd, &runtime, &ev_tx).await;
            assert_eq!(state.audit_check.running.as_ref().unwrap().0, reply);
            let outcome = state.audit_check.wait().await;
            finish(&mut state, &runtime.effects, outcome);
            assert!(state.messages[0].text.contains("Audit Seal Checked"));
        }
    }
}
