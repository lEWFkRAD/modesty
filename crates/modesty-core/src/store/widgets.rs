//! What the widgets on the user's phones show: the values counted with a key and the values that
//! were looked up. The widgets themselves are assets of the kind `widget`.

use std::collections::BTreeSet;

use anyhow::Result;
use chrono::{NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::widgets::{self, Every, Size, Tap, Widget};

use super::SessionStore;

pub(super) const WIDGETS_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS widget_state (
        asset_id TEXT PRIMARY KEY REFERENCES assets(id) ON DELETE CASCADE,
        counted_json TEXT NOT NULL DEFAULT '{}',
        counted_from TEXT,
        found_json TEXT NOT NULL DEFAULT '{}',
        found_ms INTEGER NOT NULL DEFAULT 0,
        tried_ms INTEGER NOT NULL DEFAULT 0,
        fails INTEGER NOT NULL DEFAULT 0,
        on_phone_ms INTEGER NOT NULL DEFAULT 0
    );";

const MAX_LISTED: usize = 100;
/// Highest number a key counts to.
const MAX_COUNT: f64 = 1e9;

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct WidgetState {
    counted: Map<String, Value>,
    counted_from: Option<NaiveDate>,
    /// Key to `[what was looked up, value, when]`: a value is of no use once the widget asks for
    /// something else under the same key.
    found: Map<String, Value>,
    pub(crate) found_ms: i64,
    pub(crate) tried_ms: i64,
    pub(crate) fails: u32,
    pub(crate) on_phone_ms: i64,
}

/// A widget with everything it shows.
#[derive(Debug, Clone)]
pub struct WidgetRecord {
    pub id: String,
    pub version: u32,
    pub session_id: Option<String>,
    pub updated_at: String,
    pub widget: Widget,
    pub(crate) state: WidgetState,
}

/// One line of the list that a phone picks from.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct WidgetInfo {
    pub id: String,
    pub name: String,
    pub size: Size,
    pub version: u32,
    pub updated_at: String,
}

impl WidgetInfo {
    /// The widgets that come with Modesty.
    pub fn ready() -> impl Iterator<Item = Self> {
        widgets::mouse::ready().map(|(id, name, size)| Self {
            id: id.to_string(),
            name: name.to_string(),
            size,
            version: 1,
            updated_at: String::new(),
        })
    }
}

impl WidgetRecord {
    /// One that comes with Modesty and is not kept anywhere.
    pub(crate) fn ready(id: &str, widget: Widget, session_id: Option<String>) -> Self {
        Self {
            id: id.to_string(),
            version: 1,
            session_id,
            updated_at: String::new(),
            widget,
            state: WidgetState::default(),
        }
    }

    /// What each `{key}` stands for on a day, and which keys nobody has looked up yet or not for
    /// so long that the value may be wrong by now.
    pub fn values(&self, today: NaiveDate) -> (Map<String, Value>, BTreeSet<String>) {
        let mut values = self.widget.start.clone();
        if self.widget.counts_from(today) == self.state.counted_from {
            for key in self.widget.counted() {
                if let Some(value) = self.state.counted.get(key) {
                    values.insert(key.to_string(), value.clone());
                }
            }
        }
        let hours = match self.widget.every {
            Every::Never => i64::MAX,
            Every::HalfHour | Every::Hour => 12,
            Every::Morning => 48,
        };
        let oldest = Utc::now().timestamp_millis() - hours.saturating_mul(60 * 60 * 1000);
        let mut missing = BTreeSet::new();
        for (key, fill) in &self.widget.fill {
            match self.state.found.get(key) {
                Some(Value::Array(kept))
                    if kept.len() == 3
                        && kept[0] == fill.what.as_str()
                        && kept[2].as_i64().is_some_and(|at| at >= oldest) =>
                {
                    values.insert(key.clone(), kept[1].clone());
                }
                _ => {
                    values.remove(key);
                    missing.insert(key.clone());
                }
            }
        }
        (values, missing)
    }
}

fn read_state(conn: &Connection, id: &str) -> Result<WidgetState> {
    let map = |raw: String| serde_json::from_str(&raw).unwrap_or_default();
    let state = conn
        .prepare_cached(
            "SELECT counted_json, counted_from, found_json, found_ms, tried_ms, fails, on_phone_ms
             FROM widget_state WHERE asset_id = ?1",
        )?
        .query_row(params![id], |r| {
            Ok(WidgetState {
                counted: map(r.get(0)?),
                counted_from: r
                    .get::<_, Option<String>>(1)?
                    .and_then(|day| day.parse().ok()),
                found: map(r.get(2)?),
                found_ms: r.get(3)?,
                tried_ms: r.get(4)?,
                fails: r.get(5)?,
                on_phone_ms: r.get(6)?,
            })
        })
        .optional()?;
    Ok(state.unwrap_or_default())
}

fn read_record(conn: &Connection, id: &str) -> Result<Option<WidgetRecord>> {
    let row = conn
        .prepare_cached(
            "SELECT a.version_count, a.session_id, a.updated_at, v.content, a.title
             FROM assets a JOIN asset_versions v
               ON v.asset_id = a.id AND v.version = a.version_count
             WHERE a.id = ?1 AND a.kind = 'widget'",
        )?
        .query_row(params![id], |r| {
            Ok((
                r.get::<_, u32>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })
        .optional()?;
    let Some((version, session_id, updated_at, content, title)) = row else {
        return Ok(None);
    };
    let Ok(mut widget) = widgets::read(content.as_deref().unwrap_or_default()) else {
        return Ok(None);
    };
    // The user can give it another name in the list of pieces.
    widget.name = title;
    Ok(Some(WidgetRecord {
        state: read_state(conn, id)?,
        id: id.to_string(),
        version,
        session_id,
        updated_at,
        widget,
    }))
}

fn ensure_state(conn: &Connection, id: &str) -> Result<()> {
    conn.prepare_cached("INSERT OR IGNORE INTO widget_state(asset_id) VALUES (?1)")?
        .execute(params![id])?;
    Ok(())
}

impl SessionStore {
    pub async fn widget(&self, id: &str) -> Result<Option<WidgetRecord>> {
        let id = id.to_string();
        self.with_conn(move |conn| read_record(conn, &id)).await
    }

    /// The user's widgets, newest first.
    pub async fn widgets(&self) -> Result<Vec<WidgetInfo>> {
        self.with_reader(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT a.id, a.title, a.version_count, a.updated_at, v.content
                 FROM assets a JOIN asset_versions v
                   ON v.asset_id = a.id AND v.version = a.version_count
                 WHERE a.kind = 'widget' ORDER BY a.updated_at DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![MAX_LISTED as i64], |r| {
                Ok((
                    WidgetInfo {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        size: Size::Small,
                        version: r.get(2)?,
                        updated_at: r.get(3)?,
                    },
                    r.get::<_, Option<String>>(4)?,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (mut info, content) = row?;
                if let Ok(widget) = widgets::read(content.as_deref().unwrap_or_default()) {
                    info.size = widget.size;
                    out.push(info);
                }
            }
            Ok(out)
        })
        .await
    }

    /// Presses key `n` of a widget on the phone's `today`. Gives back what the key does, or `None`
    /// when there is no such key.
    pub async fn tap_widget(&self, id: &str, n: usize, today: NaiveDate) -> Result<Option<Tap>> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            let Some(record) = read_record(&tx, &id)? else {
                return Ok(None);
            };
            let Some(tap) = record.widget.taps().get(n).map(|t| (*t).clone()) else {
                return Ok(None);
            };
            if let Tap::Add { key, by } = &tap {
                let (values, _) = record.values(today);
                let begin = record.widget.start.get(key).and_then(widgets::number);
                let now = values.get(key).and_then(widgets::number).unwrap_or(0.0);
                // What starts at nothing or more cannot become less than nothing.
                let least = if begin.unwrap_or(0.0) < 0.0 {
                    -MAX_COUNT
                } else {
                    0.0
                };
                let next = (now + by).clamp(least, MAX_COUNT);
                let from = record.widget.counts_from(today);
                let mut counted: Map<String, Value> = if from == record.state.counted_from {
                    record.state.counted.clone()
                } else {
                    Map::new()
                };
                counted.insert(key.clone(), widgets::number_value(next));
                ensure_state(&tx, &id)?;
                tx.execute(
                    "UPDATE widget_state SET counted_json = ?2, counted_from = ?3
                     WHERE asset_id = ?1",
                    params![
                        id,
                        Value::Object(counted).to_string(),
                        from.map(|d| d.to_string())
                    ],
                )?;
            }
            tx.commit()?;
            Ok(Some(tap))
        })
        .await
    }

    /// A phone shows this widget on its home screen. It then outlives the chat it was made in.
    pub async fn widget_is_on_a_phone(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            ensure_state(conn, &id)?;
            conn.execute(
                "UPDATE widget_state SET on_phone_ms = ?2 WHERE asset_id = ?1",
                params![id, Utc::now().timestamp_millis()],
            )?;
            conn.execute(
                "UPDATE assets SET pinned = 1 WHERE id = ?1 AND pinned = 0",
                params![id],
            )?;
            Ok(())
        })
        .await
    }

    /// The widgets that a phone has shown since `since_ms`.
    pub(crate) async fn widgets_on_phones(&self, since_ms: i64) -> Result<Vec<WidgetRecord>> {
        self.with_conn(move |conn| {
            let ids: Vec<String> = conn
                .prepare_cached(
                    "SELECT asset_id FROM widget_state WHERE on_phone_ms > ?1 ORDER BY tried_ms",
                )?
                .query_map(params![since_ms], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            let mut out = Vec::new();
            for id in ids {
                out.extend(read_record(conn, &id)?);
            }
            Ok(out)
        })
        .await
    }

    /// Keeps what a lookup found, each value with the sentence that asked for it.
    pub(crate) async fn keep_found_values(
        &self,
        id: &str,
        found: Vec<(String, String, Value)>,
        all: bool,
    ) -> Result<()> {
        let id = id.to_string();
        self.with_conn(move |conn| {
            let tx = conn.transaction()?;
            ensure_state(&tx, &id)?;
            let mut kept = read_state(&tx, &id)?;
            let now = Utc::now().timestamp_millis();
            for (key, what, value) in found {
                kept.found
                    .insert(key, serde_json::json!([what, value, now]));
            }
            tx.execute(
                "UPDATE widget_state SET found_json = ?2, tried_ms = ?3,
                     found_ms = CASE WHEN ?4 THEN ?3 ELSE found_ms END,
                     fails = CASE WHEN ?4 THEN 0 ELSE fails + 1 END
                 WHERE asset_id = ?1",
                params![id, Value::Object(kept.found).to_string(), now, all],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::ChatMessage;

    fn say(role: &str, content: String) -> ChatMessage {
        ChatMessage {
            role: role.into(),
            content,
            reasoning_content: None,
            tool_call_id: None,
            name: None,
            tool_calls: None,
            images: None,
            tir_hops: None,
        }
    }

    fn empty() -> (tempfile::TempDir, SessionStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::open(&dir.path().join("sessions.db")).unwrap();
        (dir, store)
    }

    fn widget(goal: u32, ask: &str) -> String {
        format!(
            r#"```widget
{{"name": "Water", "size": "medium", "values": {{"done": 0, "tip": "Sip"}}, "resets": "day",
 "fill": {{"tip": {{"from": "mine", "what": "{ask}"}}}}, "every": "hour",
 "body": [{{"part": "text", "text": "{{done}} of {goal}. {{tip}}"}},
          {{"part": "button", "text": "Add", "do": {{"add": "done", "by": 1}}}},
          {{"part": "button", "text": "Undo", "do": {{"add": "done", "by": -1}}}},
          {{"part": "button", "text": "Ask", "do": {{"say": "How am I doing?"}}}}]}}
```"#
        )
    }

    async fn made(store: &SessionStore, content: String) -> (String, String) {
        let chat = store.create_session("Health").await.unwrap();
        store
            .append_message(&chat, &say("assistant", content))
            .await
            .unwrap();
        let id = store.widgets().await.unwrap()[0].id.clone();
        (chat, id)
    }

    fn day(raw: &str) -> NaiveDate {
        raw.parse().unwrap()
    }

    #[tokio::test]
    async fn keys_count_for_one_day() {
        let (_dir, store) = empty();
        let (_, id) = made(&store, widget(8, "a tip")).await;
        let (monday, tuesday) = (day("2026-12-28"), day("2026-12-29"));
        let done = |record: &WidgetRecord, on| record.values(on).0["done"].clone();

        for _ in 0..3 {
            store.tap_widget(&id, 0, monday).await.unwrap().unwrap();
        }
        let record = store.widget(&id).await.unwrap().unwrap();
        assert_eq!(done(&record, monday), 3);
        assert_eq!(done(&record, tuesday), 0);

        // It starts again the next day, and does not go below its start.
        store.tap_widget(&id, 0, tuesday).await.unwrap().unwrap();
        store.tap_widget(&id, 1, tuesday).await.unwrap().unwrap();
        store.tap_widget(&id, 1, tuesday).await.unwrap().unwrap();
        let record = store.widget(&id).await.unwrap().unwrap();
        assert_eq!(done(&record, tuesday), 0);

        let said = store.tap_widget(&id, 2, tuesday).await.unwrap();
        assert_eq!(said, Some(Tap::Say("How am I doing?".into())));
        assert_eq!(store.tap_widget(&id, 3, tuesday).await.unwrap(), None);
        assert_eq!(store.tap_widget("ast_no", 0, tuesday).await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_changed_widget_stays_the_same_one() {
        let (_dir, store) = empty();
        let (chat, id) = made(&store, widget(8, "a tip")).await;
        let today = day("2026-12-28");
        store.tap_widget(&id, 0, today).await.unwrap();
        let found = vec![("tip".into(), "a tip".into(), Value::from("Drink"))];
        store.keep_found_values(&id, found, true).await.unwrap();
        let record = store.widget(&id).await.unwrap().unwrap();
        assert_eq!(record.values(today).0["tip"], "Drink");

        let store_new = |content| {
            let (store, chat) = (store.clone(), chat.clone());
            async move {
                store
                    .append_message(&chat, &say("assistant", content))
                    .await
                    .unwrap();
            }
        };
        store_new(widget(10, "a tip")).await;
        let all = store.widgets().await.unwrap();
        assert_eq!((all.len(), all[0].version, &all[0].id), (1, 2, &id));
        assert_eq!((all[0].name.as_str(), all[0].size), ("Water", Size::Medium));
        let record = store.widget(&id).await.unwrap().unwrap();
        let (values, missing) = record.values(today);
        assert_eq!(
            (&values["done"], &values["tip"]),
            (&1.into(), &"Drink".into())
        );
        assert!(missing.is_empty());

        // It asks for something else now, so the old answer is of no use.
        store_new(widget(10, "a joke")).await;
        let record = store.widget(&id).await.unwrap().unwrap();
        let (values, missing) = record.values(today);
        assert!(values.get("tip").is_none() && missing.contains("tip"));
    }

    #[tokio::test]
    async fn two_widgets_of_one_chat_are_not_versions_of_each_other() {
        let (_dir, store) = empty();
        let (chat, _) = made(&store, widget(8, "a tip")).await;
        let other = widget(8, "a tip").replace("Water", "Tea");
        store
            .append_message(&chat, &say("assistant", other))
            .await
            .unwrap();
        assert_eq!(store.widgets().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn a_widget_on_a_phone_outlives_its_chat() {
        let (_dir, store) = empty();
        let (chat, id) = made(&store, widget(8, "a tip")).await;
        let (other_chat, other) = made(&store, widget(9, "a tip")).await;
        assert_ne!(id, other);
        store.widget_is_on_a_phone(&id).await.unwrap();
        store
            .tap_widget(&other, 0, day("2026-12-28"))
            .await
            .unwrap();
        store.delete_session(&chat).await.unwrap();
        store.delete_session(&other_chat).await.unwrap();
        let left: Vec<String> = store
            .widgets()
            .await
            .unwrap()
            .into_iter()
            .map(|w| w.id)
            .collect();
        assert_eq!(left, [id]);
        assert_eq!(store.widgets_on_phones(0).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn an_old_answer_is_no_answer() {
        let (_dir, store) = empty();
        let (_, id) = made(&store, widget(8, "a tip")).await;
        let found = vec![("tip".into(), "a tip".into(), Value::from("Drink"))];
        store.keep_found_values(&id, found, true).await.unwrap();
        let mut record = store.widget(&id).await.unwrap().unwrap();
        let old = Utc::now().timestamp_millis() - 13 * 60 * 60 * 1000;
        record.state.found["tip"][2] = old.into();
        assert!(record.values(day("2026-12-28")).1.contains("tip"));
    }
}
