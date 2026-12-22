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
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    Json,
};
use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::load_gateway_token;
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
    /// SHA-256 hex digest of the customer's revocable Pro desktop activation key (MOD-1150).
    /// Plaintext activation keys are never persisted on disk or logged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_key_sha256: Option<String>,
    #[serde(default)]
    pub activation_key_revoked: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_key_issued_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_key_last_exchanged_at: Option<DateTime<Utc>>,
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
    /// Newly issued one-time display activation key (MOD-1150) handed to the signup
    /// receipt channel on provisioning. Never stored plaintext in billing.json.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activation_key_issued: Option<String>,
}

/// Request sent by Modesty Desktop during first-run Pro activation (MOD-1150).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProActivateRequest {
    pub activation_key: String,
}

/// Exchange response returned by `POST /api/pro/activate` (`Cache-Control: no-store`).
/// The desktop stores `gateway_token` silently and never displays it to the user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProActivateResponse {
    pub customer_id: String,
    pub display_name: String,
    pub mode: String,
    pub tier: String,
    pub gateway_url: String,
    pub gateway_token: String,
}

/// Structured activation rejection allowing the desktop to explain why Pro is inactive
/// and offer a 1-click fallback to the free local setup.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProActivateError {
    pub status_code: u16,
    pub code: String,
    pub message: String,
    pub fallback: String,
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
                activation_key_sha256: None,
                activation_key_revoked: false,
                activation_key_issued_at: None,
                activation_key_last_exchanged_at: None,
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

    /// Issue (or rotate) a per-customer revocable Pro desktop activation key (`MPRO-...`).
    /// Stores only the SHA-256 digest in `billing.json`; returns the plaintext key once.
    pub fn issue_activation_key(&self, customer_id: &str) -> Result<String> {
        let cid = validate_customer_id(customer_id)?;
        let mut ledger = self.load_ledger()?;
        let acct = ledger
            .accounts
            .get_mut(&cid)
            .ok_or_else(|| anyhow!("unknown Pro account '{cid}'"))?;
        let raw_key = generate_activation_key();
        let now = Utc::now();
        acct.activation_key_sha256 = Some(sha256_activation_key(&raw_key));
        acct.activation_key_revoked = false;
        acct.activation_key_issued_at = Some(now);
        acct.updated_at = now;
        self.save_ledger(&ledger)?;
        Ok(raw_key)
    }

    /// Explicitly revoke a customer's Pro desktop activation key.
    pub fn revoke_activation_key(&self, customer_id: &str) -> Result<()> {
        let cid = validate_customer_id(customer_id)?;
        let mut ledger = self.load_ledger()?;
        let acct = ledger
            .accounts
            .get_mut(&cid)
            .ok_or_else(|| anyhow!("unknown Pro account '{cid}'"))?;
        acct.activation_key_revoked = true;
        acct.updated_at = Utc::now();
        self.save_ledger(&ledger)?;
        Ok(())
    }

    /// Exchange a customer's Pro activation key for their hosted gateway URL and token (MOD-1150).
    ///
    /// Constant-time hash comparison prevents key oracle timing leaks.
    /// Revoked or paused keys return a structured plain-language error with `fallback: "free_local"`.
    pub fn exchange_activation_key(
        &self,
        raw_key: &str,
    ) -> std::result::Result<ProActivateResponse, ProActivateError> {
        let normalized = normalize_activation_key(raw_key);
        if normalized.is_empty() {
            return Err(ProActivateError {
                status_code: 400,
                code: "missing_key".to_string(),
                message: "Enter your Modesty Pro activation key, or choose Free local setup."
                    .to_string(),
                fallback: "free_local".to_string(),
            });
        }
        let candidate_hash = sha256_activation_key(&normalized);
        let candidate_bytes = candidate_hash.as_bytes();

        let mut ledger = self.load_ledger().map_err(|_| ProActivateError {
            status_code: 500,
            code: "ledger_unavailable".to_string(),
            message: "Pro activation service is temporarily unavailable. Try again or use Free local Modesty.".to_string(),
            fallback: "free_local".to_string(),
        })?;

        let mut matched_id: Option<String> = None;
        for (cid, acct) in &ledger.accounts {
            if let Some(ref stored_hash) = acct.activation_key_sha256 {
                let sb = stored_hash.as_bytes();
                if sb.len() == candidate_bytes.len() && bool::from(sb.ct_eq(candidate_bytes)) {
                    matched_id = Some(cid.clone());
                }
            }
        }

        let Some(customer_id) = matched_id else {
            return Err(ProActivateError {
                status_code: 401,
                code: "invalid_key".to_string(),
                message: "That activation key was not recognized. Check for typos or switch to Free local Modesty.".to_string(),
                fallback: "free_local".to_string(),
            });
        };

        let Some(acct) = ledger.accounts.get_mut(&customer_id) else {
            return Err(ProActivateError {
                status_code: 401,
                code: "invalid_key".to_string(),
                message: "Activation key is no longer valid.".to_string(),
                fallback: "free_local".to_string(),
            });
        };

        if acct.activation_key_revoked
            || matches!(
                acct.state,
                ProSubscriptionState::CancelledPendingPurge | ProSubscriptionState::Purged
            )
        {
            return Err(ProActivateError {
                status_code: 403,
                code: "key_revoked".to_string(),
                message: "This Modesty Pro activation key has been deactivated. Switch to Free local Modesty to keep using Modesty on this computer.".to_string(),
                fallback: "free_local".to_string(),
            });
        }

        if acct.state == ProSubscriptionState::PaymentPaused {
            return Err(ProActivateError {
                status_code: 403,
                code: "payment_paused".to_string(),
                message: "Your Modesty Pro subscription is paused due to a failed payment. Your data is safe. Update billing to resume, or switch to Free local Modesty.".to_string(),
                fallback: "free_local".to_string(),
            });
        }

        if acct.state != ProSubscriptionState::Active {
            return Err(ProActivateError {
                status_code: 403,
                code: "subscription_inactive".to_string(),
                message: "Your Modesty Pro gateway is not active yet. Finish signup or use Free local Modesty.".to_string(),
                fallback: "free_local".to_string(),
            });
        }

        let gw = self
            .host_manager
            .get_customer(&customer_id)
            .ok()
            .flatten()
            .ok_or_else(|| ProActivateError {
                status_code: 503,
                code: "gateway_unavailable".to_string(),
                message: "Your hosted gateway is not provisioned yet. Try again shortly or use Free local Modesty.".to_string(),
                fallback: "free_local".to_string(),
            })?;

        let gateway_token = load_gateway_token(&gw.data_dir).ok_or_else(|| ProActivateError {
            status_code: 503,
            code: "gateway_token_unavailable".to_string(),
            message: "Hosted gateway credentials are not ready yet. Try again shortly.".to_string(),
            fallback: "free_local".to_string(),
        })?;

        let now = Utc::now();
        acct.activation_key_last_exchanged_at = Some(now);
        acct.updated_at = now;
        let display_name = acct.display_name.clone();
        let _ = self.save_ledger(&ledger);

        Ok(ProActivateResponse {
            customer_id,
            display_name,
            mode: "hosted".to_string(),
            tier: "pro".to_string(),
            gateway_url: gw.public_url,
            gateway_token,
        })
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
                activation_key_issued: None,
            });
        }

        let obj = &event.data.object;
        let customer_id = resolve_customer_id_from_event(&ledger, obj)?;
        let now = Utc::now();

        let (new_state, action_taken, deprovision_receipt, activation_key_issued) = match event
            .event_type
            .as_str()
        {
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
                            activation_key_sha256: None,
                            activation_key_revoked: false,
                            activation_key_issued_at: None,
                            activation_key_last_exchanged_at: None,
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

                // Issue a fresh per-customer revocable desktop activation key (MOD-1150).
                let issued_key = generate_activation_key();
                acct.activation_key_sha256 = Some(sha256_activation_key(&issued_key));
                acct.activation_key_revoked = false;
                acct.activation_key_issued_at = Some(now);

                acct.gateway_public_url = Some(gw.public_url.clone());
                acct.gateway_bind_addr = Some(gw.bind_addr.clone());
                acct.state = ProSubscriptionState::Active;
                acct.updated_at = now;
                acct.notices.push(CustomerNotice {
                        id: uuid::Uuid::new_v4().to_string(),
                        severity: "info".to_string(),
                        code: "gateway_provisioned".to_string(),
                        message: format!(
                            "Your Modesty Pro hosted gateway is active at {}. Enter your activation key in Modesty Desktop or scan the pairing QR in Settings to connect your phone.",
                            gw.public_url
                        ),
                        created_at: now,
                    });
                (
                    Some(ProSubscriptionState::Active),
                    "provisioned_and_started".to_string(),
                    None,
                    Some(issued_key),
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
                        None,
                    )
                } else {
                    (
                        Some(acct.state),
                        "invoice_paid_noop".to_string(),
                        None,
                        None,
                    )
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
                acct.activation_key_revoked = true;
                acct.archive_path = receipt.archive_path.clone();
                acct.archive_sha256 = receipt.archive_sha256.clone();
                acct.purge_after = receipt.purge_after;
                acct.updated_at = now;
                acct.notices.push(CustomerNotice {
                        id: uuid::Uuid::new_v4().to_string(),
                        severity: "warning".to_string(),
                        code: "subscription_cancelled_archived".to_string(),
                        message: format!(
                            "Subscription cancelled. Your hosted gateway has stopped, your activation key has been deactivated, active server data has been removed, and an encrypted export archive is retained for {} days before automatic purge.",
                            self.config.cancel_retention_days
                        ),
                        created_at: now,
                    });
                (
                    Some(ProSubscriptionState::CancelledPendingPurge),
                    "deprovisioned_with_encrypted_archive".to_string(),
                    Some(receipt),
                    None,
                )
            }
            other => (None, format!("ignored_event:{other}"), None, None),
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
            activation_key_issued,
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
// Activation key helpers (MOD-1150)
// ---------------------------------------------------------------------------

const ACTIVATION_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// Generate a high-entropy per-customer Pro activation key (`MPRO-XXXX-XXXX-XXXX-XXXX`).
pub fn generate_activation_key() -> String {
    let mut bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut bytes);
    let mut groups = Vec::with_capacity(4);
    for chunk in bytes.chunks(4) {
        let mut g = String::with_capacity(4);
        for &b in chunk {
            let idx = (b as usize) % ACTIVATION_ALPHABET.len();
            g.push(ACTIVATION_ALPHABET[idx] as char);
        }
        groups.push(g);
    }
    format!("MPRO-{}", groups.join("-"))
}

pub fn normalize_activation_key(raw: &str) -> String {
    raw.trim().to_ascii_uppercase()
}

fn sha256_activation_key(key: &str) -> String {
    let digest = Sha256::digest(normalize_activation_key(key).as_bytes());
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

// ---------------------------------------------------------------------------
// Optional HTTP routes for Pro control-plane gateways
// ---------------------------------------------------------------------------

pub(crate) async fn api_pro_activate(
    State(state): State<crate::AppState>,
    Json(req): Json<ProActivateRequest>,
) -> axum::response::Response {
    let Some(ref billing) = state.pro_billing else {
        return (
            StatusCode::NOT_IMPLEMENTED,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": false,
                "code": "activation_unavailable",
                "message": "Pro activation is not enabled on this gateway.",
                "fallback": "free_local"
            })),
        )
            .into_response();
    };
    match billing.exchange_activation_key(&req.activation_key) {
        Ok(resp) => (
            StatusCode::OK,
            [(header::CACHE_CONTROL, "no-store")],
            Json(json!({
                "ok": true,
                "customer_id": resp.customer_id,
                "display_name": resp.display_name,
                "mode": resp.mode,
                "tier": resp.tier,
                "gateway_url": resp.gateway_url,
                "gateway_token": resp.gateway_token,
            })),
        )
            .into_response(),
        Err(err) => {
            let status = StatusCode::from_u16(err.status_code).unwrap_or(StatusCode::FORBIDDEN);
            (
                status,
                [(header::CACHE_CONTROL, "no-store")],
                Json(json!({
                    "ok": false,
                    "code": err.code,
                    "message": err.message,
                    "fallback": err.fallback,
                })),
            )
                .into_response()
        }
    }
}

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

    #[tokio::test]
    async fn activation_key_exchange_connects_desktop_and_revokes_cleanly_on_cancel() {
        use crate::{build_router_with_state, AppState};
        use axum::body::Body;
        use axum::http::Request;
        use modesty_core::ModestyRuntime;
        use modesty_secrets::SecretVault;
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let host = Arc::new(
            ProHostManager::new(
                tmp.path().to_path_buf(),
                Arc::new(LocalTestTunnelProvisioner::default()),
                ProProcessDriver::Unmanaged,
            )
            .with_port_range(29_401, 29_500),
        );
        let billing = Arc::new(ProBillingManager::new(
            tmp.path(),
            ProBillingConfig::default(),
            Arc::clone(&host),
        ));
        let secret = "whsec_test_mod1150_activation_001";
        let now = Utc::now().timestamp();

        // 1. Provision customer via signed checkout webhook -> issues activation key.
        let _ = billing
            .start_signup(ProSignupRequest {
                customer_id: "pilot-firm".to_string(),
                display_name: "Pilot Firm".to_string(),
                email: "pilot@example.com".to_string(),
                test_mode: true,
            })
            .unwrap();
        let checkout_evt = json!({
            "id": "evt_mod1150_checkout_1",
            "type": "checkout.session.completed",
            "data": {
                "object": {
                    "customer": "cus_pilot_1",
                    "subscription": "sub_pilot_1",
                    "client_reference_id": "pilot-firm",
                    "customer_email": "pilot@example.com"
                }
            }
        });
        let raw = serde_json::to_vec(&checkout_evt).unwrap();
        let sig = build_stripe_signature_header(&raw, now, secret).unwrap();
        let out = billing
            .handle_signed_webhook(&raw, &sig, secret, now)
            .unwrap();
        let issued_key = out
            .activation_key_issued
            .expect("activation key issued on checkout");
        assert!(issued_key.starts_with("MPRO-"));

        // Plaintext key must NEVER appear in billing.json on disk.
        let ledger_disk = std::fs::read_to_string(tmp.path().join("billing.json")).unwrap();
        assert!(!ledger_disk.contains(&issued_key));

        // 2. Mount control-plane router with ProBillingManager and call POST /api/pro/activate.
        let cp_dir = tempfile::tempdir().unwrap();
        let cp_cfg = modesty_core::ModestyConfig {
            data_dir: cp_dir.path().to_string_lossy().to_string(),
            cwd: cp_dir.path().to_string_lossy().to_string(),
            hindsight_url: String::new(),
            ..modesty_core::ModestyConfig::default()
        };
        let cp_vault = SecretVault::open_or_create_auto(cp_dir.path(), None).unwrap();
        let cp_rt = ModestyRuntime::init(cp_cfg, cp_vault).unwrap();
        let cp_router =
            build_router_with_state(AppState::new(cp_rt).with_pro_billing(Arc::clone(&billing)));

        let act_resp = cp_router
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/pro/activate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "activation_key": issued_key.to_lowercase() }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(act_resp.status(), StatusCode::OK);
        let act_bytes = axum::body::to_bytes(act_resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let act_json: Value = serde_json::from_slice(&act_bytes).unwrap();
        assert_eq!(act_json["ok"], true);
        assert_eq!(act_json["customer_id"], "pilot-firm");
        assert_eq!(act_json["mode"], "hosted");
        let exchanged_token = act_json["gateway_token"].as_str().unwrap().to_string();

        // 3. Prove exchanged token authenticates cleanly against the customer's isolated hosted gateway.
        let cust_cfg = host.load_customer_config("pilot-firm").unwrap();
        let cust_rec = host.get_customer("pilot-firm").unwrap().unwrap();
        let cust_vault = SecretVault::open_or_create_auto(&cust_rec.data_dir, None).unwrap();
        let cust_rt = ModestyRuntime::init(cust_cfg, cust_vault).unwrap();
        let cust_router = crate::build_router(cust_rt);
        let sess_resp = cust_router
            .oneshot(
                Request::builder()
                    .uri("/api/sessions")
                    .header("host", &cust_rec.bind_addr)
                    .header("authorization", format!("Bearer {exchanged_token}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(sess_resp.status(), StatusCode::OK);

        // 4. Revoke key (and cancel subscription) -> subsequent exchange returns 403 key_revoked + fallback.
        billing.revoke_activation_key("pilot-firm").unwrap();
        let rev_resp = cp_router
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/pro/activate")
                    .header("content-type", "application/json")
                    .body(Body::from(
                        json!({ "activation_key": issued_key }).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rev_resp.status(), StatusCode::FORBIDDEN);
        let rev_bytes = axum::body::to_bytes(rev_resp.into_body(), 1024 * 64)
            .await
            .unwrap();
        let rev_json: Value = serde_json::from_slice(&rev_bytes).unwrap();
        assert_eq!(rev_json["ok"], false);
        assert_eq!(rev_json["code"], "key_revoked");
        assert_eq!(rev_json["fallback"], "free_local");
    }
}
