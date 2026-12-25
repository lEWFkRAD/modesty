import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import crypto from "node:crypto";

import worker, {
  signDownloadToken,
  verifyStripeWebhookSignature,
} from "../worker/src/index.mjs";

const WIN_INSTALLER = new TextEncoder().encode("FAKE-SIGNED-MSIX-BINARY-PAYLOAD-MOD870");
const WIN_SHA = crypto.createHash("sha256").update(WIN_INSTALLER).digest("hex");
const LINUX_INSTALLER = new TextEncoder().encode("FAKE-LINUX-TARBALL-PAYLOAD-MOD870");
const LINUX_SHA = crypto.createHash("sha256").update(LINUX_INSTALLER).digest("hex");
const MAC_INSTALLER = new TextEncoder().encode("FAKE-MACOS-DMG-PAYLOAD-MOD870");
const MAC_SHA = crypto.createHash("sha256").update(MAC_INSTALLER).digest("hex");

const SAMPLE_MANIFEST = {
  product: "modesty-desktop",
  tier: "free",
  price_usd: 0,
  pro_price_usd_monthly: 5,
  version: "1.0.0",
  published_at: "2026-12-23T18:00:00Z",
  platform: "windows-x64",
  filename: "Modesty-1.0.0.0.msix",
  r2_key: "releases/windows-x64/Modesty-1.0.0.0.msix",
  size_bytes: WIN_INSTALLER.length,
  sha256: WIN_SHA,
  artifacts: {
    "windows-x64": {
      platform: "windows-x64",
      label: "Windows (MSIX Installer)",
      os: "windows",
      arch: "x64",
      format: "msix",
      version: "1.0.0",
      filename: "Modesty-1.0.0.0.msix",
      r2_key: "releases/windows-x64/Modesty-1.0.0.0.msix",
      size_bytes: WIN_INSTALLER.length,
      sha256: WIN_SHA,
      verify_cmd: "Get-FileHash .\\Modesty-1.0.0.0.msix -Algorithm SHA256",
      published_at: "2026-12-23T18:00:00Z",
    },
    "macos-arm64": {
      platform: "macos-arm64",
      label: "macOS (Apple Silicon DMG)",
      os: "macos",
      arch: "arm64",
      format: "dmg",
      version: "1.0.0",
      filename: "Modesty-1.0.0-macos-arm64.dmg",
      r2_key: "releases/macos-arm64/Modesty-1.0.0-macos-arm64.dmg",
      size_bytes: MAC_INSTALLER.length,
      sha256: MAC_SHA,
      verify_cmd: "shasum -a 256 ./Modesty-1.0.0-macos-arm64.dmg",
      published_at: "2026-12-23T18:00:00Z",
    },
    "linux-x86_64": {
      platform: "linux-x86_64",
      label: "Linux x86_64 (Portable tar.gz)",
      os: "linux",
      arch: "x86_64",
      format: "tar.gz",
      version: "1.0.0",
      filename: "Modesty-1.0.0-linux-x86_64.tar.gz",
      r2_key: "releases/linux-x86_64/Modesty-1.0.0-linux-x86_64.tar.gz",
      size_bytes: LINUX_INSTALLER.length,
      sha256: LINUX_SHA,
      verify_cmd: "sha256sum ./Modesty-1.0.0-linux-x86_64.tar.gz",
      published_at: "2026-12-23T18:00:00Z",
    },
  },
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
      "releases/windows-x64/Modesty-1.0.0.0.msix": WIN_INSTALLER,
      "releases/macos-arm64/Modesty-1.0.0-macos-arm64.dmg": MAC_INSTALLER,
      "releases/linux-x86_64/Modesty-1.0.0-linux-x86_64.tar.gz": LINUX_INSTALLER,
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

test("GET /api/modesty/release returns Free ($0) multi-OS manifest and SHA-256 without leaking r2_key", async () => {
  const res = await worker.fetch(new Request("https://onyxisystems.com/api/modesty/release"), makeEnv());
  assert.equal(res.status, 200);
  const body = await res.json();
  assert.equal(body.available, true);
  assert.equal(body.tier, "free");
  assert.equal(body.price_usd, 0);
  assert.equal(body.pro_price_usd_monthly, 5);
  assert.equal(body.sha256, WIN_SHA);
  assert.equal(body.artifacts["linux-x86_64"].sha256, LINUX_SHA);
  assert.equal(body.artifacts["linux-x86_64"].download_url, "/api/modesty/download?platform=linux-x86_64");
  assert.equal("r2_key" in body.artifacts["linux-x86_64"], false);
});

test("GET /api/modesty/download streams Free installers directly by platform with X-Content-SHA256", async () => {
  const env = makeEnv();

  const winRes = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/download?platform=windows-x64"),
    env
  );
  assert.equal(winRes.status, 200);
  assert.equal(winRes.headers.get("X-Content-SHA256"), WIN_SHA);
  assert.match(winRes.headers.get("Content-Disposition") || "", /Modesty-1\.0\.0\.0\.msix/);
  assert.deepEqual(new Uint8Array(await winRes.arrayBuffer()), WIN_INSTALLER);

  const linRes = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/download?platform=linux-x86_64"),
    env
  );
  assert.equal(linRes.status, 200);
  assert.equal(linRes.headers.get("X-Content-SHA256"), LINUX_SHA);
  assert.deepEqual(new Uint8Array(await linRes.arrayBuffer()), LINUX_INSTALLER);

  const missingPlat = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/download?platform=solaris-sparc"),
    env
  );
  assert.equal(missingPlat.status, 404);

  const badPlat = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/download?platform=../etc/passwd"),
    env
  );
  assert.equal(badPlat.status, 400);
});

test("Legacy signed-token download path still validates HMAC signature and expiry", async () => {
  const env = makeEnv();
  const token = await signDownloadToken(env.DOWNLOAD_SIGNING_SECRET, {
    r2_key: "releases/macos-arm64/Modesty-1.0.0-macos-arm64.dmg",
    filename: "Modesty-1.0.0-macos-arm64.dmg",
    sha256: MAC_SHA,
    exp: 1_800_000_900,
  });

  const okRes = await worker.fetch(
    new Request(`https://onyxisystems.com/api/modesty/download?token=${encodeURIComponent(token)}`),
    env
  );
  assert.equal(okRes.status, 200);
  assert.equal(okRes.headers.get("X-Content-SHA256"), MAC_SHA);

  const tamperedRes = await worker.fetch(
    new Request(`https://onyxisystems.com/api/modesty/download?token=${encodeURIComponent(token)}x`),
    env
  );
  assert.equal(tamperedRes.status, 403);

  const expiredRes = await worker.fetch(
    new Request(`https://onyxisystems.com/api/modesty/download?token=${encodeURIComponent(token)}`),
    makeEnv({ __nowSecs: 1_800_005_000 })
  );
  assert.equal(expiredRes.status, 403);
});

test("POST /api/modesty/checkout fails closed with 503 when Stripe key is missing", async () => {
  const env = makeEnv({ STRIPE_SECRET_KEY: "" });
  const res = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/checkout", { method: "POST" }),
    env
  );
  assert.equal(res.status, 503);
});

test("POST /api/modesty/checkout creates an optional $5/month Modesty Pro Stripe subscription", async () => {
  let capturedUrl = "";
  let capturedBody = "";
  const env = makeEnv({
    __fetch: async (url, init) => {
      capturedUrl = url;
      capturedBody = init.body;
      return new Response(
        JSON.stringify({ id: "cs_test_pro123", url: "https://checkout.stripe.com/c/pay/cs_test_pro123" }),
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
  assert.equal(body.checkout_url, "https://checkout.stripe.com/c/pay/cs_test_pro123");
  assert.equal(capturedUrl, "https://api.stripe.com/v1/checkout/sessions");
  const params = new URLSearchParams(capturedBody);
  assert.equal(params.get("mode"), "subscription");
  assert.equal(params.get("line_items[0][price_data][unit_amount]"), "500");
  assert.equal(params.get("line_items[0][price_data][recurring][interval]"), "month");
  assert.equal(params.get("metadata[product]"), "modesty-pro");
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

test("GET /api/modesty/order verifies paid Modesty Pro subscription and rejects unpaid sessions", async () => {
  const paidEnv = makeEnv({
    __fetch: async () =>
      new Response(
        JSON.stringify({
          id: "cs_test_pro999",
          payment_status: "paid",
          amount_total: 500,
          subscription: "sub_123",
          metadata: { product: "modesty-pro" },
        }),
        { status: 200 }
      ),
  });

  const okRes = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/order?session_id=cs_test_pro999"),
    paidEnv
  );
  assert.equal(okRes.status, 200);
  const body = await okRes.json();
  assert.equal(body.active, true);
  assert.equal(body.tier, "pro");
  assert.equal(body.price_usd_monthly, 5);

  const unpaidEnv = makeEnv({
    __fetch: async () =>
      new Response(
        JSON.stringify({
          id: "cs_test_unpaid1",
          payment_status: "unpaid",
          amount_total: 500,
          metadata: { product: "modesty-pro" },
        }),
        { status: 200 }
      ),
  });
  const badRes = await worker.fetch(
    new Request("https://onyxisystems.com/api/modesty/order?session_id=cs_test_unpaid1"),
    unpaidEnv
  );
  assert.equal(badRes.status, 402);
});

test("Non-API routes pass through cleanly to ASSETS binding", async () => {
  const res = await worker.fetch(new Request("https://onyxisystems.com/modesty/download/"), makeEnv());
  assert.equal(res.status, 200);
  assert.equal(await res.text(), "ASSET:/modesty/download/");
});

test("Download page HTML reflects Free desktop + optional $5/mo Pro and satisfies copy & JS rules", () => {
  const htmlPath = path.resolve(
    path.dirname(new URL(import.meta.url).pathname),
    "../site/modesty/download/index.html"
  );
  const html = fs.readFileSync(htmlPath, "utf8");
  assert.equal(html.includes("\u2014"), false, "HTML must not contain em dashes");
  assert.equal(/\bwe\b|\bour\b/i.test(html.replace(/<script[\s\S]*?<\/script>/g, "")), false, "HTML copy must stay third-person");
  assert.equal(html.includes("$15"), false, "HTML must not contain superseded $15 pricing");
  assert.equal(html.includes("$5/month"), true, "HTML should document optional $5/month Modesty Pro");
  const scripts = [...html.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
  assert.ok(scripts.length >= 1);
  for (const s of scripts) {
    new vm.Script(s);
  }
});


test("Guide route passes through cleanly to ASSETS binding", async () => {
  const res = await worker.fetch(new Request("https://onyxisystems.com/modesty/guide/"), makeEnv());
  assert.equal(res.status, 200);
  assert.equal(await res.text(), "ASSET:/modesty/guide/");
});

test("Guide page HTML satisfies Jeff's copy rules, covers TIR/RSI/tutorials, and validates inline JS", () => {
  const baseDir = path.resolve(path.dirname(new URL(import.meta.url).pathname), "../site/modesty");
  const dlHtml = fs.readFileSync(path.join(baseDir, "download/index.html"), "utf8");
  const guideHtml = fs.readFileSync(path.join(baseDir, "guide/index.html"), "utf8");

  assert.match(dlHtml, /href="\/modesty\/guide\/"/, "Download page must link to /modesty/guide/");
  assert.equal(guideHtml.includes("\u2014"), false, "Guide HTML must not contain em dashes");
  assert.equal(
    /\bwe\b|\bour\b/i.test(guideHtml.replace(/<script[\s\S]*?<\/script>/g, "")),
    false,
    "Guide HTML copy must stay third-person"
  );
  assert.equal(/\bbonsai\b/i.test(guideHtml), false, "Guide HTML must not reference retired Bonsai");
  assert.match(guideHtml, /Tool-Integrated Reasoning \(TIR\)/);
  assert.match(guideHtml, /Recursive Self-Improvement \(RSI\)/);
  assert.match(guideHtml, /id="first-timers"/);
  assert.match(guideHtml, /id="local-vs-cloud"/);
  assert.match(guideHtml, /href="\/modesty\/download\/"/);

  const scripts = [...guideHtml.matchAll(/<script[^>]*>([\s\S]*?)<\/script>/g)].map((m) => m[1]);
  assert.ok(scripts.length >= 1);
  for (const s of scripts) {
    new vm.Script(s);
  }
});
