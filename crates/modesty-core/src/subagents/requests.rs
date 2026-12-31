//! Controlling subagents that another process runs, and carrying out what other processes ask.

use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::Result;

use crate::store::{RunOwner, SessionStore, SubagentMessage};

use super::{subagent_is_active_status, SubagentInfo, SubagentManager};

/// How often an owner looks for requests while it runs subagents, and how often the process that
/// asked looks for the answer.
const POLL: Duration = Duration::from_millis(200);
/// An owner that has not answered by then hangs or is a build from before requests existed.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(3);

impl SubagentManager {
    /// Carry out `action` on a stored subagent that this process does not run. `None` when this
    /// process knows the subagent best or when it is not stored.
    pub(super) async fn control_elsewhere(
        &self,
        id: &str,
        session_filter: Option<&str>,
        action: &str,
    ) -> Result<Option<SubagentInfo>> {
        let Some(ref store) = self.sessions else {
            return Ok(None);
        };
        // A subagent that runs here must stay under control when the database does not answer.
        if self.runs_here(id) {
            return Ok(None);
        }
        let Some((mut info, owner)) = store.subagent_run_owner(id).await? else {
            return Ok(None);
        };
        if self.knows_best(&info) {
            return Ok(None);
        }
        if session_filter
            .is_some_and(|sf| !info.parent_session_id.is_empty() && info.parent_session_id != sf)
        {
            anyhow::bail!("subagent not found in this session: {id}");
        }
        let mut answered = false;
        if subagent_is_active_status(&info.status) {
            match owner {
                RunOwner::Here => return Ok(None),
                RunOwner::Elsewhere(ref owner_id) => {
                    answered = ask_owner(store, id, owner_id, action).await?;
                }
                RunOwner::Ended => {}
            }
            if !answered {
                // An owner that ended, also while it was asked, leaves the subagent interrupted.
                store.reconcile_interrupted_subagents().await?;
            }
            if let Some((now, _)) = store.subagent_run_owner(id).await? {
                info = now;
            }
        }
        let active = subagent_is_active_status(&info.status);
        let reached = match action {
            "pause" => info.status == "paused",
            "resume" | "run" => info.status == "running",
            // The subagent finishes its current work first.
            "stop" => answered || !active,
            _ => !active,
        };
        if reached {
            Ok(Some(info))
        } else if active {
            anyhow::bail!(
                "subagent {id} belongs to another Modesty process that did not answer, so nothing was changed. Use the window or app that started the subagent."
            )
        } else {
            anyhow::bail!("subagent {id} is not active (status={})", info.status)
        }
    }

    /// Send a message to a subagent that another process runs. `None` when no other process runs
    /// it, also when it ended before the message reached it, and then the caller may resume it.
    pub(super) async fn steer_elsewhere(
        &self,
        id: &str,
        session_filter: Option<&str>,
        sender: &str,
        text: &str,
        interrupt: bool,
    ) -> Result<Option<SubagentInfo>> {
        let Some(ref store) = self.sessions else {
            return Ok(None);
        };
        let running_elsewhere = || async {
            let run = store.subagent_run_owner(id).await?;
            anyhow::Ok(run.and_then(|(info, owner)| match owner {
                RunOwner::Elsewhere(owner) if subagent_is_active_status(&info.status) => {
                    Some((info, owner))
                }
                _ => None,
            }))
        };
        let Some((info, owner)) = running_elsewhere().await? else {
            return Ok(None);
        };
        if session_filter
            .is_some_and(|sf| !info.parent_session_id.is_empty() && info.parent_session_id != sf)
        {
            anyhow::bail!("subagent not found in this session: {id}");
        }
        let message = SubagentMessage {
            subagent_id: id.to_string(),
            sender: sender.to_string(),
            text: text.to_string(),
            interrupt,
        };
        let seq = store.post_subagent_message(&owner, message).await?;
        let deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
        let delivered = loop {
            tokio::time::sleep(POLL / 4).await;
            if !store.subagent_message_is_open(seq).await? {
                break true;
            }
            let runs = running_elsewhere().await?.is_some_and(|(_, o)| o == owner);
            if !runs || tokio::time::Instant::now() >= deadline {
                break !store.withdraw_subagent_message(seq).await?;
            }
        };
        if delivered {
            // The record is gone when the chat was deleted in the meantime.
            let run = store.subagent_run_owner(id).await?;
            let (info, _) = run.ok_or_else(|| anyhow::anyhow!("subagent not found: {id}"))?;
            return Ok(Some(info));
        }
        if running_elsewhere().await?.is_some() {
            anyhow::bail!(
                "subagent {id} belongs to another Modesty process that did not answer, so the message was not delivered and nothing was started. Send it from the window or app that started the subagent, or send it again after the subagent has finished."
            );
        }
        Ok(None)
    }

    fn runs_here(&self, id: &str) -> bool {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.get(id)
            .is_some_and(|h| subagent_is_active_status(&h.info.status))
    }

    /// True when this process runs the subagent, or when no other process has run it since.
    pub(super) fn knows_best(&self, stored: &SubagentInfo) -> bool {
        let g = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        g.get(&stored.id).is_some_and(|h| {
            subagent_is_active_status(&h.info.status) || h.info.updated_at >= stored.updated_at
        })
    }

    /// Carry out the requests of other processes for as long as this one runs subagents. Call it
    /// after a subagent was added.
    pub(super) fn listen_for_requests(&self) {
        if self.sessions.is_none() || self.listening.swap(true, Ordering::SeqCst) {
            return;
        }
        let me = self.me.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(POLL).await;
                let Some(manager) = me.upgrade() else {
                    return;
                };
                manager.carry_out_requests().await;
                manager.deliver_messages().await;
                if manager.active_count().await > 0 {
                    continue;
                }
                manager.listening.store(false, Ordering::SeqCst);
                // A subagent that was added before that line relies on this listener.
                if manager.active_count().await == 0
                    || manager.listening.swap(true, Ordering::SeqCst)
                {
                    return;
                }
            }
        });
    }

    async fn carry_out_requests(&self) {
        let Some(ref store) = self.sessions else {
            return;
        };
        let requests = match store.subagent_requests_for_me().await {
            Ok(requests) => requests,
            Err(e) => return tracing::warn!("cannot read requests to subagents: {e}"),
        };
        for (id, action) in requests {
            // It fails when the subagent has just finished, and the stored state says so.
            if let Err(e) = self.control_here(&id, None, &action, None).await {
                tracing::debug!("subagent {id} was asked to {action}: {e}");
            }
            if let Err(e) = store.close_subagent_request(&id, &action).await {
                tracing::warn!("cannot answer a request to subagent {id}: {e}");
            }
        }
    }

    async fn deliver_messages(&self) {
        let (Some(store), Some(me)) = (&self.sessions, self.me.upgrade()) else {
            return;
        };
        let deliver = move |m: &SubagentMessage| {
            me.steer_here(&m.subagent_id, &m.sender, &m.text, m.interrupt, None)?;
            me.snapshot(&m.subagent_id)
        };
        if let Err(e) = store.deliver_subagent_messages(deliver).await {
            tracing::warn!("cannot deliver messages to subagents: {e}");
        }
    }
}

/// True when the owner has carried out the request. A request without an answer is withdrawn, so
/// it cannot take effect later.
async fn ask_owner(store: &SessionStore, id: &str, owner_id: &str, action: &str) -> Result<bool> {
    store.post_subagent_request(id, owner_id, action).await?;
    let deadline = tokio::time::Instant::now() + ANSWER_TIMEOUT;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(POLL / 4).await;
        if !store.subagent_request_is_open(id).await? {
            return Ok(true);
        }
    }
    Ok(!store.close_subagent_request(id, action).await?)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use super::*;
    use crate::{ModestyConfig, ModestyRuntime, StreamEvent, SubagentSpawnRequest};

    /// A Modesty process on `dir`. Its model accepts a connection and never answers, so a turn or
    /// a subagent that starts keeps running.
    pub(crate) async fn process(dir: &Path) -> Arc<ModestyRuntime> {
        let model = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let config = ModestyConfig {
            data_dir: dir.to_string_lossy().to_string(),
            cwd: dir.to_string_lossy().to_string(),
            base_url: format!("http://{}/v1", model.local_addr().unwrap()),
            model: "a-model".to_string(),
            // Nothing may reach the memory service of the machine that runs the tests.
            hindsight_url: "http://127.0.0.1:9".to_string(),
            hindsight_auto_retain: false,
            ..Default::default()
        };
        tokio::spawn(async move {
            let mut open = Vec::new();
            while let Ok((stream, _)) = model.accept().await {
                open.push(stream);
            }
        });
        ModestyRuntime::init(config, modesty_secrets::SecretVault::in_memory()).unwrap()
    }

    async fn spawn(rt: &ModestyRuntime, session: &str) -> String {
        spawn_with(rt, session, None).await
    }

    async fn spawn_with(
        rt: &ModestyRuntime,
        session: &str,
        tx: Option<tokio::sync::mpsc::UnboundedSender<StreamEvent>>,
    ) -> String {
        let req = SubagentSpawnRequest {
            parent_session_id: session.to_string(),
            role: "research".to_string(),
            persona: String::new(),
            prompt: "look around".to_string(),
            context: None,
            read_only: None,
            max_steps: 5,
            execution_timeout_secs: 120,
            model: None,
            thinking_level: None,
            allowed_tools: None,
            cwd: None,
        };
        let id = rt.spawn_subagent_direct(req, tx).await.unwrap().id;
        until(|| async { stored(rt, &id).await == "running" }).await;
        id
    }

    fn run(id: &str, status: &str) -> SubagentInfo {
        serde_json::from_value(serde_json::json!({
            "id": id, "parent_session_id": "chat", "role": "research", "persona": "research",
            "read_only": true, "status": status, "elapsed_ms": 1, "tir_hops": 0,
            "prompt_preview": "", "summary": "",
        }))
        .unwrap()
    }

    async fn stored(rt: &ModestyRuntime, id: &str) -> String {
        let run = rt.sessions.load_subagent_run(id).await.unwrap();
        run.map(|r| r.info.status).unwrap_or_default()
    }

    async fn status(rt: &ModestyRuntime, id: &str) -> String {
        let list = rt.subagents.list().await;
        list.into_iter().find(|i| i.id == id).unwrap().status
    }

    async fn until<F: std::future::Future<Output = bool>>(check: impl Fn() -> F) {
        for _ in 0..400 {
            if check().await {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("did not happen within 4 seconds");
    }

    #[tokio::test]
    async fn another_window_pauses_resumes_and_stops_a_subagent() {
        let tmp = tempfile::tempdir().unwrap();
        let (gateway, tui) = (process(tmp.path()).await, process(tmp.path()).await);
        let id = spawn(&gateway, "chat").await;
        for (action, result) in [("pause", "paused"), ("resume", "running")] {
            let info = tui.control_subagent(&id, action, None).await.unwrap();
            assert_eq!(info.status, result);
            assert_eq!(status(&gateway, &id).await, result);
            assert_eq!(status(&tui, &id).await, result);
        }
        tui.control_subagent(&id, "stop", None).await.unwrap();
        until(|| async { status(&gateway, &id).await == "stopped" }).await;
        until(|| async { status(&tui, &id).await == "stopped" }).await;
        assert_eq!(gateway.subagents.active_count().await, 0);
    }

    #[tokio::test]
    async fn another_window_kills_a_subagent() {
        let tmp = tempfile::tempdir().unwrap();
        let (gateway, tui) = (process(tmp.path()).await, process(tmp.path()).await);
        let id = spawn(&gateway, "chat").await;
        let info = tui.control_subagent(&id, "kill", None).await.unwrap();
        assert_eq!(info.status, "killed");
        assert_eq!(status(&gateway, &id).await, "killed");
        assert_eq!(gateway.subagents.active_count().await, 0);
    }

    #[tokio::test]
    async fn a_kill_from_another_window_reaches_the_stream_that_started_the_subagent() {
        let tmp = tempfile::tempdir().unwrap();
        let (gateway, tui) = (process(tmp.path()).await, process(tmp.path()).await);
        let (tx, mut events) = tokio::sync::mpsc::unbounded_channel();
        let id = spawn_with(&gateway, "chat", Some(tx)).await;
        tui.control_subagent(&id, "kill", None).await.unwrap();
        let mut ends = Vec::new();
        while let Some(event) = events.recv().await {
            if let StreamEvent::SubagentDone { status, .. } = event {
                ends.push(status);
            }
        }
        assert_eq!(ends, ["killed"]);
    }

    #[tokio::test]
    async fn a_subagent_of_this_window_is_controlled_without_the_database() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = process(tmp.path()).await;
        let id = spawn(&rt, "chat").await;
        let broken = rt.sessions.with_conn(|conn| {
            conn.execute_batch("DROP TABLE subagent_runs; DROP TABLE subagent_requests;")?;
            Ok(())
        });
        broken.await.unwrap();
        for (action, result) in [("pause", "paused"), ("kill", "killed")] {
            let info = rt.control_subagent(&id, action, None).await.unwrap();
            assert_eq!(info.status, result);
        }
        assert_eq!(rt.subagents.active_count().await, 0);
    }

    #[tokio::test]
    async fn a_chat_filter_holds_across_processes() {
        let tmp = tempfile::tempdir().unwrap();
        let (gateway, tui) = (process(tmp.path()).await, process(tmp.path()).await);
        let id = spawn(&gateway, "chat").await;
        for action in ["pause", "kill"] {
            let other = tui.subagents.control(&id, Some("other"), action, None);
            let error = other.await.unwrap_err().to_string();
            assert!(error.contains("not found in this session"), "got: {error}");
        }
        assert_eq!(status(&gateway, &id).await, "running");
        let chat = tui.subagents.kill_scoped(&id, Some("chat"), None);
        assert_eq!(chat.await.unwrap().status, "killed");
    }

    #[tokio::test]
    async fn an_owner_without_an_answer_is_reported_and_the_request_withdrawn() {
        let tmp = tempfile::tempdir().unwrap();
        // This store owns the subagent but does not listen, like a build from before requests.
        let old = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let tui = process(tmp.path()).await;
        old.save_subagent_run(&run("sub-1", "running"), &[], &[])
            .await
            .unwrap();
        let error = tui.control_subagent("sub-1", "pause", None).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("nothing was changed"), "got: {error}");
        assert!(!old.subagent_request_is_open("sub-1").await.unwrap());
        assert_eq!(stored(&tui, "sub-1").await, "running");
    }

    #[tokio::test]
    async fn a_subagent_whose_process_ended_counts_as_finished() {
        let tmp = tempfile::tempdir().unwrap();
        let ended = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let tui = process(tmp.path()).await;
        ended
            .save_subagent_run(&run("sub-1", "running"), &[], &[])
            .await
            .unwrap();
        drop(ended);
        let error = tui.control_subagent("sub-1", "pause", None).await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("status=interrupted"), "got: {error}");
        let info = tui.control_subagent("sub-1", "kill", None).await.unwrap();
        assert_eq!(info.status, "interrupted");
        let error = tui.control_subagent("sub-2", "kill", None).await;
        assert!(error.unwrap_err().to_string().contains("not found"));
    }

    #[tokio::test]
    async fn a_subagent_that_moved_to_another_process_is_controlled_there() {
        let tmp = tempfile::tempdir().unwrap();
        let (first, second) = (process(tmp.path()).await, process(tmp.path()).await);
        let id = spawn(&first, "chat").await;
        first.control_subagent(&id, "kill", None).await.unwrap();
        let more = second.steer_subagent(&id, "human", "go on", false, None, None);
        assert!(more.await.unwrap().0);

        assert_eq!(status(&first, &id).await, "running");
        let info = first.control_subagent(&id, "pause", None).await.unwrap();
        assert_eq!(info.status, "paused");
        assert_eq!(status(&second, &id).await, "paused");
    }

    #[tokio::test]
    async fn requests_keep_a_kill_and_end_with_the_run_or_the_owner() {
        let tmp = tempfile::tempdir().unwrap();
        let open = || SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let (owner, window) = (open(), open());
        for id in ["sub-1", "sub-2"] {
            owner
                .save_subagent_run(&run(id, "running"), &[], &[])
                .await
                .unwrap();
            let Some((_, RunOwner::Elsewhere(owner_id))) =
                window.subagent_run_owner(id).await.unwrap()
            else {
                panic!("must belong to the other store");
            };
            for action in ["stop", "kill", "pause"] {
                window
                    .post_subagent_request(id, &owner_id, action)
                    .await
                    .unwrap();
            }
        }
        let kill = |id: &str| (id.to_string(), "kill".to_string());
        let mine = owner.subagent_requests_for_me().await.unwrap();
        assert_eq!(mine, [kill("sub-1"), kill("sub-2")]);
        assert!(window.subagent_requests_for_me().await.unwrap().is_empty());

        // The next run of a subagent starts without the old request.
        let next = owner.claim_subagent_run("sub-1").await.unwrap();
        next.unwrap().keep();
        let mine = owner.subagent_requests_for_me().await.unwrap();
        assert_eq!(mine, [kill("sub-2")]);
        drop(owner);
        window.reconcile_interrupted_subagents().await.unwrap();
        assert!(!window.subagent_request_is_open("sub-2").await.unwrap());
    }

    #[tokio::test]
    async fn the_listener_ends_with_the_last_subagent_and_comes_back() {
        let tmp = tempfile::tempdir().unwrap();
        let (gateway, tui) = (process(tmp.path()).await, process(tmp.path()).await);
        let listening = || async { gateway.subagents.listening.load(Ordering::SeqCst) };
        for _ in 0..2 {
            let id = spawn(&gateway, "chat").await;
            assert!(listening().await);
            tui.control_subagent(&id, "kill", None).await.unwrap();
            until(|| async { !listening().await }).await;
        }
    }

    async fn say(
        rt: &ModestyRuntime,
        id: &str,
        text: &str,
        interrupt: bool,
    ) -> Result<(bool, SubagentInfo)> {
        rt.steer_subagent(id, "human", text, interrupt, None, None)
            .await
    }

    /// What the subagent was told, from the events of the process that runs it.
    async fn heard(rt: &ModestyRuntime, id: &str) -> Vec<String> {
        let detail = rt.subagents.detail(id, None, 200, false).await.unwrap();
        // The worker adds an event without a text when a message interrupts it.
        let steers = detail.events.into_iter().filter(|e| e.kind == "steer");
        steers.map(|e| e.detail).filter(|d| !d.is_empty()).collect()
    }

    #[tokio::test]
    async fn messages_from_another_window_all_arrive_in_order() {
        let tmp = tempfile::tempdir().unwrap();
        let (gateway, tui) = (process(tmp.path()).await, process(tmp.path()).await);
        let id = spawn(&gateway, "chat").await;
        let (resumed, info) = say(&tui, &id, "first", false).await.unwrap();
        assert!(!resumed);
        assert_eq!((info.status.as_str(), info.steering_count), ("running", 1));

        // A message also wakes a paused subagent, as it does in its own window.
        tui.control_subagent(&id, "pause", None).await.unwrap();
        let (a, b) = tokio::join!(say(&tui, &id, "a", false), say(&tui, &id, "b", true));
        assert!(!a.unwrap().0 && !b.unwrap().0);
        assert_eq!(status(&gateway, &id).await, "running");
        let mut last = heard(&gateway, &id).await.split_off(1);
        last.sort();
        assert_eq!(last, ["a", "b"]);
        assert_eq!(heard(&gateway, &id).await[0], "first");
        assert_eq!(gateway.subagents.active_count().await, 1);
        assert_eq!(tui.subagents.active_count().await, 0);
    }

    #[tokio::test]
    async fn a_deleted_chat_leaves_no_subagent_records_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let (gateway, tui) = (process(tmp.path()).await, process(tmp.path()).await);
        let chat = gateway.sessions.create_session("chat").await.unwrap();
        let other = gateway.sessions.create_session("other").await.unwrap();
        let gone = [spawn(&gateway, &chat).await, spawn(&tui, &chat).await];
        let done = spawn(&tui, &chat).await;
        tui.control_subagent(&done, "kill", None).await.unwrap();
        let kept = spawn(&tui, &other).await;

        assert!(gateway.delete_session(&chat).await.unwrap());
        assert_eq!(gateway.subagents.active_count().await, 0);
        assert_eq!(tui.subagents.active_count().await, 1);
        // The last writes of the stopped subagents must not bring a record back.
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        for id in gone.iter().chain([&done]) {
            for rt in [&gateway, &tui] {
                assert_eq!(stored(rt, id).await, "");
                assert!(rt.subagents.list().await.iter().all(|i| i.id != *id));
                let error = rt.control_subagent(id, "kill", None).await;
                assert!(error.unwrap_err().to_string().contains("not found"));
            }
        }
        assert_eq!(status(&gateway, &kept).await, "running");
        assert!(!gateway.delete_session(&chat).await.unwrap());
        // Nothing is left that could name the chat, not even a record without a chat.
        assert_eq!(gateway.subagents.list().await.len(), 1);
    }

    #[tokio::test]
    async fn late_writes_of_a_deleted_chat_are_dropped() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let chat = store.create_session("chat").await.unwrap();
        let mut info = run("sub-1", "running");
        info.parent_session_id = chat.clone();
        store.save_subagent_run(&info, &[], &[]).await.unwrap();
        assert!(store.delete_session(&chat).await.unwrap());
        store.save_subagent_run(&info, &[], &[]).await.unwrap();
        assert!(store.load_subagent_run("sub-1").await.unwrap().is_none());
        // Other chats, and subagents without a chat, are stored as before.
        for parent in ["", "never-stored"] {
            info.parent_session_id = parent.to_string();
            store.save_subagent_run(&info, &[], &[]).await.unwrap();
            assert!(store.load_subagent_run("sub-1").await.unwrap().is_some());
        }

        // The mark goes away in the end, and it does not count for a chat that exists.
        assert_eq!(store.deleted_sessions().await.unwrap().len(), 1);
        let id = chat.clone();
        let again = store.with_conn(move |conn| {
            conn.execute_batch(&format!(
                "INSERT INTO sessions(id, title, created_at, updated_at) VALUES ('{id}', '', '', '')"
            ))?;
            Ok(())
        });
        again.await.unwrap();
        assert!(store.deleted_sessions().await.unwrap().is_empty());
        let old = store.with_conn(|conn| {
            conn.execute_batch(
                "DELETE FROM sessions; UPDATE deleted_sessions SET deleted_at = '2020-01-01'",
            )?;
            Ok(())
        });
        old.await.unwrap();
        store.reconcile_interrupted_subagents().await.unwrap();
        assert!(store.deleted_sessions().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_subagent_that_was_forgotten_stores_no_blank_record() {
        let tmp = tempfile::tempdir().unwrap();
        let rt = process(tmp.path()).await;
        let id = spawn(&rt, "chat").await;
        let handle = rt.subagents.entries.lock().unwrap().remove(&id).unwrap();
        handle.abort_handle.unwrap().abort();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let run = rt.sessions.load_subagent_run(&id).await.unwrap().unwrap();
        assert_eq!(run.info.parent_session_id, "chat");
    }

    #[tokio::test]
    async fn a_message_that_crosses_with_the_end_resumes_the_subagent() {
        let tmp = tempfile::tempdir().unwrap();
        // This store owns the subagent and never takes a message.
        let owner = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let tui = process(tmp.path()).await;
        owner
            .save_subagent_run(&run("sub-1", "running"), &[], &[])
            .await
            .unwrap();
        let ends = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let mut done = run("sub-1", "done");
            done.updated_at = chrono::Utc::now().to_rfc3339();
            owner.save_subagent_run(&done, &[], &[]).await.unwrap();
        };
        let (sent, ()) = tokio::join!(say(&tui, "sub-1", "go on", false), ends);
        assert!(sent.unwrap().0);
        assert_eq!(status(&tui, "sub-1").await, "running");
        assert_eq!(messages(&tui).await, 0);
    }

    #[tokio::test]
    async fn a_message_is_stored_without_secrets_and_withdrawn_without_an_answer() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = SessionStore::open(&tmp.path().join("sessions.db")).unwrap();
        let tui = process(tmp.path()).await;
        owner
            .save_subagent_run(&run("sub-1", "running"), &[], &[])
            .await
            .unwrap();
        tui.redactor.write().unwrap().add_literal("open-sesame-42");
        let seen = async {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            let text = owner.with_conn(|conn| {
                Ok(
                    conn.query_row("SELECT text FROM subagent_messages", [], |r| {
                        r.get::<_, String>(0)
                    })?,
                )
            });
            text.await.unwrap()
        };
        let (sent, text) = tokio::join!(say(&tui, "sub-1", "use open-sesame-42", false), seen);
        assert_eq!(text, "use [REDACTED]");
        let error = sent.unwrap_err().to_string();
        assert!(error.contains("not delivered"), "got: {error}");
        assert_eq!(messages(&tui).await, 0);
    }

    async fn messages(rt: &ModestyRuntime) -> i64 {
        let count = rt.sessions.with_conn(|conn| {
            Ok(conn.query_row("SELECT count(*) FROM subagent_messages", [], |r| r.get(0))?)
        });
        count.await.unwrap()
    }
}
