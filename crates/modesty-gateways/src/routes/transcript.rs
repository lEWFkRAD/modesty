//! The chat view of a session (`GET /api/sessions/{id}/messages?view=chat`) and its pictures.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
};
use modesty_core::{ChatImage, ChatPage, ChatPageRequest, ModestyRuntime};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::Deserialize;
use serde_json::{json, Map, Value};

/// Most rows in one page, whatever the client asks for.
const MAX_PAGE_ROWS: usize = 200;

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MessagesQuery {
    /// `chat` turns on everything below. Without it the reply is the full transcript.
    pub(crate) view: Option<String>,
    limit: Option<usize>,
    before: Option<i64>,
    after: Option<String>,
    /// `1` adds `chars` and `last_prompt` to a page that comes with `reset`.
    summary: Option<u8>,
}

impl MessagesQuery {
    pub(crate) fn chat_page_request(self) -> ChatPageRequest {
        ChatPageRequest {
            limit: self.limit.map(|n| n.clamp(1, MAX_PAGE_ROWS)),
            before: self.before,
            after: self.after,
            summary: self.summary == Some(1),
        }
    }
}

pub(crate) fn chat_page_json(session_id: &str, page: ChatPage) -> Value {
    let session = utf8_percent_encode(session_id, NON_ALPHANUMERIC).to_string();
    let messages: Vec<Value> = page
        .messages
        .into_iter()
        .map(|m| {
            let mut row = Map::new();
            row.insert("id".into(), json!(m.id));
            row.insert("role".into(), json!(m.role));
            row.insert("content".into(), json!(m.content));
            if let Some(reasoning) = m.reasoning_content {
                row.insert("reasoning_content".into(), json!(reasoning));
            }
            if !m.tir_hops.is_empty() {
                row.insert("tir_hops".into(), json!(m.tir_hops));
            }
            if !m.images.is_empty() {
                let urls: Vec<String> = m
                    .images
                    .into_iter()
                    .map(|image| match image {
                        ChatImage::Stored(n) => format!(
                            "/api/sessions/{session}/messages/{}/images/{n}?v={}",
                            m.id, m.version
                        ),
                        ChatImage::Other(url) => url,
                    })
                    .collect();
                row.insert("images".into(), json!(urls));
            }
            if !m.attachments.is_empty() {
                let files: Vec<Value> = m
                    .attachments
                    .into_iter()
                    .map(|a| json!({ "path": a.path, "label": a.label }))
                    .collect();
                row.insert("attachments".into(), json!(files));
            }
            Value::Object(row)
        })
        .collect();
    let mut reply = json!({
        "messages": messages,
        "cursor": page.cursor,
        "total": page.total,
        "older": page.older,
        "reset": page.reset,
    });
    if let Some(summary) = page.summary {
        reply["chars"] = json!(summary.chars);
        reply["last_prompt"] = json!(summary.last_prompt);
    }
    reply
}

#[derive(Deserialize)]
pub(crate) struct ImageQuery {
    #[serde(default)]
    v: String,
}

pub(crate) async fn api_message_image(
    State(rt): State<Arc<ModestyRuntime>>,
    Path((session_id, message_id, index)): Path<(String, i64, usize)>,
    Query(q): Query<ImageQuery>,
) -> Result<axum::response::Response, (StatusCode, String)> {
    let image = rt
        .sessions
        .message_image(&session_id, message_id, index, &q.v)
        .await
        .map_err(|e| {
            tracing::warn!(session_id = %session_id, message_id, error = %e, "image load failed");
            (StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
        })?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "image not found".to_string()))?;
    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(image.mime));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // An SVG opened by itself is a page. This one may do nothing but draw.
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'; style-src 'unsafe-inline'"),
    );
    // The version changes if the message does, so a versioned link can be kept for good.
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if image.version_matches {
            "private, max-age=31536000, immutable"
        } else {
            "private, no-cache"
        }),
    );
    Ok((headers, image.bytes).into_response())
}

#[cfg(test)]
mod tests {
    use axum::body::{to_bytes, Body};
    use axum::http::{Request, Response, StatusCode};
    use base64::Engine as _;
    use modesty_core::{ChatMessage, GatewayAuth, ModestyConfig, ModestyRuntime};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    const TOKEN: &str = "chat-view-test-token";

    struct Gateway {
        app: axum::Router,
        sid: String,
        full: Vec<ChatMessage>,
        _dir: tempfile::TempDir,
    }

    fn msg(role: &str, content: &str) -> ChatMessage {
        serde_json::from_value(json!({ "role": role, "content": content })).unwrap()
    }

    fn data_url(mime: &str, bytes: &[u8]) -> String {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        format!("data:{mime};base64,{data}")
    }

    async fn gateway() -> Gateway {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gateway_token"), TOKEN).unwrap();
        let cfg = ModestyConfig {
            data_dir: dir.path().to_string_lossy().to_string(),
            gateway_auth: GatewayAuth::On,
            ..ModestyConfig::default()
        };
        let vault = modesty_secrets::SecretVault::open_or_create_auto(dir.path(), None).unwrap();
        let rt = ModestyRuntime::init(cfg, vault).unwrap();
        let sid = rt.sessions.create_session("chat").await.unwrap();
        let mut picture = msg("user", "look");
        picture.images = Some(vec![
            data_url("image/png", b"png bytes"),
            data_url("image/svg+xml", b"<svg><script>1</script></svg>"),
            data_url("text/html", b"<script>1</script>"),
        ]);
        let mut calls = msg("assistant", "");
        calls.tool_calls = Some(json!([{"id": "c1", "type": "function",
            "function": {"name": "read_file", "arguments": "{}"}}]));
        let mut result = msg("tool", "tool output");
        result.tool_call_id = Some("c1".into());
        result.name = Some("read_file".into());
        for m in [picture, calls, result, msg("assistant", "a cat")] {
            rt.sessions.append_message(&sid, &m).await.unwrap();
        }
        let full = rt.sessions.get_messages(&sid).await.unwrap();
        Gateway {
            app: crate::build_router(rt),
            sid,
            full,
            _dir: dir,
        }
    }

    impl Gateway {
        async fn send(&self, path: &str, headers: &[(&str, &str)]) -> Response<Body> {
            let mut req = Request::get(path);
            for (name, value) in headers {
                req = req.header(*name, *value);
            }
            let req = req.body(Body::empty()).unwrap();
            self.app.clone().oneshot(req).await.unwrap()
        }

        async fn get(&self, path: &str) -> Response<Body> {
            let bearer = format!("Bearer {TOKEN}");
            self.send(
                path,
                &[("host", "127.0.0.1:8790"), ("authorization", &bearer)],
            )
            .await
        }

        async fn chat(&self, query: &str) -> Value {
            let path = format!("/api/sessions/{}/messages?view=chat{query}", self.sid);
            let resp = self.get(&path).await;
            assert_eq!(resp.status(), StatusCode::OK);
            serde_json::from_slice(&body(resp).await).unwrap()
        }
    }

    async fn body(resp: Response<Body>) -> Vec<u8> {
        to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec()
    }

    #[tokio::test]
    async fn the_reply_without_parameters_is_unchanged() {
        let gw = gateway().await;
        let path = format!("/api/sessions/{}/messages", gw.sid);
        let resp = gw.get(&path).await;
        assert_eq!(resp.headers()["content-type"], "application/json");
        assert!(!resp.headers().contains_key("etag"));
        let png = data_url("image/png", b"png bytes");
        let svg = data_url("image/svg+xml", b"<svg><script>1</script></svg>");
        let html = data_url("text/html", b"<script>1</script>");
        let part = |url: &str| format!(r#"{{"image_url":{{"url":"{url}"}},"type":"image_url"}}"#);
        let want = format!(
            concat!(
                r#"[{{"role":"user","content":[{{"text":"look","type":"text"}},{},{},{}]}},"#,
                r#"{{"role":"assistant","content":"","tool_calls":[{{"function":{{"arguments":"{{}}","name":"read_file"}},"id":"c1","type":"function"}}]}},"#,
                r#"{{"role":"tool","content":"tool output","tool_call_id":"c1","name":"read_file"}},"#,
                r#"{{"role":"assistant","content":"a cat"}}]"#
            ),
            part(&png),
            part(&svg),
            part(&html)
        );
        let got = body(resp).await;
        assert_eq!(String::from_utf8(got.clone()).unwrap(), want);
        assert_eq!(got, serde_json::to_vec(&gw.full).unwrap());
        // Parameters this route has never known, and the new ones without `view`.
        let other = gw.get(&format!("{path}?_=1&after=x&before=1")).await;
        assert_eq!(body(other).await, got);
    }

    #[tokio::test]
    async fn the_chat_view_has_links_and_no_tool_output() {
        let gw = gateway().await;
        let page = gw.chat("&limit=10").await;
        let text = page.to_string();
        assert!(!text.contains("tool output") && !text.contains("base64"));
        assert_eq!(page["messages"].as_array().unwrap().len(), 2);
        assert_eq!(page["total"], 4);
        assert_eq!(page["reset"], true);

        let cursor = page["cursor"].as_str().unwrap();
        let next = gw.chat(&format!("&limit=10&after={cursor}")).await;
        assert_eq!(next["messages"], json!([]));
        assert_eq!(next["reset"], false);

        let tail = gw.chat("&limit=1").await;
        let older = tail["older"].as_i64().unwrap();
        let above = gw.chat(&format!("&limit=1&before={older}")).await;
        assert_eq!(above["messages"][0], page["messages"][0]);
        assert_eq!(above["older"], Value::Null);

        // The question is on the page above, so the summary carries it.
        let summed = gw.chat("&limit=1&summary=1").await;
        assert_eq!(summed["chars"], "look".len() + "a cat".len());
        assert_eq!(summed["last_prompt"], "look");
        assert!(tail.get("chars").is_none());

        for (path, status) in [
            (format!("/api/sessions/{}/messages?view=x", gw.sid), 400),
            ("/api/sessions/none/messages?view=chat".into(), 404),
        ] {
            assert_eq!(gw.get(&path).await.status(), status, "{path}");
        }
    }

    #[tokio::test]
    async fn pictures_are_served_as_pictures_only_and_cached() {
        let gw = gateway().await;
        let page = gw.chat("").await;
        let links = page["messages"][0]["images"].as_array().unwrap();
        let link = |n: usize| links[n].as_str().unwrap();

        let png = gw.get(link(0)).await;
        assert_eq!(png.status(), StatusCode::OK);
        assert_eq!(png.headers()["content-type"], "image/png");
        assert_eq!(png.headers()["x-content-type-options"], "nosniff");
        assert_eq!(
            png.headers()["cache-control"],
            "private, max-age=31536000, immutable"
        );
        assert_eq!(body(png).await, b"png bytes");

        let svg = gw.get(link(1)).await;
        assert_eq!(svg.headers()["content-type"], "image/svg+xml");
        let csp = svg.headers()["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("sandbox") && !csp.contains("allow-scripts"));

        // Saved as an image, but not one.
        assert_eq!(gw.get(link(2)).await.status(), StatusCode::NOT_FOUND);

        let (bare, _) = link(0).split_once('?').unwrap();
        for stale in [bare.to_string(), format!("{bare}?v=old")] {
            let resp = gw.get(&stale).await;
            assert_eq!(resp.headers()["cache-control"], "private, no-cache");
        }
    }

    #[tokio::test]
    async fn pictures_need_the_same_token_and_host_as_the_messages() {
        let gw = gateway().await;
        let page = gw.chat("").await;
        let image = page["messages"][0]["images"][0].as_str().unwrap();
        let messages = format!("/api/sessions/{}/messages?view=chat", gw.sid);
        let bearer = format!("Bearer {TOKEN}");
        let cookie = format!("modesty_session={TOKEN}");
        let local = ("host", "127.0.0.1:8790");
        for path in [image, &messages] {
            let in_url = format!("{path}&token={TOKEN}");
            assert_eq!(gw.send(path, &[local]).await.status(), 401, "{path}");
            assert_eq!(gw.send(&in_url, &[local]).await.status(), 401, "{path}");
            let evil = [("host", "evil.example"), ("authorization", &bearer[..])];
            assert_eq!(gw.send(path, &evil).await.status(), 403, "{path}");
            let signed_in = [local, ("cookie", &cookie[..])];
            assert_eq!(gw.send(path, &signed_in).await.status(), 200, "{path}");
        }
        let elsewhere = image.replacen(&gw.sid.replace('-', "%2D"), "other", 1);
        assert_ne!(elsewhere, image);
        assert_eq!(gw.get(&elsewhere).await.status(), 404);
    }
}
