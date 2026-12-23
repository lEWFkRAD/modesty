/**
 * Onyx Intelligence Systems — Modesty Direct Sales & Verified Download Worker
 *
 * Zero-dependency Cloudflare Worker (ES module, Web Crypto + fetch) that fronts
 * the existing `onyxisystems.com` static ASSETS binding and adds the MOD-870
 * Comment 2 direct sales endpoints:
 *   GET  /api/modesty/release            — published installer metadata + SHA-256
 *   POST /api/modesty/checkout           — creates a $15 one-time Stripe Checkout Session
 *   POST /api/modesty/webhook            — verifies Stripe HMAC-SHA256 webhook events
 *   GET  /api/modesty/order?session_id=  — verifies paid session & mints 15m download token
 *   GET  /api/modesty/download?token=    — verifies signed token & streams installer from R2
 */

const PRICE_CENTS = 1500;
const CURRENCY = "usd";
const PRODUCT_SLUG = "modesty-desktop";
const DOWNLOAD_TOKEN_TTL_SECS = 15 * 60;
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

function bytesToHex(bytes) {
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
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

async function loadReleaseManifest(env) {
  if (env.RELEASES && typeof env.RELEASES.get === "function") {
    const obj = await env.RELEASES.get("releases/manifest.json");
    if (obj) {
      const parsed = JSON.parse(await obj.text());
      return { ...parsed, available: Boolean(parsed.r2_key && parsed.sha256) };
    }
  }
  if (env.MODESTY_RELEASE_MANIFEST_JSON) {
    const parsed = JSON.parse(env.MODESTY_RELEASE_MANIFEST_JSON);
    return { ...parsed, available: Boolean(parsed.r2_key && parsed.sha256) };
  }
  return {
    available: false,
    product: PRODUCT_SLUG,
    price_usd: 15,
    version: "pending",
    filename: "Modesty-1.0.0.0.msix",
    size_bytes: 0,
    sha256: "",
    r2_key: "",
    published_at: "",
  };
}

function getFetchImpl(env) {
  return typeof env.__fetch === "function" ? env.__fetch : fetch;
}

async function handleRelease(env) {
  const m = await loadReleaseManifest(env);
  return jsonResp(
    {
      available: m.available,
      product: PRODUCT_SLUG,
      price_usd: 15,
      platform: m.platform || "windows-x64",
      version: m.version,
      filename: m.filename,
      size_bytes: m.size_bytes,
      sha256: m.sha256,
      published_at: m.published_at,
    },
    200,
    { "Cache-Control": "public, max-age=60" }
  );
}

async function handleCheckout(request, env) {
  if (!env.STRIPE_SECRET_KEY) {
    return jsonResp(
      { error: "Stripe checkout is not configured yet (STRIPE_SECRET_KEY missing)." },
      503
    );
  }
  const manifest = await loadReleaseManifest(env);
  if (!manifest.available) {
    return jsonResp(
      { error: "Signed desktop installer release manifest is not published yet." },
      503
    );
  }
  const siteOrigin = (env.SITE_ORIGIN || new URL(request.url).origin).replace(/\/+$/, "");
  const form = new URLSearchParams();
  form.set("mode", "payment");
  form.set("line_items[0][quantity]", "1");
  form.set("line_items[0][price_data][currency]", CURRENCY);
  form.set("line_items[0][price_data][unit_amount]", String(PRICE_CENTS));
  form.set("line_items[0][price_data][product_data][name]", "Modesty Desktop (Onyx Intelligence Systems LLC)");
  form.set(
    "line_items[0][price_data][product_data][description]",
    `One-time desktop license for Modesty ${manifest.version} (signed installer + published SHA-256).`
  );
  form.set("metadata[product]", PRODUCT_SLUG);
  form.set("metadata[version]", manifest.version);
  form.set(
    "success_url",
    `${siteOrigin}/modesty/download/?session_id={CHECKOUT_SESSION_ID}`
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
  if (!env.STRIPE_SECRET_KEY || !env.DOWNLOAD_SIGNING_SECRET) {
    return jsonResp({ error: "Order verification is not configured yet." }, 503);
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
  if (session.payment_status !== "paid" || session.amount_total !== PRICE_CENTS) {
    return jsonResp({ error: "Checkout session is not paid for Modesty Desktop." }, 402);
  }
  if (session.metadata?.product && session.metadata.product !== PRODUCT_SLUG) {
    return jsonResp({ error: "Checkout session does not match Modesty Desktop." }, 403);
  }

  const manifest = await loadReleaseManifest(env);
  if (!manifest.available) {
    return jsonResp({ error: "Release artifact manifest unavailable." }, 503);
  }

  const nowSecs = typeof env.__nowSecs === "number" ? env.__nowSecs : Math.floor(Date.now() / 1000);
  const exp = nowSecs + DOWNLOAD_TOKEN_TTL_SECS;
  const token = await signDownloadToken(env.DOWNLOAD_SIGNING_SECRET, {
    sid: sessionId,
    product: PRODUCT_SLUG,
    version: manifest.version,
    filename: manifest.filename,
    r2_key: manifest.r2_key,
    sha256: manifest.sha256,
    iat: nowSecs,
    exp,
  });

  return jsonResp({
    paid: true,
    version: manifest.version,
    filename: manifest.filename,
    size_bytes: manifest.size_bytes,
    sha256: manifest.sha256,
    expires_at: new Date(exp * 1000).toISOString(),
    download_url: `/api/modesty/download?token=${encodeURIComponent(token)}`,
  });
}

async function handleDownload(request, env) {
  if (!env.DOWNLOAD_SIGNING_SECRET) {
    return jsonResp({ error: "Download signing not configured." }, 503);
  }
  const url = new URL(request.url);
  const token = url.searchParams.get("token") || "";
  const nowSecs = typeof env.__nowSecs === "number" ? env.__nowSecs : Math.floor(Date.now() / 1000);
  const verified = await verifyDownloadToken(env.DOWNLOAD_SIGNING_SECRET, token, nowSecs);
  if (!verified.ok) {
    return jsonResp({ error: verified.error }, 403);
  }
  const { r2_key, filename, sha256 } = verified.claims;
  if (!env.RELEASES || typeof env.RELEASES.get !== "function") {
    return jsonResp({ error: "Releases R2 bucket binding not configured." }, 503);
  }
  const obj = await env.RELEASES.get(r2_key);
  if (!obj) {
    return jsonResp({ error: "Signed installer object not found in storage." }, 404);
  }
  const safeName = String(filename).replace(/[^A-Za-z0-9._-]/g, "_");
  return new Response(obj.body, {
    status: 200,
    headers: {
      "Content-Type": "application/octet-stream",
      "Content-Disposition": `attachment; filename="${safeName}"`,
      "X-Content-SHA256": sha256,
      "Cache-Control": "private, no-store",
    },
  });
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
