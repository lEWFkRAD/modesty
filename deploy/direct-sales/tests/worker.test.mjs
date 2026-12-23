import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import crypto from "node:crypto";

import worker, {
  signDownloadToken,
  verifyDownloadToken,
  verifyStripeWebhookSignature,
} from "../worker/src/index.mjs";

const SAMPLE_INSTALLER = new TextEncoder().encode("FAKE-SIGNED-MSIX-BINARY-PAYLOAD-MOD870");
const SAMPLE_SHA = crypto.createHash("sha256").update(SAMPLE_INSTALLER).digest("hex");
const SAMPLE_MANIFEST = {
  product: "modesty-desktop",
  platform: "windows-x64",
  version: "1.0.0.0",
  filename: "Modesty-1.0.0.0.msix",
  r2_key: "releases/windows-x64/Modesty-1.0.0.0.msix",
  size_bytes: SAMPLE_INSTALLER.length,
  sha256: SAMPLE_SHA,
  published_at: "2026-12-21T18:00:00Z",
};

function makeFakeR2(objects) {
  return {
    async get(key) {
      if (!(key in objects)) return null;
      const val = objects[key];
      if (typeof val === "string") {
        return { async text() { return val; }, body: val };
      }
      return { body: val };
    },
  };
}

function makeEnv(overrides = {}) {
  return {
    SITE_ORIGIN: "https://onyxisystems.com",
    STRIPE_SECRET_KEY: "sk_test_mock_key_000",
    STRIPE_WEBHOOK_SECRET: "whsec_mock_secret_000",
    DOWNLOAD_SIGNING_SECRET: "0123456789abcdef0123456789abcdef",
    RELEASES: makeFakeR2({
      "releases/manifest.json": JSON.stringify(SAMPLE_MANIFEST),
      [SAMPLE_MANIFEST.r2_key]: SAMPLE_INSTALLER,
    }),
    ASSETS: {
      async fetch(req) {
        return new Response(`ASSET:${new URL(req.url).pathname}`, { status: 200 });
      },
    },
    __nowSecs: 1_800_000_000,
    ...overrides,
  };
}

test("GET /api/modesty/release returns published manifest and SHA-256", async () => {
  const res = await worker.fetch(new Request("https://onyxisystems.com/api/modesty/release"), makeEnv());
  assert.equal(res.status, 200);
  const body = await res.json();
  assert.equal(body.available, true);
  assert.equal(body.price_usd, 15);
  assert.equal(body.sha256, SAMPLE_SHA);
  assert.equal(body.filename, "Modesty-1.0.0.0.msix");
});

test("POST /api/modesty/checkout fails closed with 503 when Stripe key is missing", async () => {
  const env = makeEnv({ STRIPE_SECRET_KEY: "" });
  const res = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/checkout", { method: "POST" }),
    env
  );
  assert.equal(res.status, 503);
});

test("POST /api/modesty/checkout creates a $15.00 USD Stripe Checkout Session", async () => {
  let capturedUrl = "";
  let capturedBody = "";
  const env = makeEnv({
    __fetch: async (url, init) => {
      capturedUrl = url;
      capturedBody = init.body;
      return new Response(
        JSON.stringify({ id: "cs_test_abc123", url: "https://checkout.stripe.com/c/pay/cs_test_abc123" }),
        { status: 200, headers: { "Content-Type": "application/json" } }
      );
    },
  });
  const res = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/checkout", { method: "POST" }),
    env
  );
  assert.equal(res.status, 200);
  const body = await res.json();
  assert.equal(body.checkout_url, "https://checkout.stripe.com/c/pay/cs_test_abc123");
  assert.equal(capturedUrl, "https://api.stripe.com/v1/checkout/sessions");
  const params = new URLSearchParams(capturedBody);
  assert.equal(params.get("mode"), "payment");
  assert.equal(params.get("line_items[0][price_data][unit_amount]"), "1500");
  assert.equal(params.get("line_items[0][price_data][currency]"), "usd");
});

test("POST /api/modesty/webhook verifies HMAC-SHA256 signature and rejects bad or replayed timestamps", async () => {
  const now = 1_800_000_000;
  const payload = JSON.stringify({ id: "evt_1", type: "checkout.session.completed" });
  const secret = "whsec_mock_secret_000";
  const goodSig = crypto.createHmac("sha256", secret).update(`${now}.${payload}`).digest("hex");

  const ok = await verifyStripeWebhookSignature(secret, `t=${now},v1=${goodSig}`, payload, now + 10);
  assert.equal(ok.ok, true);

  const bad = await verifyStripeWebhookSignature(secret, `t=${now},v1=${"0".repeat(64)}`, payload, now + 10);
  assert.equal(bad.ok, false);

  const replay = await verifyStripeWebhookSignature(secret, `t=${now - 400},v1=${goodSig}`, payload, now);
  assert.equal(replay.ok, false);

  const res = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/webhook", {
      method: "POST",
      headers: { "Stripe-Signature": `t=${now},v1=${goodSig}` },
      body: payload,
    }),
    makeEnv({ __nowSecs: now + 5 })
  );
  assert.equal(res.status, 200);
});

test("Paid order mints signed download token and streams R2 installer with X-Content-SHA256", async () => {
  const env = makeEnv({
    __fetch: async () =>
      new Response(
        JSON.stringify({
          id: "cs_test_paid999",
          payment_status: "paid",
          amount_total: 1500,
          metadata: { product: "modesty-desktop" },
        }),
        { status: 200 }
      ),
  });

  // Paid order -> 200 + download_url
  const orderRes = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/order?session_id=cs_test_paid999"),
    env
  );
  assert.equal(orderRes.status, 200);
  const order = await orderRes.json();
  assert.equal(order.paid, true);
  assert.equal(order.sha256, SAMPLE_SHA);
  assert.ok(order.download_url.startsWith("/api/modesty/download?token="));

  // Download with minted token -> 200 + binary + SHA header
  const dlRes = await worker.fetch(
    new Request(`https://onyxisystems.com${order.download_url}`),
    env
  );
  assert.equal(dlRes.status, 200);
  assert.equal(dlRes.headers.get("X-Content-SHA256"), SAMPLE_SHA);
  assert.match(dlRes.headers.get("Content-Disposition") || "", /Modesty-1\.0\.0\.0\.msix/);
  const dlBytes = new Uint8Array(await dlRes.arrayBuffer());
  assert.deepEqual(dlBytes, SAMPLE_INSTALLER);

  // Tampered token -> 403
  const tamperedRes = await worker.fetch(
    new Request(`https://onyxisystems.com${order.download_url}tamper`),
    env
  );
  assert.equal(tamperedRes.status, 403);

  // Expired token -> 403
  const expiredRes = await worker.fetch(
    new Request(`https://onyxisystems.com${order.download_url}`),
    makeEnv({ __nowSecs: 1_800_000_000 + 3600 })
  );
  assert.equal(expiredRes.status, 403);
});

test("Unpaid Stripe session is rejected with HTTP 402", async () => {
  const env = makeEnv({
    __fetch: async () =>
      new Response(
        JSON.stringify({
          id: "cs_test_unpaid1",
          payment_status: "unpaid",
          amount_total: 1500,
          metadata: { product: "modesty-desktop" },
        }),
        { status: 200 }
      ),
  });
  const res = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/order?session_id=cs_test_unpaid1"),
    env
  );
  assert.equal(res.status, 402);
});

test("Non-API routes pass through cleanly to ASSETS binding", async () => {
  const res = await worker.fetch(new Request("https://onyxisystems.com/modesty/download/"), makeEnv());
  assert.equal(res.status, 200);
  assert.equal(await res.text(), "ASSET:/modesty/download/");
});

test("Download page HTML satisfies Jeff's copy rules and inline JS syntax", () => {
  const htmlPath = path.resolve(
    path.dirname(new URL(import.meta.url).pathname),
    "../site/modesty/download/index.html"
  );
  const html = fs.readFileSync(htmlPath, "utf8");
  assert.equal(html.includes("\u2014"), false, "HTML must not contain em dashes");
  assert.equal(/\bwe\b|\bour\b/i.test(html.replace(/<script[\s\S]*?<\/script>/g, "")), false, "HTML copy must stay third-person");
  const scripts = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
  assert.ok(scripts.length >= 1);
  for (const s of scripts) {
    new vm.Script(s);
  }
});
