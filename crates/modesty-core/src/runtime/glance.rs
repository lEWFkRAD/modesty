//! What the ready-made widgets on a phone show: what Modesty works on, and what waits for the
//! user's yes.

use serde::Serialize;

use crate::store::{Asset, WidgetRecord};
use crate::widgets::mouse;

use super::ModestyRuntime;

const MAX_ITEMS: usize = 6;
const MAX_CHARS: usize = 90;

#[derive(Debug, Clone, Serialize)]
pub struct GlanceWork {
    /// The chat it happens in.
    pub session_id: String,
    pub chat: String,
    /// What was asked.
    pub what: String,
    pub started_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GlanceAsk {
    pub id: String,
    pub session_id: String,
    pub what: String,
    /// Can be answered from the home screen. False when the user has to see all of it first.
    pub quick: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Glance {
    pub working: Vec<GlanceWork>,
    /// How many helpers are at work.
    pub helpers: usize,
    pub waiting: Vec<GlanceAsk>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub piece: Option<Asset>,
}

fn short(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_CHARS {
        return line;
    }
    let cut: String = line.chars().take(MAX_CHARS - 1).collect();
    format!("{}…", cut.trim_end())
}

impl ModestyRuntime {
    /// A widget that comes with Modesty, as it looks now. `None` when no such widget comes with it.
    pub async fn ready_widget(
        &self,
        id: &str,
        clock: chrono::NaiveDateTime,
    ) -> anyhow::Result<Option<WidgetRecord>> {
        let Some(size) = mouse::size_of(id) else {
            return Ok(None);
        };
        let shown = mouse::at(size, &self.glance().await?, clock);
        Ok(shown.map(|(widget, chat)| WidgetRecord::ready(id, widget, chat)))
    }

    pub async fn glance(&self) -> anyhow::Result<Glance> {
        let now = chrono::Utc::now().timestamp_millis();
        let turns = self.sessions.other_turns("", now).await?;
        let working = turns
            .into_iter()
            // Words from outside the user's own apps are not shown on the home screen.
            .filter(|t| t.outcome.is_none() && t.own_app)
            .take(MAX_ITEMS)
            .map(|t| GlanceWork {
                what: self.scrub(&short(&t.ask)),
                chat: short(&t.title),
                session_id: t.session_id,
                started_ms: t.started_ms,
            })
            .collect();
        let waiting = self
            .effects
            .list_pending()
            .into_iter()
            .take(MAX_ITEMS)
            .map(|p| GlanceAsk {
                what: self.scrub(&short(&p.summary)),
                id: p.id,
                session_id: p.session_id,
                quick: false,
            })
            .collect();
        let helpers = self.sessions.working_subagents("", now).await?;
        let pieces = self
            .sessions
            .list_assets(crate::store::AssetQuery {
                limit: 40,
                ..Default::default()
            })
            .await?;
        Ok(Glance {
            working,
            helpers: helpers.iter().filter(|h| h.running).count(),
            waiting,
            piece: pieces.0.into_iter().find(|a| a.kind != "widget"),
        })
    }
}
