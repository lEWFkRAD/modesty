//! Explicit local dictation. No shell, audio files, redirects or remote fallback.
use crate::AppState;
use std::{process::Stdio, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::oneshot,
};

type Answer = Result<String, &'static str>;
pub(crate) struct Take {
    stop: Option<oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<Answer>,
}
impl Drop for Take {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn parse(bytes: &[u8]) -> Answer {
    let value =
        serde_json::from_slice::<serde_json::Value>(bytes).map_err(|_| "Invalid transcript")?;
    let text = crate::sanitize_single_line(value["text"].as_str().unwrap_or_default())
        .trim()
        .to_owned();
    if text.is_empty() {
        Err("No speech detected")
    } else if text.starts_with('/') {
        Err("Voice commands are disabled")
    } else {
        Ok(text)
    }
}
async fn record(mut stop: oneshot::Receiver<()>) -> Answer {
    let mut recorder = Command::new("arecord")
        .args([
            "-q", "-t", "raw", "-f", "S16_LE", "-r", "16000", "-c", "1", "-d", "30",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Dictation needs arecord")?;
    let mut pipe = recorder.stdout.take().ok_or("No microphone")?.take(960000);
    let mut audio = Vec::new();
    tokio::select! {
       result=pipe.read_to_end(&mut audio)=>{result.map_err(|_|"Microphone unavailable")?;},
       result=&mut stop=>{result.map_err(|_|"Cancelled")?;},
       _=tokio::time::sleep(Duration::from_secs(31))=>return Err("Microphone timeout"),
    }
    let _ = recorder.kill().await;
    if audio.len() < 3200 {
        return Err("No microphone audio");
    }
    let mut client = Command::new("curl")
        .args([
            "-q",
            "--noproxy",
            "*",
            "-fsS",
            "--max-time",
            "15",
            "--max-filesize",
            "65536",
            "-H",
            "Content-Type: application/octet-stream",
            "--data-binary",
            "@-",
            "http://127.0.0.1:8120/stt/pcm?sample_rate=16000&vad_filter=false&partial=false",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Dictation needs curl")?;
    let mut input = client.stdin.take().ok_or("STT input unavailable")?;
    input
        .write_all(&audio)
        .await
        .map_err(|_| "Local STT unavailable")?;
    drop(input);
    let out = client.wait_with_output().await.map_err(|_| "STT failed")?;
    if !out.status.success() {
        return Err("Local STT unavailable on port 8120");
    }
    parse(&out.stdout)
}
pub(crate) fn toggle(s: &mut AppState) {
    if let Some(t) = s.ease.take.as_mut() {
        if let Some(tx) = t.stop.take() {
            let _ = tx.send(());
        }
        return;
    }
    if !cfg!(target_os = "linux") || std::env::var_os("SSH_CONNECTION").is_some() {
        s.set_toast_status("F8 needs a local Linux microphone", Duration::from_secs(4));
        return;
    }
    if s.is_streaming()
        || s.active_scope.as_ref().is_some_and(|c| c.no_rsi_export)
        || !s.input.is_empty()
    {
        s.set_toast_status(
            "F8 needs an empty, idle, unrestricted composer",
            Duration::from_secs(4),
        );
        return;
    }
    let (tx, rx) = oneshot::channel();
    s.ease.take = Some(Take {
        stop: Some(tx),
        task: tokio::spawn(record(rx)),
    });
}
pub(crate) async fn finish(s: &mut AppState) {
    if s.pending().is_some() || s.modal.is_some() || s.is_streaming() || !s.input.is_empty() {
        s.ease.take = None;
        return;
    }
    if s.ease.take.as_ref().is_some_and(|t| t.task.is_finished()) {
        let Some(mut take) = s.ease.take.take() else {
            return;
        };
        let result = (&mut take.task)
            .await
            .unwrap_or(Err("Dictation interrupted"));
        let notice = match result {
            Ok(text) => {
                s.insert_pasted(&text);
                "Dictation ready · review before sending"
            }
            Err(e) => e,
        };
        s.set_toast_status(notice, Duration::from_secs(4));
    }
}
#[test]
fn dictation_never_dispatches_commands() {
    assert!(parse(br#"{"text":" /auto on"}"#).is_err());
    assert_eq!(parse(br#"{"text":" hello "}"#).unwrap(), "hello");
    assert!(parse(b"{}").is_err());
}
