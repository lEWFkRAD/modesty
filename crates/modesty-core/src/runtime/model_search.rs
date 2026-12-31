//! Which model Modesty uses when nobody has chosen or installed one: the one that it finds
//! running on this computer, or none.

use std::time::{Duration, Instant};

use modesty_llm::{BasaltClient, USUAL_MODEL_SERVERS};

use super::*;

/// How often the servers are asked again while there is no model.
const LOOK_AGAIN_AFTER: Duration = Duration::from_secs(3);
/// How often a found model is checked. Its server may have been stopped or given another model.
const CHECK_FOUND_AFTER: Duration = Duration::from_secs(20);

/// How long a page that only shows the model waits for a search. A server that runs answers sooner,
/// and one that hangs must not hold up the page.
const SHOW_WITHIN: Duration = Duration::from_millis(250);

/// What a person reads when a message can't be answered because there is no model.
const NO_MODEL: &str = "There is no model yet. Install one in Settings under Model, start \
     your own model server (Ollama, LM Studio, llama.cpp), or connect a cloud model.";

#[derive(Default)]
pub(super) struct ModelSearch {
    /// The model in use was found running. It is not written to the settings.
    found: bool,
    /// How many searches in a row found nothing.
    misses: u32,
    last: Option<Instant>,
}

/// The model that `cfg` names. Without one, the model that runs on this computer, and `basalt`
/// then talks to the server that has it. Empty when there is none.
pub async fn find_model_for(cfg: &ModestyConfig, basalt: &BasaltClient) -> String {
    if !cfg.model.trim().is_empty() {
        return cfg.model.clone();
    }
    look_for_running(cfg, basalt, "").await.unwrap_or_default()
}

/// Finds a running model, `wanted` if it is still there, and points `basalt` at its server.
async fn look_for_running(
    cfg: &ModestyConfig,
    basalt: &BasaltClient,
    wanted: &str,
) -> Option<String> {
    // Somebody who set another address or a key wants that server and no other.
    let others: &[&str] =
        if crate::config::is_default_base_url(&cfg.base_url) && cfg.api_key.is_none() {
            &USUAL_MODEL_SERVERS
        } else {
            &[]
        };
    let running = basalt.find_running_model(wanted, others).await?;
    let tir_mode = if running.runs_tools {
        cfg.tir_mode.as_str()
    } else {
        "off"
    };
    point_at(cfg, basalt, &running.base_url, tir_mode);
    Some(running.model)
}

fn point_at(cfg: &ModestyConfig, basalt: &BasaltClient, base_url: &str, tir_mode: &str) {
    let base_url = base_url.trim_end_matches('/');
    if basalt.base_url() != base_url {
        if base_url == cfg.base_url.trim().trim_end_matches('/') {
            basalt.set_base_url(base_url);
        } else {
            basalt.use_found_server(base_url);
        }
    }
    if basalt.tir_mode() != tir_mode {
        basalt.set_tir_mode(tir_mode);
    }
}

impl ModestyRuntime {
    /// The model in use. When none was chosen or installed, this looks for one that runs on this
    /// computer. Empty when there is none.
    pub async fn find_model(&self) -> String {
        if self.basalt.has_transport_override() {
            return self.active_model().await;
        }
        let mut search = self.model_search.lock().await;
        let current = self.active_model().await;
        if !current.is_empty() && !search.found {
            return current;
        }
        let pause = if search.found && search.misses == 0 {
            CHECK_FOUND_AFTER
        } else {
            LOOK_AGAIN_AFTER
        };
        if search.last.is_some_and(|last| last.elapsed() < pause) {
            return current;
        }
        let running = look_for_running(&self.config, &self.basalt, &current).await;
        search.last = Some(Instant::now());
        let model = match running {
            Some(model) => {
                search.misses = 0;
                model
            }
            None => {
                search.misses += 1;
                // One slow answer does not take the model away.
                if search.found && search.misses == 1 {
                    return current;
                }
                let (cfg, basalt) = (&self.config, &self.basalt);
                point_at(cfg, basalt, &cfg.base_url, &cfg.tir_mode);
                String::new()
            }
        };
        search.found = !model.is_empty();
        if model != current {
            tracing::info!(%model, server = %self.basalt.base_url(), "looked for a running model");
            *self.live_model.write().await = model.clone();
        }
        model
    }

    /// The model that answers now, or what to tell the person when there is none.
    pub async fn need_model(&self) -> Result<String> {
        let model = self.find_model().await;
        if model.is_empty() && !self.basalt.has_transport_override() {
            anyhow::bail!(NO_MODEL);
        }
        Ok(model)
    }

    /// The model to show on a page. A slow search goes on without the page.
    pub async fn model_to_show(self: &Arc<Self>) -> String {
        let rt = Arc::clone(self);
        let search = tokio::spawn(async move { rt.find_model().await });
        match tokio::time::timeout(SHOW_WITHIN, search).await {
            Ok(Ok(model)) => model,
            _ => self.active_model().await,
        }
    }

    /// Uses the model that a person picked and puts it into `cfg`, which is saved next.
    pub async fn choose_model(&self, model: &str, cfg: &mut ModestyConfig) {
        let model = model.trim();
        let mut search = self.model_search.lock().await;
        // The settings page sends the shown name back. That is no choice of a found model.
        if model.is_empty() || (search.found && model == self.active_model().await) {
            drop(search);
            return self.keep_model_in(cfg).await;
        }
        if std::mem::take(&mut search.found) && !self.basalt.model_profile(model).is_cloud {
            cfg.base_url = self.basalt.base_url();
            cfg.tir_mode = self.basalt.tir_mode();
        }
        *self.live_model.write().await = model.to_string();
        cfg.model = model.to_string();
    }

    /// Puts the model in use into `cfg`, which is saved next. A found one stays out, so the next
    /// start looks again.
    pub async fn keep_model_in(&self, cfg: &mut ModestyConfig) {
        let found = self.model_search.lock().await.found;
        cfg.model = if found {
            String::new()
        } else {
            self.active_model().await
        };
    }

    pub(super) async fn forget_found_model(&self) {
        self.model_search.lock().await.found = false;
    }
}

#[cfg(test)]
#[path = "model_search_tests.rs"]
mod tests;
