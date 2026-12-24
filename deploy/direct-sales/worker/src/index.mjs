/**
 * Onyx Intelligence Systems — Modesty Direct Download & Pro Checkout Worker
 *
 * Zero-dependency Cloudflare Worker (ES module, Web Crypto + fetch) that fronts
 * the existing `onyxisystems.com` static ASSETS binding and provides:
 *   GET  /api/modesty/release               — Free ($0) multi-OS installer metadata + SHA-256
 *   GET  /api/modesty/download?platform=    — streams verified installer directly from R2 (Free $0)
 *                                             (also accepts legacy signed ?token= links)
 *   POST /api/modesty/checkout              — creates an optional $5/month Modesty Pro Stripe session
 *   POST /api/modesty/webhook               — verifies Stripe HMAC-SHA256 webhook events
 *   GET  /api/modesty/order?session_id=     — verifies a completed Modesty Pro checkout session
 */

const PRO_PRICE_CENTS_MONTHLY = 500;
const CURRENCY = "usd";
const DESKTOP_PRODUCT_SLUG = "modesty-desktop";
const PRO_PRODUCT_SLUG = "modesty-pro";
const STRIPE_WEBHOOK_TOLERANCE_SECS = 300;
const STRIPE_API_BASE = "https://api.stripe.com/v1";

function jsonResp(payload, status = 200, extraHeaders = {}) {
  return new Response(JSON.stringify(payload, null, 2), {
    status,
    headers: {
      "Content-Type": "application/json; charset=utf-8",
      "Cache-Control": "no-store",
      ...extraHeaders,
    },
  });
}

function hexToBytes(hex) {
  if (typeof hex !== "string" || hex.length % 2 !== 0 || !/^[0-9a-fA-F]+$/.test(hex)) {
    return null;
  }
  const out = new Uint8Array(hex.length / 2);
  for (let i = 0; i < out.length; i++) {
    out[i] = parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

function b64urlEncode(bytes) {
  let bin = "";
  for (let i = 0; i < bytes.length; i++) bin += String.fromCharCode(bytes[i]);
  return btoa(bin).replace(/\+/g, "-").replace(/\//g, "_").replace(/=+$/g, "");
}

function b64urlDecode(str) {
  if (typeof str !== "string" || !/^[A-Za-z0-9_-]+$/.test(str)) return null;
  const padded = str.replace(/-/g, "+").replace(/_/g, "/") + "=".repeat((4 - (str.length % 4)) % 4);
  try {
    const bin = atob(padded);
    const out = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
    return out;
  } catch {
    return null;
  }
}

function timingSafeEqual(a, b) {
  if (!a || !b || a.length !== b.length) return false;
  let diff = 0;
  for (let i = 0; i < a.length; i++) diff |= a[i] ^ b[i];
  return diff === 0;
}

async function hmacSha256(secret, message) {
  const enc = new TextEncoder();
  const key = await crypto.subtle.importKey(
    "raw",
    enc.encode(secret),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"]
  );
  const sig = await crypto.subtle.sign("HMAC", key, enc.encode(message));
  return new Uint8Array(sig);
}

export async function signDownloadToken(secret, claims) {
  const body = b64urlEncode(new TextEncoder().encode(JSON.stringify(claims)));
  const sig = b64urlEncode(await hmacSha256(secret, body));
  return `${body}.${sig}`;
}

export async function verifyDownloadToken(secret, token, nowSecs = Math.floor(Date.now() / 1000)) {
  if (typeof token !== "string") return { ok: false, error: "missing token" };
  const parts = token.split(".");
  if (parts.length !== 2) return { ok: false, error: "malformed token" };
  const [body, sigB64] = parts;
  const providedSig = b64urlDecode(sigB64);
  if (!providedSig) return { ok: false, error: "invalid token signature encoding" };
  const expectedSig = await hmacSha256(secret, body);
  if (!timingSafeEqual(providedSig, expectedSig)) {
    return { ok: false, error: "invalid token signature" };
  }
  const rawBytes = b64urlDecode(body);
  if (!rawBytes) return { ok: false, error: "invalid token payload" };
  let claims;
  try {
    claims = JSON.parse(new TextDecoder().decode(rawBytes));
  } catch {
    return { ok: false, error: "unparseable token payload" };
  }
  if (!claims || typeof claims.exp !== "number" || nowSecs > claims.exp) {
    return { ok: false, error: "download link expired" };
  }
  if (!claims.r2_key || !claims.filename || !claims.sha256) {
    return { ok: false, error: "incomplete token claims" };
  }
  return { ok: true, claims };
}

export async function verifyStripeWebhookSignature(
  secret,
  sigHeader,
  rawBody,
  nowSecs = Math.floor(Date.now() / 1000)
) {
  if (!secret) return { ok: false, error: "STRIPE_WEBHOOK_SECRET not configured" };
  if (typeof sigHeader !== "string" || !sigHeader.trim()) {
    return { ok: false, error: "missing Stripe-Signature header" };
  }
  let timestamp = null;
  const v1Sigs = [];
  for (const part of sigHeader.split(",")) {
    const idx = part.indexOf("=");
    if (idx <= 0) continue;
    const k = part.slice(0, idx).trim();
    const v = part.slice(idx + 1).trim();
    if (k === "t") timestamp = Number(v);
    if (k === "v1") v1Sigs.push(v);
  }
  if (!Number.isFinite(timestamp) || v1Sigs.length === 0) {
    return { ok: false, error: "malformed Stripe-Signature header" };
  }
  if (Math.abs(nowSecs - timestamp) > STRIPE_WEBHOOK_TOLERANCE_SECS) {
    return { ok: false, error: "Stripe webhook timestamp outside replay window" };
  }
  const expected = await hmacSha256(secret, `${timestamp}.${rawBody}`);
  for (const candHex of v1Sigs) {
    const candBytes = hexToBytes(candHex);
    if (candBytes && timingSafeEqual(candBytes, expected)) {
      return { ok: true, timestamp };
    }
  }
  return { ok: false, error: "Stripe webhook signature mismatch" };
}

function isRealSha256(sha) {
  return typeof sha === "string" && /^[0-9a-fA-F]{64}$/.test(sha);
}

function defaultVerifyCmd(platform, filename) {
  const safe = filename || "Modesty-installer";
  if (String(platform).startsWith("windows")) {
    return `Get-FileHash .\\${safe} -Algorithm SHA256`;
  }
  if (String(platform).startsWith("macos")) {
    return `shasum -a 256 ./${safe}`;
  }
  return `sha256sum ./${safe}`;
}

function normalizeArtifact(pid, raw, fallbackVersion, fallbackPublishedAt) {
  const filename = raw.filename || "";
  const r2Key = raw.r2_key || "";
  const sha256 = raw.sha256 || "";
  const available = Boolean(r2Key && filename && isRealSha256(sha256));
  return {
    platform: pid,
    label: raw.label || pid,
    os: raw.os || pid.split("-")[0] || "unknown",
    arch: raw.arch || "x64",
    format: raw.format || "",
    version: raw.version || fallbackVersion || "pending",
    filename,
    r2_key: r2Key,
    size_bytes: typeof raw.size_bytes === "number" ? raw.size_bytes : 0,
    sha256,
    verify_cmd: raw.verify_cmd || defaultVerifyCmd(pid, filename),
    published_at: raw.published_at || fallbackPublishedAt || "",
    available,
    download_url: available ? `/api/modesty/download?platform=${encodeURIComponent(pid)}` : "",
  };
}

function normalizeManifest(parsed) {
  const version = parsed.version || "pending";
  const publishedAt = parsed.published_at || "";
  const artifacts = {};

  if (parsed.artifacts && typeof parsed.artifacts === "object") {
    for (const [pid, raw] of Object.entries(parsed.artifacts)) {
      if (raw && typeof raw === "object") {
        artifacts[pid] = normalizeArtifact(pid, raw, version, publishedAt);
      }
    }
  } else if (parsed.filename || parsed.r2_key) {
    const pid = parsed.platform || "windows-x64";
    artifacts[pid] = normalizeArtifact(pid, parsed, version, publishedAt);
  }

  const list = Object.values(artifacts);
  const primary = list.find((a) => a.available) || list[0] || null;
  const available = list.some((a) => a.available);

  return {
    available,
    product: DESKTOP_PRODUCT_SLUG,
    tier: "free",
    price_usd: 0,
    pro_price_usd_monthly: 5,
    platform: primary ? primary.platform : parsed.platform || "windows-x64",
    version,
    filename: primary ? primary.filename : parsed.filename || "Modesty-1.0.0.0.msix",
    size_bytes: primary ? primary.size_bytes : parsed.size_bytes || 0,
    sha256: primary ? primary.sha256 : parsed.sha256 || "",
    r2_key: primary ? primary.r2_key : parsed.r2_key || "",
    download_url: primary ? primary.download_url : "",
    published_at: publishedAt,
    artifacts,
  };
}

async function loadReleaseManifest(env) {
  if (env.RELEASES && typeof env.RELEASES.get === "function") {
    const obj = await env.RELEASES.get("releases/manifest.json");
    if (obj) {
      return normalizeManifest(JSON.parse(await obj.text()));
    }
  }
  if (env.MODESTY_RELEASE_MANIFEST_JSON) {
    return normalizeManifest(JSON.parse(env.MODESTY_RELEASE_MANIFEST_JSON));
  }
  return normalizeManifest({
    product: DESKTOP_PRODUCT_SLUG,
    platform: "windows-x64",
    version: "pending",
    filename: "Modesty-1.0.0.0.msix",
    size_bytes: 0,
    sha256: "",
    r2_key: "",
    published_at: "",
  });
}

function publicArtifact(a) {
  return {
    available: a.available,
    platform: a.platform,
    label: a.label,
    os: a.os,
    arch: a.arch,
    format: a.format,
    version: a.version,
    filename: a.filename,
    size_bytes: a.size_bytes,
    sha256: a.sha256,
    verify_cmd: a.verify_cmd,
    published_at: a.published_at,
    download_url: a.download_url,
  };
}

function getFetchImpl(env) {
  return typeof env.__fetch === "function" ? env.__fetch : fetch;
}

async function handleRelease(env) {
  const m = await loadReleaseManifest(env);
  const publicArtifacts = {};
  for (const [pid, a] of Object.entries(m.artifacts)) {
    publicArtifacts[pid] = publicArtifact(a);
  }
  return jsonResp(
    {
      available: m.available,
      product: DESKTOP_PRODUCT_SLUG,
      tier: "free",
      price_usd: 0,
      pro_price_usd_monthly: 5,
      platform: m.platform,
      version: m.version,
      filename: m.filename,
      size_bytes: m.size_bytes,
      sha256: m.sha256,
      download_url: m.download_url,
      published_at: m.published_at,
      artifacts: publicArtifacts,
    },
    200,
    { "Cache-Control": "public, max-age=60" }
  );
}

async function handleCheckout(request, env) {
  if (!env.STRIPE_SECRET_KEY) {
    return jsonResp(
      { error: "Modesty Pro Stripe checkout is not configured yet (STRIPE_SECRET_KEY missing)." },
      503
    );
  }
  const siteOrigin = (env.SITE_ORIGIN || new URL(request.url).origin).replace(/\/+$/, "");
  const form = new URLSearchParams();
  form.set("mode", "subscription");
  form.set("line_items[0][quantity]", "1");
  if (env.STRIPE_PRO_PRICE_ID) {
    form.set("line_items[0][price]", env.STRIPE_PRO_PRICE_ID);
  } else {
    form.set("line_items[0][price_data][currency]", CURRENCY);
    form.set("line_items[0][price_data][unit_amount]", String(PRO_PRICE_CENTS_MONTHLY));
    form.set("line_items[0][price_data][recurring][interval]", "month");
    form.set(
      "line_items[0][price_data][product_data][name]",
      "Modesty Pro (Onyx Intelligence Systems LLC)"
    );
    form.set(
      "line_items[0][price_data][product_data][description]",
      "Optional hosted Onyx gateway, powered connectors, and AI-assisted hill climb. Cancel anytime."
    );
  }
  form.set("metadata[product]", PRO_PRODUCT_SLUG);
  form.set("metadata[tier]", "pro");
  form.set(
    "success_url",
    `${siteOrigin}/modesty/download/?pro_session_id={CHECKOUT_SESSION_ID}`
  );
  form.set("cancel_url", `${siteOrigin}/modesty/download/?canceled=1`);

  const fetchImpl = getFetchImpl(env);
  const stripeRes = await fetchImpl(`${STRIPE_API_BASE}/checkout/sessions`, {
    method: "POST",
    headers: {
      Authorization: `Bearer ${env.STRIPE_SECRET_KEY}`,
      "Content-Type": "application/x-www-form-urlencoded",
    },
    body: form.toString(),
  });
  const stripeData = await stripeRes.json().catch(() => ({}));
  if (!stripeRes.ok || !stripeData.url) {
    return jsonResp(
      { error: stripeData.error?.message || `Stripe checkout error (HTTP ${stripeRes.status})` },
      502
    );
  }
  return jsonResp({ checkout_url: stripeData.url, session_id: stripeData.id }, 200);
}

async function handleWebhook(request, env) {
  const rawBody = await request.text();
  const sigHeader = request.headers.get("Stripe-Signature") || "";
  const nowSecs = typeof env.__nowSecs === "number" ? env.__nowSecs : Math.floor(Date.now() / 1000);
  const check = await verifyStripeWebhookSignature(
    env.STRIPE_WEBHOOK_SECRET,
    sigHeader,
    rawBody,
    nowSecs
  );
  if (!check.ok) {
    return jsonResp({ error: check.error }, 400);
  }
  let event;
  try {
    event = JSON.parse(rawBody);
  } catch {
    return jsonResp({ error: "invalid JSON body" }, 400);
  }
  return jsonResp({ received: true, event_type: event.type || "unknown" }, 200);
}

async function handleOrder(request, env) {
  if (!env.STRIPE_SECRET_KEY) {
    return jsonResp({ error: "Modesty Pro order verification is not configured yet." }, 503);
  }
  const url = new URL(request.url);
  const sessionId = (url.searchParams.get("session_id") || "").trim();
  if (!sessionId || !/^cs_(?:test|live)_[A-Za-z0-9]+$/.test(sessionId)) {
    return jsonResp({ error: "Invalid Stripe checkout session_id." }, 400);
  }

  const fetchImpl = getFetchImpl(env);
  const stripeRes = await fetchImpl(
    `${STRIPE_API_BASE}/checkout/sessions/${encodeURIComponent(sessionId)}`,
    {
      method: "GET",
      headers: { Authorization: `Bearer ${env.STRIPE_SECRET_KEY}` },
    }
  );
  const session = await stripeRes.json().catch(() => ({}));
  if (!stripeRes.ok) {
    return jsonResp(
      { error: session.error?.message || `Stripe lookup failed (HTTP ${stripeRes.status})` },
      stripeRes.status === 404 ? 404 : 502
    );
  }
  if (session.payment_status !== "paid" || session.amount_total !== PRO_PRICE_CENTS_MONTHLY) {
    return jsonResp({ error: "Checkout session is not paid for Modesty Pro." }, 402);
  }
  if (session.metadata?.product && session.metadata.product !== PRO_PRODUCT_SLUG) {
    return jsonResp({ error: "Checkout session does not match Modesty Pro." }, 403);
  }

  return jsonResp({
    active: true,
    product: PRO_PRODUCT_SLUG,
    tier: "pro",
    price_usd_monthly: 5,
    customer_email: session.customer_details?.email || null,
    subscription_id: session.subscription || null,
  });
}

async function streamR2Artifact(env, r2Key, filename, sha256, cacheControl) {
  if (!env.RELEASES || typeof env.RELEASES.get !== "function") {
    return jsonResp({ error: "Releases R2 bucket binding not configured." }, 503);
  }
  const obj = await env.RELEASES.get(r2Key);
  if (!obj) {
    return jsonResp({ error: "Installer artifact not found in storage." }, 404);
  }
  const safeName = String(filename).replace(/[^A-Za-z0-9._-]/g, "_");
  return new Response(obj.body, {
    status: 200,
    headers: {
      "Content-Type": "application/octet-stream",
      "Content-Disposition": `attachment; filename="${safeName}"`,
      "X-Content-SHA256": sha256,
      "Cache-Control": cacheControl,
    },
  });
}

async function handleDownload(request, env) {
  const url = new URL(request.url);
  const token = url.searchParams.get("token");

  // Optional legacy signed-token download path (preserved for private/pre-release links)
  if (token !== null && token !== "") {
    if (!env.DOWNLOAD_SIGNING_SECRET) {
      return jsonResp({ error: "Download signing not configured." }, 503);
    }
    const nowSecs =
      typeof env.__nowSecs === "number" ? env.__nowSecs : Math.floor(Date.now() / 1000);
    const verified = await verifyDownloadToken(env.DOWNLOAD_SIGNING_SECRET, token, nowSecs);
    if (!verified.ok) {
      return jsonResp({ error: verified.error }, 403);
    }
    const { r2_key, filename, sha256 } = verified.claims;
    return streamR2Artifact(env, r2_key, filename, sha256, "private, no-store");
  }

  // Default public Free ($0) Modesty Desktop download by platform
  const manifest = await loadReleaseManifest(env);
  if (!manifest.available) {
    return jsonResp({ error: "Desktop installer release manifest is not published yet." }, 503);
  }

  const requestedPlatform = (url.searchParams.get("platform") || manifest.platform || "").trim();
  if (!requestedPlatform || !/^[a-z0-9._-]+$/i.test(requestedPlatform)) {
    return jsonResp({ error: "Invalid platform parameter." }, 400);
  }

  const artifact = manifest.artifacts[requestedPlatform];
  if (!artifact || !artifact.available) {
    return jsonResp(
      {
        error: `No published installer for platform '${requestedPlatform}'.`,
        available_platforms: Object.values(manifest.artifacts)
          .filter((a) => a.available)
          .map((a) => a.platform),
      },
      404
    );
  }

  return streamR2Artifact(
    env,
    artifact.r2_key,
    artifact.filename,
    artifact.sha256,
    "public, max-age=300"
  );
}

const NOT_FOUND_HTML = `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>Page not found | Onyx Intelligence Systems</title><style>body{margin:0;background:#f7f6f2;color:#0a0a0b;font-family:-apple-system,BlinkMacSystemFont,"Helvetica Neue",Arial,sans-serif;display:grid;place-items:center;min-height:100vh;padding:24px}main{max-width:480px;background:#fff;border:1px solid #dcdad0;border-radius:8px;padding:36px}p{color:#494843;line-height:1.6}a{display:inline-block;margin-top:12px;padding:10px 18px;background:#0a0a0b;color:#fff;text-decoration:none;border-radius:999px;font-size:14px}</style></head><body><main><h1>Page not found</h1><p>The requested page is not available on onyxisystems.com.</p><a href="/">Return to Onyx Intelligence Systems</a></main></body></html>`;

export default {
  async fetch(request, env) {
    const url = new URL(request.url);
    if (url.hostname === "www.onyxisystems.com") {
      url.hostname = "onyxisystems.com";
      return Response.redirect(url.toString(), 301);
    }

    const { pathname } = url;

    if (pathname === "/api/modesty/release" && request.method === "GET") {
      return handleRelease(env);
    }
    if (pathname === "/api/modesty/checkout" && request.method === "POST") {
      return handleCheckout(request, env);
    }
    if (pathname === "/api/modesty/webhook" && request.method === "POST") {
      return handleWebhook(request, env);
    }
    if (pathname === "/api/modesty/order" && request.method === "GET") {
      return handleOrder(request, env);
    }
    if (pathname === "/api/modesty/download" && request.method === "GET") {
      return handleDownload(request, env);
    }

    if (env.ASSETS && typeof env.ASSETS.fetch === "function") {
      const assetRes = await env.ASSETS.fetch(request);
      if (assetRes.status !== 404) {
        return assetRes;
      }
    }
    if (pathname.startsWith("/api/")) {
      return jsonResp({ error: "Not found" }, 404);
    }
    return new Response(NOT_FOUND_HTML, {
      status: 404,
      headers: { "content-type": "text/html; charset=utf-8" },
    });
  },
};
