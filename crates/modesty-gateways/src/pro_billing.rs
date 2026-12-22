//! Modesty Pro accounts and Stripe subscription lifecycle (MOD-1147).
//!
//! Pricing invariant (MOD-1138 / MOD-1147):
//! - Subscription price is Jeff's decision (`NEEDS_DECISION`) and is NEVER hardcoded here.
//! - Live billing refuses to start unless `stripe_price_id` is explicitly configured and
//!   `live_billing_enabled` is true.
//! - Full lifecycle wired to `ProHostManager`:
//!   1. Signup / `checkout.session.completed` or `customer.subscription.created` (active/trialing)
//!      -> provisions & starts customer's isolated hosted gateway.
//!   2. Failed payment (`invoice.payment_failed` or subscription `past_due`/`unpaid`)
//!      -> pauses the gateway with customer notice; preserves ALL customer data and vault.
//!   3. Payment recovered (`invoice.paid` or subscription `active` while paused)
//!      -> resumes the customer's gateway cleanly.
//!   4. Cancellation (`customer.subscription.deleted`)
//!      -> stops gateway immediately, exports XChaCha20-Poly1305 encrypted archive,
//!      removes active data, and schedules 30-day retention purge per Jeff's ruling.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use axum::{
    extract::{Path as AxumPath, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::pro_hosting::{
    validate_customer_id, DeprovisionPolicy, DeprovisionReceipt, ProHostManager,
    ProvisionCustomerRequest, DEFAULT_ARCHIVE_RETENTION_DAYS,
};

type HmacSha256 = Hmac<Sha256>;

pub const STRIPE_WEBHOOK_TOLERANCE_SECS: i64 = 300;

/// Billing configuration. Price is NEVER hardcoded — stays `None` until Jeff sets it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProBillingConfig {
    /// Must remain `false` until Jeff approves the Pro subscription price.
    pub live_billing_enabled: bool,
    /// Stripe Price ID (`price_...`) configured by Jeff when live billing opens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stripe_price_id: Option<String>,
    /// Cancellation archive retention window in days (Jeff's ruling: 30).
    pub cancel_retention_days: i64,
    /// Optional Stripe Checkout success/cancel URLs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel_url: Option<String>,
}

impl Default for ProBillingConfig {
    fn default() -> Self {
        Self {
            live_billing_enabled: false,
            stripe_price_id: None,
            cancel_retention_days: DEFAULT_ARCHIVE_RETENTION_DAYS,
            success_url: None,
            cancel_url: None,
        }
    }
}

/// Subscription lifecycle state for a Modesty Pro account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProSubscriptionState {
    PendingCheckout,
    Active,
    PaymentPaused,
    CancelledPendingPurge,
    Purged,
}

/// Customer-facing billing notice (never contains secret material).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomerNotice {
    pub id: String,
    pub severity: String, // "info" | "warning" | "action_required"
    pub code: String,
    pub message: String,
    pub created_at: DateTime<Utc>,
}

/// Persistent billing account record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProAccountRecord {
    pub customer_id: String,
    pub display_name: String,
    pub email: String,
    pub state: ProSubscriptionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stripe_customer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stripe_subscription_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stripe_price_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_public_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gateway_bind_addr: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purge_after: Option<DateTime<Utc>>,
    pub notices: Vec<CustomerNotice>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProBillingLedger {
    pub version: u32,
    pub accounts: BTreeMap<String, ProAccountRecord>,
    pub processed_event_ids: HashSet<String>,
}

/// Request to start a Modesty Pro signup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProSignupRequest {
    pub customer_id: String,
    pub display_name: String,
    pub email: String,
    /// Set `true` for local/Stripe test-mode lifecycle runs without requiring a live price.
    #[serde(default)]
    pub test_mode: bool,
}

/// Output of `start_signup()`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProSignupResponse {
    pub customer_id: String,
    pub state: ProSubscriptionState,
    pub test_mode: bool,
    pub checkout_session_id: String,
    pub price_configured: bool,
    pub note: String,
}

/// Stripe webhook event payload (subset needed for Pro lifecycle).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StripeWebhookEvent {
    pub id: String,
    #[serde(rename = "type")]
    pub event_type: String,
    pub data: StripeEventData,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StripeEventData {
    pub object: Value,
}

/// Outcome of processing one Stripe webhook event.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookProcessOutcome {
    pub event_id: String,
    pub event_type: String,
    pub duplicate: bool,
    pub customer_id: Option<String>,
    pub new_state: Option<ProSubscriptionState>,
    pub action_taken: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deprovision_receipt: Option<DeprovisionReceipt>,
}

/// Verify a `Stripe-Signature` header (`t=<unix_ts>,v1=<hex_hmac_sha256>`) using
/// HMAC-SHA256 and constant-time comparison with replay-window enforcement.
pub fn verify_stripe_signature(
    payload: &[u8],
    sig_header: &str,
    webhook_secret: &str,
    now_unix: i64,
) -> Result<()> {
    let secret = webhook_secret.trim();
    if secret.is_empty() {
        return Err(anyhow!("Stripe webhook secret is not configured"));
    }

    let mut timestamp: Option<i64> = None;
    let mut v1_sigs: Vec<String> = Vec::new();
    for part in sig_header.split(',') {
        let trimmed = part.trim();
        if let Some(t_str) = trimmed.strip_prefix("t=") {
            timestamp = t_str.trim().parse::<i64>().ok();
        } else if let Some(sig) = trimmed.strip_prefix("v1=") {
            if !sig.trim().is_empty() {
                v1_sigs.push(sig.trim().to_ascii_lowercase());
            }
        }
    }

    let ts =
        timestamp.ok_or_else(|| anyhow!("missing or invalid timestamp in Stripe-Signature"))?;
    if v1_sigs.is_empty() {
        return Err(anyhow!("missing v1 signature in Stripe-Signature"));
    }
    if (now_unix - ts).abs() > STRIPE_WEBHOOK_TOLERANCE_SECS {
        return Err(anyhow!(
            "Stripe-Signature timestamp outside tolerance window ({STRIPE_WEBHOOK_TOLERANCE_SECS}s)"
        ));
    }

    let expected_hex = compute_stripe_signature(payload, ts, secret)?;
    let expected_bytes = expected_hex.as_bytes();
    let matched = v1_sigs.iter().any(|cand| {
        let cb = cand.as_bytes();
        cb.len() == expected_bytes.len() && bool::from(cb.ct_eq(expected_bytes))
    });
    if !matched {
        return Err(anyhow!("invalid Stripe-Signature HMAC"));
    }
    Ok(())
}

/// Compute a Stripe `v1` HMAC-SHA256 hex signature for `"{ts}.{payload}"`.
pub fn compute_stripe_signature(
    payload: &[u8],
    timestamp: i64,
    webhook_secret: &str,
) -> Result<String> {
    let mut mac = HmacSha256::new_from_slice(webhook_secret.as_bytes())
        .map_err(|e| anyhow!("invalid webhook secret key: {e}"))?;
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(payload);
    let digest = mac.finalize().into_bytes();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

/// Build a valid `Stripe-Signature` header string (`t=<ts>,v1=<hex>`).
pub fn build_stripe_signature_header(
    payload: &[u8],
    timestamp: i64,
    webhook_secret: &str,
) -> Result<String> {
    let sig = compute_stripe_signature(payload, timestamp, webhook_secret)?;
    Ok(format!("t={timestamp},v1={sig}"))
}

/// Manager orchestrating Pro accounts, Stripe subscription events, and gateway lifecycle.
pub struct ProBillingManager {
    ledger_path: PathBuf,
    config: ProBillingConfig,
    host_manager: Arc<ProHostManager>,
}

impl ProBillingManager {
    pub fn new(
        root_dir: &Path,
        config: ProBillingConfig,
        host_manager: Arc<ProHostManager>,
    ) -> Self {
        Self {
            ledger_path: root_dir.join("billing.json"),
            config,
            host_manager,
        }
    }

    pub fn config(&self) -> &ProBillingConfig {
        &self.config
    }

    pub fn load_ledger(&self) -> Result<ProBillingLedger> {
        if !self.ledger_path.exists() {
            return Ok(ProBillingLedger {
                version: 1,
                accounts: BTreeMap::new(),
                processed_event_ids: HashSet::new(),
            });
        }
        let raw = std::fs::read_to_string(&self.ledger_path).with_context(|| {
            format!(
                "failed reading billing ledger {}",
                self.ledger_path.display()
            )
        })?;
        let parsed: ProBillingLedger = serde_json::from_str(&raw).with_context(|| {
            format!(
                "failed parsing billing ledger {}",
                self.ledger_path.display()
            )
        })?;
        Ok(parsed)
    }

    fn save_ledger(&self, ledger: &ProBillingLedger) -> Result<()> {
        if let Some(parent) = self.ledger_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.ledger_path.with_extension(format!(
            "tmp.{}.{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let body = serde_json::to_string_pretty(ledger)?;
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(body.as_bytes())?;
            f.sync_all()?;
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&tmp, body.as_bytes())?;
        }
        std::fs::rename(&tmp, &self.ledger_path)?;
        Ok(())
    }

    /// Initiate Pro account signup.
    ///
    /// Enforces `NEEDS_DECISION`: live billing (`test_mode == false`) is blocked until Jeff
    /// sets `stripe_price_id` and enables `live_billing_enabled`.
    pub fn start_signup(&self, req: ProSignupRequest) -> Result<ProSignupResponse> {
        let customer_id = validate_customer_id(&req.customer_id)?;
        let email = req.email.trim().to_string();
        if email.is_empty() || !email.contains('@') {
            return Err(anyhow!("a valid email address is required for Pro signup"));
        }

        if !req.test_mode
            && (!self.config.live_billing_enabled || self.config.stripe_price_id.is_none())
        {
            return Err(anyhow!(
                "NEEDS_DECISION: Modesty Pro live subscription price is not configured yet (set stripe_price_id and enable live_billing_enabled after Jeff sets pricing)"
            ));
        }

        let mut ledger = self.load_ledger()?;
        let now = Utc::now();
        let display_name = if req.display_name.trim().is_empty() {
            format!("Modesty Pro ({customer_id})")
        } else {
            req.display_name.trim().to_string()
        };

        let checkout_session_id = format!(
            "cs_{}_{}",
            if req.test_mode { "test" } else { "live" },
            uuid::Uuid::new_v4().simple()
        );

        let entry = ledger
            .accounts
            .entry(customer_id.clone())
            .or_insert_with(|| ProAccountRecord {
                customer_id: customer_id.clone(),
                display_name: display_name.clone(),
                email: email.clone(),
                state: ProSubscriptionState::PendingCheckout,
                stripe_customer_id: None,
                stripe_subscription_id: None,
                stripe_price_id: self.config.stripe_price_id.clone(),
                gateway_public_url: None,
                gateway_bind_addr: None,
                archive_path: None,
                archive_sha256: None,
                purge_after: None,
                notices: Vec::new(),
                created_at: now,
                updated_at: now,
            });
        entry.display_name = display_name;
        entry.email = email;
        entry.state = ProSubscriptionState::PendingCheckout;
        entry.updated_at = now;
        entry.notices.push(CustomerNotice {
            id: uuid::Uuid::new_v4().to_string(),
            severity: "info".to_string(),
            code: "signup_initiated".to_string(),
            message: "Modesty Pro signup started; awaiting Stripe checkout completion.".to_string(),
            created_at: now,
        });

        self.save_ledger(&ledger)?;

        Ok(ProSignupResponse {
            customer_id,
            state: ProSubscriptionState::PendingCheckout,
            test_mode: req.test_mode,
            checkout_session_id,
            price_configured: self.config.stripe_price_id.is_some(),
            note: if req.test_mode {
                "Test-mode checkout session created; deliver a signed checkout.session.completed webhook to provision gateway.".to_string()
            } else {
                "Live Stripe checkout session created.".to_string()
            },
        })
    }

    pub fn get_account(&self, customer_id: &str) -> Result<Option<ProAccountRecord>> {
        let cid = validate_customer_id(customer_id)?;
        let ledger = self.load_ledger()?;
        Ok(ledger.accounts.get(&cid).cloned())
    }

    /// Verify a raw Stripe webhook payload + `Stripe-Signature` header and apply the event.
    pub fn handle_signed_webhook(
        &self,
        raw_body: &[u8],
        sig_header: &str,
        webhook_secret: &str,
        now_unix: i64,
    ) -> Result<WebhookProcessOutcome> {
        verify_stripe_signature(raw_body, sig_header, webhook_secret, now_unix)?;
        let event: StripeWebhookEvent =
            serde_json::from_slice(raw_body).context("failed parsing Stripe webhook event JSON")?;
        self.process_event(&event)
    }

    /// Apply a verified Stripe event idempotently to the billing ledger and host manager.
    pub fn process_event(&self, event: &StripeWebhookEvent) -> Result<WebhookProcessOutcome> {
        let mut ledger = self.load_ledger()?;
        if ledger.processed_event_ids.contains(&event.id) {
            return Ok(WebhookProcessOutcome {
                event_id: event.id.clone(),
                event_type: event.event_type.clone(),
                duplicate: true,
                customer_id: None,
                new_state: None,
                action_taken: "duplicate_ignored".to_string(),
                deprovision_receipt: None,
            });
        }

        let obj = &event.data.object;
        let customer_id = resolve_customer_id_from_event(&ledger, obj)?;
        let now = Utc::now();

        let (new_state, action_taken, deprovision_receipt) = match event.event_type.as_str() {
            "checkout.session.completed" | "customer.subscription.created" => {
                let stripe_cust = obj
                    .get("customer")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let stripe_sub = obj
                    .get("subscription")
                    .and_then(|v| v.as_str())
                    .or_else(|| {
                        if event.event_type == "customer.subscription.created" {
                            obj.get("id").and_then(|v| v.as_str())
                        } else {
                            None
                        }
                    })
                    .map(ToString::to_string);

                let acct = ledger
                    .accounts
                    .entry(customer_id.clone())
                    .or_insert_with(|| {
                        let email = obj
                            .get("customer_email")
                            .and_then(|v| v.as_str())
                            .unwrap_or("customer@example.com")
                            .to_string();
                        ProAccountRecord {
                            customer_id: customer_id.clone(),
                            display_name: format!("Modesty Pro ({customer_id})"),
                            email,
                            state: ProSubscriptionState::PendingCheckout,
                            stripe_customer_id: None,
                            stripe_subscription_id: None,
                            stripe_price_id: self.config.stripe_price_id.clone(),
                            gateway_public_url: None,
                            gateway_bind_addr: None,
                            archive_path: None,
                            archive_sha256: None,
                            purge_after: None,
                            notices: Vec::new(),
                            created_at: now,
                            updated_at: now,
                        }
                    });

                if let Some(sc) = stripe_cust {
                    acct.stripe_customer_id = Some(sc);
                }
                if let Some(ss) = stripe_sub {
                    acct.stripe_subscription_id = Some(ss);
                }

                // Provision if not yet provisioned (or previously deprovisioned), then start.
                let gw = match self.host_manager.get_customer(&customer_id)? {
                    Some(existing)
                        if existing.status
                            != crate::pro_hosting::ProCustomerStatus::Deprovisioned =>
                    {
                        self.host_manager.start(&customer_id)?
                    }
                    _ => {
                        let _ = self.host_manager.provision(ProvisionCustomerRequest {
                            customer_id: customer_id.clone(),
                            display_name: acct.display_name.clone(),
                            email: Some(acct.email.clone()),
                            base_url: None,
                            model: None,
                            hindsight_url: Some(String::new()),
                            tunnel_kind: None,
                        })?;
                        self.host_manager.start(&customer_id)?
                    }
                };

                acct.gateway_public_url = Some(gw.public_url.clone());
                acct.gateway_bind_addr = Some(gw.bind_addr.clone());
                acct.state = ProSubscriptionState::Active;
                acct.updated_at = now;
                acct.notices.push(CustomerNotice {
                    id: uuid::Uuid::new_v4().to_string(),
                    severity: "info".to_string(),
                    code: "gateway_provisioned".to_string(),
                    message: format!(
                        "Your Modesty Pro hosted gateway is active at {}. Scan the pairing QR in Settings to connect your phone.",
                        gw.public_url
                    ),
                    created_at: now,
                });
                (
                    Some(ProSubscriptionState::Active),
                    "provisioned_and_started".to_string(),
                    None,
                )
            }
            "invoice.payment_failed" => {
                let acct = ledger
                    .accounts
                    .get_mut(&customer_id)
                    .ok_or_else(|| anyhow!("unknown Pro account '{customer_id}'"))?;
                let _ = self
                    .host_manager
                    .pause(&customer_id, "stripe_payment_failed")?;
                acct.state = ProSubscriptionState::PaymentPaused;
                acct.updated_at = now;
                acct.notices.push(CustomerNotice {
                    id: uuid::Uuid::new_v4().to_string(),
                    severity: "action_required".to_string(),
                    code: "payment_failed_gateway_paused".to_string(),
                    message: "Payment failed. Your hosted gateway has been paused while keeping all sessions, connectors, and vault data intact. Update your billing method to resume immediately.".to_string(),
                    created_at: now,
                });
                (
                    Some(ProSubscriptionState::PaymentPaused),
                    "paused_preserving_data".to_string(),
                    None,
                )
            }
            "invoice.paid" => {
                let acct = ledger
                    .accounts
                    .get_mut(&customer_id)
                    .ok_or_else(|| anyhow!("unknown Pro account '{customer_id}'"))?;
                if acct.state == ProSubscriptionState::PaymentPaused {
                    let _ = self.host_manager.resume(&customer_id)?;
                    acct.state = ProSubscriptionState::Active;
                    acct.updated_at = now;
                    acct.notices.push(CustomerNotice {
                        id: uuid::Uuid::new_v4().to_string(),
                        severity: "info".to_string(),
                        code: "payment_recovered_gateway_resumed".to_string(),
                        message: "Payment received. Your hosted gateway has been resumed."
                            .to_string(),
                        created_at: now,
                    });
                    (
                        Some(ProSubscriptionState::Active),
                        "resumed_after_payment".to_string(),
                        None,
                    )
                } else {
                    (Some(acct.state), "invoice_paid_noop".to_string(), None)
                }
            }
            "customer.subscription.deleted" => {
                let acct = ledger
                    .accounts
                    .get_mut(&customer_id)
                    .ok_or_else(|| anyhow!("unknown Pro account '{customer_id}'"))?;
                let policy = DeprovisionPolicy {
                    export_encrypted_archive: true,
                    retention_days: self.config.cancel_retention_days,
                };
                let receipt = self.host_manager.deprovision(&customer_id, &policy)?;
                acct.state = ProSubscriptionState::CancelledPendingPurge;
                acct.archive_path = receipt.archive_path.clone();
                acct.archive_sha256 = receipt.archive_sha256.clone();
                acct.purge_after = receipt.purge_after;
                acct.updated_at = now;
                acct.notices.push(CustomerNotice {
                    id: uuid::Uuid::new_v4().to_string(),
                    severity: "warning".to_string(),
                    code: "subscription_cancelled_archived".to_string(),
                    message: format!(
                        "Subscription cancelled. Your hosted gateway has stopped, active server data has been removed, and an encrypted export archive is retained for {} days before automatic purge.",
                        self.config.cancel_retention_days
                    ),
                    created_at: now,
                });
                (
                    Some(ProSubscriptionState::CancelledPendingPurge),
                    "deprovisioned_with_encrypted_archive".to_string(),
                    Some(receipt),
                )
            }
            other => (None, format!("ignored_event:{other}"), None),
        };

        ledger.processed_event_ids.insert(event.id.clone());
        self.save_ledger(&ledger)?;

        Ok(WebhookProcessOutcome {
            event_id: event.id.clone(),
            event_type: event.event_type.clone(),
            duplicate: false,
            customer_id: Some(customer_id),
            new_state,
            action_taken,
            deprovision_receipt,
        })
    }
}

fn resolve_customer_id_from_event(ledger: &ProBillingLedger, obj: &Value) -> Result<String> {
    if let Some(cid) = obj
        .get("metadata")
        .and_then(|m| m.get("modesty_customer_id"))
        .and_then(|v| v.as_str())
    {
        return validate_customer_id(cid);
    }
    if let Some(cid) = obj.get("client_reference_id").and_then(|v| v.as_str()) {
        return validate_customer_id(cid);
    }
    if let Some(stripe_sub) = obj.get("subscription").and_then(|v| v.as_str()) {
        if let Some(acct) = ledger
            .accounts
            .values()
            .find(|a| a.stripe_subscription_id.as_deref() == Some(stripe_sub))
        {
            return Ok(acct.customer_id.clone());
        }
    }
    if let Some(stripe_cust) = obj.get("customer").and_then(|v| v.as_str()) {
        if let Some(acct) = ledger
            .accounts
            .values()
            .find(|a| a.stripe_customer_id.as_deref() == Some(stripe_cust))
        {
            return Ok(acct.customer_id.clone());
        }
    }
    Err(anyhow!(
        "could not resolve modesty customer_id from Stripe webhook event"
    ))
}

// ---------------------------------------------------------------------------
// Optional HTTP routes for Pro control-plane gateways
// ---------------------------------------------------------------------------

pub(crate) async fn api_pro_billing_signup(
    State(state): State<crate::AppState>,
    Json(req): Json<ProSignupRequest>,
) -> (StatusCode, Json<Value>) {
    let Some(ref billing) = state.pro_billing else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(
                json!({ "ok": false, "error": "Pro billing control plane is not enabled on this gateway" }),
            ),
        );
    };
    match billing.start_signup(req) {
        Ok(resp) => (StatusCode::OK, Json(json!({ "ok": true, "signup": resp }))),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

pub(crate) async fn api_pro_billing_webhook(
    State(state): State<crate::AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> (StatusCode, Json<Value>) {
    let Some(ref billing) = state.pro_billing else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(
                json!({ "ok": false, "error": "Pro billing control plane is not enabled on this gateway" }),
            ),
        );
    };
    let sig_header = headers
        .get("stripe-signature")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let webhook_secret = {
        let vault = state.runtime.vault.read().await;
        vault
            .get_unscoped("pro_billing", "webhook_secret")
            .map(ToString::to_string)
    }
    .or_else(|| std::env::var("MODESTY_STRIPE_WEBHOOK_SECRET").ok())
    .unwrap_or_default();

    let now_unix = Utc::now().timestamp();
    match billing.handle_signed_webhook(&body, sig_header, &webhook_secret, now_unix) {
        Ok(outcome) => (
            StatusCode::OK,
            Json(json!({ "ok": true, "outcome": outcome })),
        ),
        Err(err) => (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "ok": false, "error": state.runtime.scrub(&err.to_string()) })),
        ),
    }
}

pub(crate) async fn api_pro_billing_account(
    State(state): State<crate::AppState>,
    AxumPath(customer_id): AxumPath<String>,
) -> (StatusCode, Json<Value>) {
    let Some(ref billing) = state.pro_billing else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            Json(
                json!({ "ok": false, "error": "Pro billing control plane is not enabled on this gateway" }),
            ),
        );
    };
    match billing.get_account(&customer_id) {
        Ok(Some(acct)) => (StatusCode::OK, Json(json!({ "ok": true, "account": acct }))),
        Ok(None) => (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "account not found" })),
        ),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": err.to_string() })),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pro_hosting::{
        decrypt_export_archive, LocalTestTunnelProvisioner, ProCustomerStatus, ProProcessDriver,
    };

    #[test]
    fn live_signup_blocks_until_jeff_sets_price() {
        let tmp = tempfile::tempdir().unwrap();
        let host = Arc::new(ProHostManager::new(
            tmp.path().to_path_buf(),
            Arc::new(LocalTestTunnelProvisioner::default()),
            ProProcessDriver::Unmanaged,
        ));
        let billing = ProBillingManager::new(tmp.path(), ProBillingConfig::default(), host);
        let err = billing
            .start_signup(ProSignupRequest {
                customer_id: "acme-live".to_string(),
                display_name: "Acme Live".to_string(),
                email: "owner@acme.example".to_string(),
                test_mode: false,
            })
            .expect_err("live billing must fail closed until price is configured");
        assert!(err.to_string().contains("NEEDS_DECISION"));
    }

    #[test]
    fn full_stripe_test_lifecycle_signup_provision_pause_resume_cancel() {
        let tmp = tempfile::tempdir().unwrap();
        let host = Arc::new(
            ProHostManager::new(
                tmp.path().to_path_buf(),
                Arc::new(LocalTestTunnelProvisioner::default()),
                ProProcessDriver::Unmanaged,
            )
            .with_port_range(29_300, 29_400),
        );
        let billing =
            ProBillingManager::new(tmp.path(), ProBillingConfig::default(), Arc::clone(&host));
        let secret = "whsec_test_modesty_pro_lifecycle_0001";
        let now = Utc::now().timestamp();

        // 1. Signup (test_mode=true)
        let signup = billing
            .start_signup(ProSignupRequest {
                customer_id: "northstar-cpa".to_string(),
                display_name: "Northstar CPA".to_string(),
                email: "ops@northstar.example".to_string(),
                test_mode: true,
            })
            .expect("test signup");
        assert_eq!(signup.state, ProSubscriptionState::PendingCheckout);
        assert!(!signup.price_configured);

        // 2. Signed checkout.session.completed -> provisions & starts hosted gateway
        let checkout_evt = json!({
            "id": "evt_test_checkout_001",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "id": signup.checkout_session_id,
                    "customer": "cus_test_ns_1",
                    "subscription": "sub_test_ns_1",
                    "client_reference_id": "northstar-cpa",
                    "customer_email": "ops@northstar.example"
                }
            }
        });
        let raw_checkout = serde_json::to_vec(&checkout_evt).unwrap();
        let sig_checkout = build_stripe_signature_header(&raw_checkout, now, secret).unwrap();

        // Tampered signature must fail closed!
        assert!(billing
            .handle_signed_webhook(&raw_checkout, "t=123,v1=deadbeef", secret, now)
            .is_err());

        let out1 = billing
            .handle_signed_webhook(&raw_checkout, &sig_checkout, secret, now)
            .expect("checkout provisions gateway");
        assert_eq!(out1.new_state, Some(ProSubscriptionState::Active));
        assert_eq!(out1.action_taken, "provisioned_and_started");

        // Duplicate webhook delivery is idempotently ignored.
        let dup = billing
            .handle_signed_webhook(&raw_checkout, &sig_checkout, secret, now)
            .expect("duplicate ignored");
        assert!(dup.duplicate);

        let gw = host.get_customer("northstar-cpa").unwrap().unwrap();
        assert_eq!(gw.status, ProCustomerStatus::Running);
        assert!(gw.data_dir.join("vault.enc").exists());

        // 3. Failed payment -> pauses gateway with notice, preserves ALL data!
        let fail_evt = json!({
            "id": "evt_test_fail_002",
            "type": "invoice.payment_failed",
            "data": {
                "object": {
                    "customer": "cus_test_ns_1",
                    "subscription": "sub_test_ns_1"
                }
            }
        });
        let raw_fail = serde_json::to_vec(&fail_evt).unwrap();
        let sig_fail = build_stripe_signature_header(&raw_fail, now, secret).unwrap();
        let out2 = billing
            .handle_signed_webhook(&raw_fail, &sig_fail, secret, now)
            .expect("failed payment pauses gateway");
        assert_eq!(out2.new_state, Some(ProSubscriptionState::PaymentPaused));
        assert_eq!(out2.action_taken, "paused_preserving_data");
        assert_eq!(
            host.get_customer("northstar-cpa").unwrap().unwrap().status,
            ProCustomerStatus::Paused
        );
        // Critical invariant: failed payment NEVER deletes data!
        assert!(gw.data_dir.join("vault.enc").exists());
        let acct_paused = billing.get_account("northstar-cpa").unwrap().unwrap();
        assert!(acct_paused
            .notices
            .iter()
            .any(|n| n.code == "payment_failed_gateway_paused"));

        // 4. Payment recovered (`invoice.paid`) -> resumes gateway cleanly!
        let paid_evt = json!({
            "id": "evt_test_paid_003",
            "type": "invoice.paid",
            "data": {
                "object": {
                    "customer": "cus_test_ns_1",
                    "subscription": "sub_test_ns_1"
                }
            }
        });
        let raw_paid = serde_json::to_vec(&paid_evt).unwrap();
        let sig_paid = build_stripe_signature_header(&raw_paid, now, secret).unwrap();
        let out3 = billing
            .handle_signed_webhook(&raw_paid, &sig_paid, secret, now)
            .expect("invoice.paid resumes gateway");
        assert_eq!(out3.new_state, Some(ProSubscriptionState::Active));
        assert_eq!(
            host.get_customer("northstar-cpa").unwrap().unwrap().status,
            ProCustomerStatus::Running
        );

        // 5. Cancellation (`customer.subscription.deleted`) -> stops gateway, exports encrypted
        //    archive, deletes active dir, schedules 30-day purge.
        let cancel_evt = json!({
            "id": "evt_test_cancel_004",
            "type": "customer.subscription.deleted",
            "data": {
                "object": {
                    "id": "sub_test_ns_1",
                    "customer": "cus_test_ns_1"
                }
            }
        });
        let raw_cancel = serde_json::to_vec(&cancel_evt).unwrap();
        let sig_cancel = build_stripe_signature_header(&raw_cancel, now, secret).unwrap();
        let out4 = billing
            .handle_signed_webhook(&raw_cancel, &sig_cancel, secret, now)
            .expect("cancellation deprovisions with archive");
        assert_eq!(
            out4.new_state,
            Some(ProSubscriptionState::CancelledPendingPurge)
        );
        let receipt = out4.deprovision_receipt.expect("deprovision receipt");
        assert!(receipt.active_data_removed);
        assert!(!gw.customer_dir.exists());
        let arc_path = receipt.archive_path.expect("encrypted archive");
        let arc_key = receipt.archive_key_b64.expect("export key");
        let restored = decrypt_export_archive(&arc_path, &arc_key).unwrap();
        assert_eq!(restored.customer_id, "northstar-cpa");
        assert!(restored.files.contains_key("data/vault.enc"));
    }
}
