//! Finds the model that a server on this computer offers, for when none was chosen or installed.

use std::time::Duration;

use serde_json::Value;

use crate::client::BasaltClient;

/// Where model servers for one person usually listen: Ollama, LM Studio, llama.cpp and vLLM.
pub const USUAL_MODEL_SERVERS: [&str; 4] = [
    "http://127.0.0.1:11434/v1",
    "http://127.0.0.1:1234/v1",
    "http://127.0.0.1:8080/v1",
    "http://127.0.0.1:8000/v1",
];

/// A server on this computer that runs answers far sooner.
const SEARCH_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningModel {
    pub base_url: String,
    pub model: String,
    /// The server is Barbatos or one of its predecessors, which can run Modesty's tools itself.
    pub runs_tools: bool,
}

/// The model of `list` to use: `wanted` if it is there, else the first one that can chat.
pub(crate) fn pick(base_url: &str, list: &Value, wanted: &str) -> Option<RunningModel> {
    const NOT_FOR_CHAT: [&str; 6] = ["embed", "rerank", "whisper", "tts", "bge-", "clip"];
    let entries = list.get("data")?.as_array()?;
    let named = || {
        entries.iter().filter_map(|entry| {
            let id = entry.get("id")?.as_str()?.trim();
            (!id.is_empty()).then_some((id, entry))
        })
    };
    let (id, entry) = named().find(|(id, _)| *id == wanted).or_else(|| {
        named().find(|(id, _)| {
            let lower = id.to_ascii_lowercase();
            !NOT_FOR_CHAT.iter().any(|part| lower.contains(part))
        })
    })?;
    let owner = entry.get("owned_by").and_then(Value::as_str).unwrap_or("");
    Some(RunningModel {
        base_url: base_url.to_string(),
        model: id.to_string(),
        runs_tools: ["barbatos", "basalt", "kiln"]
            .iter()
            .any(|name| owner.starts_with(name)),
    })
}

impl BasaltClient {
    /// Asks the server in use and `others` at the same time which models they have. The server in
    /// use goes first, then the order of `others`. `wanted` is preferred over a server's first
    /// model. `others` never get the key or token of the server in use.
    pub async fn find_running_model(&self, wanted: &str, others: &[&str]) -> Option<RunningModel> {
        let own = self.base_url();
        let mut asked = vec![(
            own.clone(),
            self.apply_local_auth(self.http.get(self.models_url())),
        )];
        for url in others.iter().filter(|url| **url != own) {
            asked.push((url.to_string(), self.http.get(format!("{url}/models"))));
        }
        let answers = asked.into_iter().map(|(url, request)| async move {
            let answer = request.timeout(SEARCH_TIMEOUT).send().await.ok()?;
            let list = answer.error_for_status().ok()?.json::<Value>().await.ok()?;
            pick(&url, &list, wanted)
        });
        futures_util::future::join_all(answers)
            .await
            .into_iter()
            .flatten()
            .next()
    }

    /// True when a test or an embedder answers in place of a model server.
    pub fn has_transport_override(&self) -> bool {
        self.active_transport_override().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn picks_a_model_that_can_chat_and_prefers_the_wanted_one() {
        let list = json!({"data": [
            {"id": "nomic-embed-text", "owned_by": "library"},
            {"id": "llama3.3:8b", "owned_by": "library"},
            {"id": "gemma4:12b", "owned_by": "library"},
        ]});
        let first = pick("http://a/v1", &list, "").unwrap();
        assert_eq!(first.model, "llama3.3:8b");
        assert!(!first.runs_tools);
        assert_eq!(
            pick("http://a/v1", &list, "gemma4:12b").unwrap().model,
            "gemma4:12b"
        );
        assert_eq!(
            pick("http://a/v1", &list, "gone").unwrap().model,
            "llama3.3:8b"
        );
    }

    #[test]
    fn knows_barbatos_and_finds_nothing_in_an_empty_list() {
        let list =
            json!({"data": [{"id": "glimmer-1.5-abliterated", "owned_by": "barbatos-glimmer"}]});
        assert!(pick("http://a/v1", &list, "").unwrap().runs_tools);
        for empty in [
            json!({"data": []}),
            json!({}),
            json!({"data": [{"id": " "}]}),
        ] {
            assert_eq!(pick("http://a/v1", &empty, ""), None);
        }
    }

    #[tokio::test]
    async fn other_servers_never_get_the_key() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/v1", listener.local_addr().unwrap());
        let seen = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 4096];
            let read = socket.read(&mut request).await.unwrap();
            let body = r#"{"data":[{"id":"llama3.3:8b","owned_by":"library"}]}"#;
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            socket
                .write_all(format!("{head}{body}").as_bytes())
                .await
                .unwrap();
            String::from_utf8_lossy(&request[..read]).to_ascii_lowercase()
        });
        let client = BasaltClient::new(crate::types::LlmClientConfig {
            base_url: "http://127.0.0.1:9/v1".to_string(),
            ..Default::default()
        });
        client.set_local_api_key(Some("not-for-others".to_string()));
        let found = client.find_running_model("", &[&url]).await.unwrap();
        assert_eq!(
            (found.base_url, found.model),
            (url, "llama3.3:8b".to_string())
        );
        let request = seen.await.unwrap();
        assert!(!request.contains("authorization") && !request.contains("not-for-others"));
    }
}
