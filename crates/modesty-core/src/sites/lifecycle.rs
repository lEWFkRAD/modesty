use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use chrono::Utc;
use modesty_effects::EffectPolicy;
use tracing::{info, warn};

use super::supervisor::wait_for_local_port;
use super::types::{
    AdoptSiteRequest, CreateSiteRequest, RouteMode, SiteExposure, SiteKind, SiteLogsResult,
    SiteProcessState, SiteProcessStatus, SiteRecord, SiteView, UpdateSiteRequest,
};
use super::validation::{
    allocate_next_port, check_command_allowed, is_sensitive_static_dir, route_matches_record,
    titleize_slug, upsert_record, validate_external_url, validate_loopback_upstream,
    validate_mount_path, validate_slug, validate_static_dir, write_site_files,
};
use super::{TailscaleSitesManager, ALLOWED_FUNNEL_PORTS, MAX_LOG_RING_LINES};

impl TailscaleSitesManager {
    pub async fn create_or_deploy(
        &self,
        req: CreateSiteRequest,
        policy: &EffectPolicy,
    ) -> Result<SiteView> {
        let slug = validate_slug(&req.slug)?;
        let kind = req.kind.unwrap_or_else(|| {
            if req
                .external_url
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                SiteKind::External
            } else if req.local_port.is_some()
                || req
                    .upstream_url
                    .as_deref()
                    .is_some_and(|s| !s.trim().is_empty())
                || req.command.as_deref().is_some_and(|s| !s.trim().is_empty())
            {
                SiteKind::Proxy
            } else {
                SiteKind::Static
            }
        });

        let exposure = req.exposure.unwrap_or(SiteExposure::Tailnet);
        if exposure == SiteExposure::Funnel && !req.confirm_funnel {
            bail!(
                "Funnel exposes a site to the public internet. Set confirm_funnel=true to confirm public exposure, or omit exposure to keep it tailnet-only."
            );
        }
        if kind == SiteKind::Proxy && exposure == SiteExposure::Funnel {
            bail!(
                "Funnel (public internet) exposure is not allowed for proxy sites: a proxy forwards to a loopback service on this host, and its upstream would see every public caller as a local process. Keep proxy sites tailnet-only."
            );
        }

        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| titleize_slug(&slug));
        let description = req
            .description
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string();
        let icon = req
            .icon
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(match kind {
                SiteKind::Static => "layout",
                SiteKind::Proxy => "terminal",
                SiteKind::External => "globe",
            })
            .to_string();

        let now = Utc::now().to_rfc3339();

        // External / Pinned remote site
        if kind == SiteKind::External {
            let ext_raw = req
                .external_url
                .as_deref()
                .ok_or_else(|| anyhow!("external site requires external_url"))?;
            let ext_url = validate_external_url(ext_raw)?;
            let pinned = req.pinned.unwrap_or(true);
            let record = {
                let _guard = self.store_lock.lock().await;
                let mut store = self.load_store_unlocked();
                let created_at = store
                    .sites
                    .iter()
                    .find(|s| s.id == slug)
                    .map(|s| s.created_at.clone())
                    .unwrap_or_else(|| now.clone());
                let rec = SiteRecord {
                    id: slug.clone(),
                    name,
                    description,
                    icon,
                    kind: SiteKind::External,
                    route_mode: RouteMode::External,
                    https_port: None,
                    mount_path: "/".to_string(),
                    exposure,
                    source_dir: None,
                    upstream_url: None,
                    external_url: Some(ext_url),
                    command: None,
                    cwd: None,
                    auto_start: false,
                    pinned,
                    adopted: false,
                    session_id: req.session_id.clone(),
                    created_at,
                    updated_at: now,
                };
                upsert_record(&mut store.sites, rec.clone());
                self.save_store_unlocked(&store)?;
                rec
            };
            return Ok(self.record_to_view(&record, None, "localhost", None));
        }

        // Local hosted site (Static or Proxy): inspect existing records & live routes
        let existing = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked()
                .sites
                .into_iter()
                .find(|s| s.id == slug)
        };
        let live_before = self.live_serve_routes().await.unwrap_or_default();
        let all_records = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked().sites
        };

        let route_mode = req.route_mode.unwrap_or_else(|| {
            if let Some(ref m) = req.mount_path {
                if m.trim() != "/" && !m.trim().is_empty() && req.https_port.is_none() {
                    return RouteMode::Path;
                }
            }
            existing
                .as_ref()
                .map(|e| e.route_mode)
                .unwrap_or(RouteMode::Port)
        });

        let (https_port, mount_path) = match route_mode {
            RouteMode::Path => {
                let mp = match req.mount_path.as_deref() {
                    Some(m) if !m.trim().is_empty() => validate_mount_path(m)?,
                    _ => format!("/sites/{slug}"),
                };
                if mp == "/" {
                    bail!("path route_mode requires a non-root mount_path (e.g. '/sites/{slug}')");
                }
                let p = req.https_port.unwrap_or(443);
                (p, mp)
            }
            RouteMode::Port | RouteMode::External => {
                let p = match req.https_port {
                    Some(p) => {
                        if p == 0 {
                            bail!("https_port must be >= 1");
                        }
                        p
                    }
                    None => existing
                        .as_ref()
                        .and_then(|e| e.https_port)
                        .unwrap_or_else(|| allocate_next_port(&all_records, &live_before)),
                };
                let mp = match req.mount_path.as_deref() {
                    Some(m) => validate_mount_path(m)?,
                    None => "/".to_string(),
                };
                (p, mp)
            }
        };

        if exposure == SiteExposure::Funnel && !ALLOWED_FUNNEL_PORTS.contains(&https_port) {
            bail!(
                "Tailscale Funnel only allows HTTPS ports 443, 8443, or 10000 (got {https_port}). Pass https_port=8443 or use tailnet-only exposure."
            );
        }

        // Check port+mount collision against OTHER managed sites or unmanaged live routes
        for other in &all_records {
            if other.id != slug
                && other.kind != SiteKind::External
                && other.https_port == Some(https_port)
                && other.mount_path == mount_path
            {
                bail!(
                    "route :{https_port}{mount_path} is already used by site '{}'",
                    other.id
                );
            }
        }
        let same_as_existing = existing
            .as_ref()
            .is_some_and(|e| e.https_port == Some(https_port) && e.mount_path == mount_path);
        if !same_as_existing
            && live_before
                .iter()
                .any(|r| r.https_port == https_port && r.mount_path == mount_path)
        {
            bail!(
                "Tailscale serve route :{https_port}{mount_path} is already active on this host. Choose another https_port or mount_path, or adopt the existing route."
            );
        }

        let (source_dir, upstream_url, upstream_port, command, cwd, serve_target) = match kind {
            SiteKind::Static => {
                let default_dir = self.sites_root.join(&slug);
                let target_dir = if let Some(raw_dir) = req
                    .source_dir
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    validate_static_dir(raw_dir, &self.data_dir, Some(&default_dir))?
                } else if let Some(prev_dir) =
                    existing.as_ref().and_then(|e| e.source_dir.as_deref())
                {
                    validate_static_dir(prev_dir, &self.data_dir, Some(&default_dir))?
                } else {
                    default_dir.clone()
                };

                // Create dir and write inline files / html if supplied
                if req.html.is_some() || req.files.is_some() || !target_dir.exists() {
                    std::fs::create_dir_all(&target_dir).with_context(|| {
                        format!(
                            "failed to create static site dir '{}'",
                            target_dir.display()
                        )
                    })?;
                    write_site_files(&target_dir, req.html.as_deref(), req.files.as_ref())?;
                }
                let canon = std::fs::canonicalize(&target_dir).unwrap_or(target_dir);
                if is_sensitive_static_dir(&canon, &self.data_dir, Some(&default_dir)) {
                    bail!(
                        "refusing to serve sensitive directory '{}'",
                        canon.display()
                    );
                }
                let dir_str = canon.to_string_lossy().into_owned();
                (Some(dir_str.clone()), None, None, None, None, dir_str)
            }
            SiteKind::Proxy => {
                let raw_up = if let Some(u) = req
                    .upstream_url
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    u.to_string()
                } else if let Some(p) = req.local_port {
                    format!("http://127.0.0.1:{p}")
                } else if let Some(prev) = existing.as_ref().and_then(|e| e.upstream_url.as_deref())
                {
                    prev.to_string()
                } else {
                    bail!("proxy site requires upstream_url or local_port");
                };
                let (norm_up, up_port) = validate_loopback_upstream(&raw_up)?;
                let cmd = req
                    .command
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| existing.as_ref().and_then(|e| e.command.clone()));
                if let Some(ref c) = cmd {
                    check_command_allowed(policy, c)?;
                }
                let resolved_cwd = req
                    .cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|p| {
                        crate::config::ModestyConfig::expand_path(p)
                            .to_string_lossy()
                            .into_owned()
                    })
                    .or_else(|| existing.as_ref().and_then(|e| e.cwd.clone()));
                (
                    None,
                    Some(norm_up.clone()),
                    Some(up_port),
                    cmd,
                    resolved_cwd,
                    norm_up,
                )
            }
            SiteKind::External => unreachable!(),
        };

        // If updating an existing site whose port/mount changed, turn off the old route first
        if let Some(ref prev) = existing {
            if prev.kind != SiteKind::External
                && !prev.adopted
                && (prev.https_port != Some(https_port) || prev.mount_path != mount_path)
            {
                if let Some(old_port) = prev.https_port {
                    let _ = self
                        .tailscale_unserve(old_port, &prev.mount_path, prev.exposure)
                        .await;
                }
            }
        }

        // Start supervised command first if provided (so upstream is listening when serve turns on)
        if let Some(ref cmd_str) = command {
            let workdir = cwd
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| self.data_dir.clone());
            self.start_supervisor(&slug, cmd_str, &workdir, policy)
                .await?;
            if let Some(p) = upstream_port {
                wait_for_local_port(p, Duration::from_millis(2500)).await;
            }
        }

        // Apply Tailscale serve / funnel
        self.tailscale_serve(https_port, &mount_path, &serve_target, exposure)
            .await?;

        let auto_start = req.auto_start.unwrap_or_else(|| {
            existing
                .as_ref()
                .map(|e| e.auto_start)
                .unwrap_or(command.is_some())
        });
        let pinned = req
            .pinned
            .unwrap_or_else(|| existing.as_ref().map(|e| e.pinned).unwrap_or(false));

        let record = {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            let created_at = existing
                .as_ref()
                .map(|e| e.created_at.clone())
                .unwrap_or_else(|| now.clone());
            let rec = SiteRecord {
                id: slug.clone(),
                name,
                description,
                icon,
                kind,
                route_mode,
                https_port: Some(https_port),
                mount_path: mount_path.clone(),
                exposure,
                source_dir,
                upstream_url,
                external_url: None,
                command,
                cwd,
                auto_start,
                pinned,
                adopted: false,
                session_id: req
                    .session_id
                    .or_else(|| existing.as_ref().and_then(|e| e.session_id.clone())),
                created_at,
                updated_at: now,
            };
            upsert_record(&mut store.sites, rec.clone());
            self.save_store_unlocked(&store)?;
            rec
        };

        let ts = self.tailscale_status().await;
        let live_after = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live_after.iter().find(|r| route_matches_record(&record, r));
        let dns_fallback = ts
            .dns_name
            .as_deref()
            .or_else(|| live_after.first().map(|r| r.host.as_str()))
            .unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(&slug);

        info!(
            site = %record.id,
            port = https_port,
            mount = %mount_path,
            exposure = exposure.as_str(),
            "deployed Tailscale site"
        );
        Ok(self.record_to_view(&record, live_match, dns_fallback, proc_status))
    }

    pub async fn update_site(
        &self,
        id: &str,
        req: UpdateSiteRequest,
        policy: &EffectPolicy,
    ) -> Result<SiteView> {
        let slug = id.trim();
        let exec_changed: bool;
        let updated = {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            let rec = store
                .sites
                .iter_mut()
                .find(|s| s.id == slug)
                .ok_or_else(|| anyhow!("site '{slug}' not found"))?;
            let prev_command = rec.command.clone();
            let prev_cwd = rec.cwd.clone();
            if let Some(ref n) = req.name {
                let t = n.trim();
                if !t.is_empty() {
                    rec.name = t.to_string();
                }
            }
            if let Some(ref d) = req.description {
                rec.description = d.trim().to_string();
            }
            if let Some(ref i) = req.icon {
                let t = i.trim();
                if !t.is_empty() {
                    rec.icon = t.to_string();
                }
            }
            if let Some(p) = req.pinned {
                rec.pinned = p;
            }
            if let Some(a) = req.auto_start {
                rec.auto_start = a;
            }
            if let Some(ref c) = req.command {
                let trimmed = c.trim();
                if trimmed.is_empty() {
                    rec.command = None;
                } else {
                    check_command_allowed(policy, trimmed)?;
                    rec.command = Some(trimmed.to_string());
                }
            }
            if let Some(ref cwd) = req.cwd {
                let trimmed = cwd.trim();
                if trimmed.is_empty() {
                    rec.cwd = None;
                } else {
                    rec.cwd = Some(
                        crate::config::ModestyConfig::expand_path(trimmed)
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
            if rec.kind == SiteKind::Static && (req.html.is_some() || req.files.is_some()) {
                let dir_str = rec
                    .source_dir
                    .as_deref()
                    .ok_or_else(|| anyhow!("static site '{slug}' has no source_dir"))?;
                let default_dir = self.sites_root.join(slug);
                let dir = validate_static_dir(dir_str, &self.data_dir, Some(&default_dir))?;
                std::fs::create_dir_all(&dir)?;
                write_site_files(&dir, req.html.as_deref(), req.files.as_ref())?;
            }
            rec.updated_at = Utc::now().to_rfc3339();
            let cloned = rec.clone();
            exec_changed = cloned.command != prev_command || cloned.cwd != prev_cwd;
            self.save_store_unlocked(&store)?;
            cloned
        };
        // If the supervised command or its working directory changed, restart
        // the running process so the configuration every surface displays is
        // the configuration actually running. A site that is not currently
        // supervised is left stopped.
        if exec_changed && self.supervisors.lock().await.contains_key(slug) {
            match updated
                .command
                .as_deref()
                .map(str::trim)
                .filter(|c| !c.is_empty())
            {
                Some(cmd) => {
                    let workdir = updated
                        .cwd
                        .as_deref()
                        .map(PathBuf::from)
                        .unwrap_or_else(|| self.data_dir.clone());
                    if let Err(e) = self.start_supervisor(slug, cmd, &workdir, policy).await {
                        warn!(
                            site = %slug,
                            error = %e,
                            "failed to restart supervised site process after update"
                        );
                    }
                }
                None => self.stop_supervisor(slug).await,
            }
        }
        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live.iter().find(|r| route_matches_record(&updated, r));
        let dns_fallback = ts.dns_name.as_deref().unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(slug);
        Ok(self.record_to_view(&updated, live_match, dns_fallback, proc_status))
    }

    pub async fn adopt_discovered(&self, req: AdoptSiteRequest) -> Result<SiteView> {
        let slug = validate_slug(&req.slug)?;
        let mount_path = validate_mount_path(&req.mount_path)?;
        let live = self.live_serve_routes().await?;
        let route = live
            .iter()
            .find(|r| r.https_port == req.https_port && r.mount_path == mount_path)
            .ok_or_else(|| {
                anyhow!(
                    "no live Tailscale serve route found on :{}:{mount_path}",
                    req.https_port
                )
            })?
            .clone();

        let kind = if route.target_kind == "static" {
            SiteKind::Static
        } else {
            SiteKind::Proxy
        };
        let route_mode = if route.https_port == 443 && route.mount_path != "/" {
            RouteMode::Path
        } else {
            RouteMode::Port
        };
        let now = Utc::now().to_rfc3339();
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| titleize_slug(&slug));
        let rec = SiteRecord {
            id: slug.clone(),
            name,
            description: req.description.unwrap_or_default().trim().to_string(),
            icon: req
                .icon
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("server")
                .to_string(),
            kind,
            route_mode,
            https_port: Some(route.https_port),
            mount_path: route.mount_path.clone(),
            exposure: route.exposure,
            source_dir: if kind == SiteKind::Static {
                Some(route.target.clone())
            } else {
                None
            },
            upstream_url: if kind == SiteKind::Proxy {
                Some(route.target.clone())
            } else {
                None
            },
            external_url: None,
            command: None,
            cwd: None,
            auto_start: false,
            pinned: req.pinned,
            adopted: true,
            session_id: None,
            created_at: now.clone(),
            updated_at: now,
        };
        {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            upsert_record(&mut store.sites, rec.clone());
            self.save_store_unlocked(&store)?;
        }
        Ok(self.record_to_view(&rec, Some(&route), &route.host, None))
    }

    pub async fn start_site(&self, id: &str, policy: &EffectPolicy) -> Result<SiteView> {
        let rec = self.find_record(id).await?;
        if rec.kind == SiteKind::External {
            bail!("external pinned sites cannot be started locally");
        }
        let port = rec
            .https_port
            .ok_or_else(|| anyhow!("site '{id}' has no https_port configured"))?;

        if let Some(ref cmd_str) = rec.command {
            let workdir = rec
                .cwd
                .as_deref()
                .map(PathBuf::from)
                .unwrap_or_else(|| self.data_dir.clone());
            self.start_supervisor(&rec.id, cmd_str, &workdir, policy)
                .await?;
            if let Some(ref up) = rec.upstream_url {
                if let Ok((_, up_port)) = validate_loopback_upstream(up) {
                    wait_for_local_port(up_port, Duration::from_millis(2500)).await;
                }
            }
        }

        let target = match rec.kind {
            SiteKind::Static => rec
                .source_dir
                .as_deref()
                .ok_or_else(|| anyhow!("static site '{id}' missing source_dir"))?
                .to_string(),
            SiteKind::Proxy => rec
                .upstream_url
                .as_deref()
                .ok_or_else(|| anyhow!("proxy site '{id}' missing upstream_url"))?
                .to_string(),
            SiteKind::External => unreachable!(),
        };
        self.tailscale_serve(port, &rec.mount_path, &target, rec.exposure)
            .await?;

        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live.iter().find(|r| route_matches_record(&rec, r));
        let dns_fallback = ts.dns_name.as_deref().unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(&rec.id);
        Ok(self.record_to_view(&rec, live_match, dns_fallback, proc_status))
    }

    pub async fn stop_site(&self, id: &str) -> Result<SiteView> {
        let rec = self.find_record(id).await?;
        if rec.kind == SiteKind::External {
            bail!("external pinned sites cannot be stopped locally");
        }
        self.stop_supervisor(&rec.id).await;
        if let Some(port) = rec.https_port {
            self.tailscale_unserve(port, &rec.mount_path, rec.exposure)
                .await?;
        }
        let ts = self.tailscale_status().await;
        let live = self.live_serve_routes().await.unwrap_or_default();
        let live_match = live.iter().find(|r| route_matches_record(&rec, r));
        let dns_fallback = ts.dns_name.as_deref().unwrap_or("localhost");
        let proc_status = self.snapshot_process_statuses().await.remove(&rec.id);
        Ok(self.record_to_view(&rec, live_match, dns_fallback, proc_status))
    }

    pub async fn restart_site(&self, id: &str, policy: &EffectPolicy) -> Result<SiteView> {
        let rec = self.find_record(id).await?;
        if rec.kind == SiteKind::External {
            bail!("external pinned sites cannot be restarted locally");
        }
        self.stop_supervisor(&rec.id).await;
        self.start_site(id, policy).await
    }

    pub async fn remove_site(&self, id: &str, delete_files: bool) -> Result<()> {
        let rec = self.find_record(id).await?;
        self.stop_supervisor(&rec.id).await;
        if rec.kind != SiteKind::External && !rec.adopted {
            if let Some(port) = rec.https_port {
                let _ = self
                    .tailscale_unserve(port, &rec.mount_path, rec.exposure)
                    .await;
            }
        }
        {
            let _guard = self.store_lock.lock().await;
            let mut store = self.load_store_unlocked();
            store.sites.retain(|s| s.id != rec.id);
            self.save_store_unlocked(&store)?;
        }
        if delete_files && rec.kind == SiteKind::Static {
            // ONLY auto-delete if the directory is strictly inside <data_dir>/sites/<slug>
            let raw_managed = self.sites_root.join(&rec.id);
            let managed_norm = modesty_effects::normalize_lexical(&raw_managed);
            let managed_canon = std::fs::canonicalize(&raw_managed).ok();
            if let Some(ref src) = rec.source_dir {
                let src_path = Path::new(src);
                let src_norm = modesty_effects::normalize_lexical(src_path);
                let src_canon = std::fs::canonicalize(src_path).ok();
                let matches_managed =
                    src_norm == managed_norm || (src_canon.is_some() && src_canon == managed_canon);
                if matches_managed && raw_managed.exists() {
                    let _ = std::fs::remove_dir_all(&raw_managed);
                }
            }
        }
        Ok(())
    }

    pub async fn site_logs(&self, id: &str, tail_lines: usize) -> Result<SiteLogsResult> {
        let _ = self.find_record(id).await?;
        let cap = tail_lines.clamp(1, MAX_LOG_RING_LINES);
        let log_path = self.logs_root.join(format!("{id}.log"));
        let sups = self.supervisors.lock().await;
        if let Some(sup) = sups.get(id) {
            let ring = sup.logs.read().await;
            let total = ring.len();
            let start = total.saturating_sub(cap);
            let lines: Vec<String> = ring.iter().skip(start).cloned().collect();
            let st = sup.status.read().await.clone();
            let running = matches!(
                st.state,
                SiteProcessState::Running
                    | SiteProcessState::Starting
                    | SiteProcessState::Restarting
            );
            return Ok(SiteLogsResult {
                id: id.to_string(),
                lines,
                total_lines: total,
                log_path: sup.log_path.to_string_lossy().into_owned(),
                running,
                process: Some(st),
            });
        }
        drop(sups);

        // Fallback to persisted log file if process isn't currently active
        let lines = if let Ok(raw) = std::fs::read_to_string(&log_path) {
            let all: Vec<String> = raw.lines().map(str::to_string).collect();
            let start = all.len().saturating_sub(cap);
            all[start..].to_vec()
        } else {
            Vec::new()
        };
        let total_lines = lines.len();
        Ok(SiteLogsResult {
            id: id.to_string(),
            lines,
            total_lines,
            log_path: log_path.to_string_lossy().into_owned(),
            running: false,
            process: Some(SiteProcessStatus::default()),
        })
    }

    /// Boot hook called when `modesty serve` starts: revives `auto_start` supervised sites.
    /// Returns the `(site id, command)` pairs actually revived so the caller can
    /// audit-log each revival: an approved command otherwise re-runs silently at
    /// every gateway boot.
    pub async fn start_auto_sites(&self, policy: &EffectPolicy) -> Vec<(String, String)> {
        let records = {
            let _guard = self.store_lock.lock().await;
            self.load_store_unlocked().sites
        };
        let mut revived = Vec::new();
        for rec in records {
            if !rec.auto_start || rec.kind == SiteKind::External {
                continue;
            }
            if rec.command.as_deref().is_some_and(|c| !c.trim().is_empty()) {
                let command = rec.command.clone().unwrap_or_default();
                match self.start_site(&rec.id, policy).await {
                    Ok(v) => {
                        info!(site = %v.id, url = %v.url, command = %command, "auto-started supervised Tailscale site");
                        revived.push((v.id, command));
                    }
                    Err(e) => {
                        warn!(site = %rec.id, error = %e, "failed to auto-start Tailscale site")
                    }
                }
            }
        }
        revived
    }

    pub async fn shutdown_all(&self) {
        let ids: Vec<String> = self.supervisors.lock().await.keys().cloned().collect();
        for id in ids {
            self.stop_supervisor(&id).await;
        }
    }
}
