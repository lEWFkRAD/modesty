//! Attention Governance Router — guards the owner's focus across proactive channels.
//!
//! Routes Watchstander and Sentinel findings by severity, standing-order `DeliveryPolicy`,
//! quiet hours, and hourly urgent-alert rate limits so Modesty defaults calmly to Morning
//! Desk and interrupts only when genuinely warranted.

use std::sync::Arc;

use chrono::{DateTime, Duration, Local, Timelike, Utc};
use serde::{Deserialize, Serialize};

use modesty_core::{is_within_quiet_hours, DeliveryPolicy, ModestyRuntime, WatchBudgetState};

use crate::push;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AttentionChannel {
    SilentLog,
    MorningDesk,
    UrgentAlert,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AttentionDecision {
    pub channel: AttentionChannel,
    pub delivered: bool,
    pub suppressed_reason: Option<String>,
}

/// Pure, deterministic routing decision for proactive notifications.
///
/// Rules:
/// - `SilentLog` delivery or `info` severity never interrupts.
/// - `MorningDesk` delivery stages quietly without interrupting.
/// - `UrgentAlert` requires `severity == "critical"` (or `UrgentIfCritical` with warn+ outside quiet hours),
///   respects quiet hours (only `critical` breaks quiet hours), and respects `max_urgent_per_hour`.
pub fn evaluate_attention_route(
    severity: &str,
    delivery: DeliveryPolicy,
    quiet_hours: Option<&str>,
    local_hour: u32,
    local_minute: u32,
    recent_urgent_count_last_hour: usize,
    max_urgent_per_hour: u32,
) -> AttentionDecision {
    let sev = severity.trim().to_ascii_lowercase();
    if delivery == DeliveryPolicy::SilentLog || sev == "info" {
        return AttentionDecision {
            channel: AttentionChannel::SilentLog,
            delivered: false,
            suppressed_reason: Some("low_severity_or_silent_policy".to_string()),
        };
    }
    if delivery == DeliveryPolicy::MorningDesk && sev != "critical" {
        return AttentionDecision {
            channel: AttentionChannel::MorningDesk,
            delivered: false,
            suppressed_reason: Some("routed_to_morning_desk".to_string()),
        };
    }

    let in_quiet = is_within_quiet_hours(quiet_hours, local_hour, local_minute);
    if in_quiet && sev != "critical" {
        return AttentionDecision {
            channel: AttentionChannel::MorningDesk,
            delivered: false,
            suppressed_reason: Some("quiet_hours".to_string()),
        };
    }

    if max_urgent_per_hour == 0 || recent_urgent_count_last_hour >= max_urgent_per_hour as usize {
        return AttentionDecision {
            channel: AttentionChannel::MorningDesk,
            delivered: false,
            suppressed_reason: Some("rate_limited".to_string()),
        };
    }

    AttentionDecision {
        channel: AttentionChannel::UrgentAlert,
        delivered: true,
        suppressed_reason: None,
    }
}

/// Evaluate attention governance and, if permitted, dispatch a scrubbed urgent push alert
/// while updating the hourly rate-limit ledger and append-only audit log.
pub async fn dispatch_proactive_alert(
    rt: &Arc<ModestyRuntime>,
    severity: &str,
    delivery: DeliveryPolicy,
    title: &str,
    body: &str,
    issue_hash: &str,
) -> AttentionDecision {
    if !rt.config.extension_controls.proactivity_enabled {
        return AttentionDecision {
            channel: AttentionChannel::SilentLog,
            delivered: false,
            suppressed_reason: Some("proactivity disabled".into()),
        };
    }
    let dir = rt.data_dir_path();
    let orders = rt.load_orders_file();
    let mut state = WatchBudgetState::load(&dir);
    let now_utc = Utc::now();
    let cutoff = now_utc - Duration::hours(1);
    state.recent_urgent_alert_ts.retain(|ts| {
        DateTime::parse_from_rfc3339(ts)
            .map(|dt| dt.with_timezone(&Utc) >= cutoff)
            .unwrap_or(false)
    });

    let now_local = Local::now();
    let decision = evaluate_attention_route(
        severity,
        delivery,
        orders.defaults.quiet_hours.as_deref(),
        now_local.hour(),
        now_local.minute(),
        state.recent_urgent_alert_ts.len(),
        orders.defaults.max_urgent_alerts_per_hour,
    );

    let scrubbed_title = rt.scrub(title);
    let scrubbed_body = rt.scrub(body);

    if decision.channel == AttentionChannel::UrgentAlert && decision.delivered {
        state.recent_urgent_alert_ts.push(now_utc.to_rfc3339());
        let _ = state.save(&dir);
        push::notify_urgent_alert(
            dir,
            format!("Modesty Alert: {scrubbed_title}"),
            scrubbed_body.chars().take(200).collect(),
        )
        .await;
        rt.effects.record_custom_audit(
            &format!("alert-{issue_hash}"),
            "attention_urgent_dispatched",
            &format!("Dispatched urgent alert: {scrubbed_title}"),
            "auto",
            true,
            &format!("severity={severity} delivery={}", delivery.as_str()),
        );
    } else {
        rt.effects.record_custom_audit(
            &format!("alert-{issue_hash}"),
            "attention_suppressed",
            &format!(
                "Routed proactive finding to {:?}: {}",
                decision.channel, scrubbed_title
            ),
            "auto",
            true,
            decision
                .suppressed_reason
                .as_deref()
                .unwrap_or("suppressed"),
        );
    }

    decision
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_hours_suppress_non_critical_but_allow_critical() {
        let non_crit = evaluate_attention_route(
            "warn",
            DeliveryPolicy::UrgentIfCritical,
            Some("22:00-07:00"),
            23,
            30,
            0,
            2,
        );
        assert_eq!(non_crit.channel, AttentionChannel::MorningDesk);
        assert!(!non_crit.delivered);
        assert_eq!(non_crit.suppressed_reason.as_deref(), Some("quiet_hours"));

        let crit = evaluate_attention_route(
            "critical",
            DeliveryPolicy::UrgentIfCritical,
            Some("22:00-07:00"),
            23,
            30,
            0,
            2,
        );
        assert_eq!(crit.channel, AttentionChannel::UrgentAlert);
        assert!(crit.delivered);
    }

    #[test]
    fn hourly_rate_limit_caps_urgent_alerts() {
        let capped = evaluate_attention_route(
            "critical",
            DeliveryPolicy::UrgentIfCritical,
            Some("22:00-07:00"),
            14,
            0,
            2,
            2,
        );
        assert_eq!(capped.channel, AttentionChannel::MorningDesk);
        assert!(!capped.delivered);
        assert_eq!(capped.suppressed_reason.as_deref(), Some("rate_limited"));
    }

    #[test]
    fn info_and_morning_desk_policy_never_interrupt() {
        let info =
            evaluate_attention_route("info", DeliveryPolicy::UrgentIfCritical, None, 12, 0, 0, 5);
        assert_eq!(info.channel, AttentionChannel::SilentLog);
        assert!(!info.delivered);

        let desk = evaluate_attention_route("warn", DeliveryPolicy::MorningDesk, None, 12, 0, 0, 5);
        assert_eq!(desk.channel, AttentionChannel::MorningDesk);
        assert!(!desk.delivered);
    }
}
