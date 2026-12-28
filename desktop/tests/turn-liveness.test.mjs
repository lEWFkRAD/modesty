import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const require = createRequire(import.meta.url);

const livenessPath = path.join(DESKTOP, 'renderer/modules/turn-liveness.js');
const ssePath = path.join(DESKTOP, 'renderer/modules/sse-transport.js');

const TurnLiveness = require(livenessPath);
const SseTransport = require(ssePath);

function makeFakeReader(chunks) {
  const enc = new TextEncoder();
  let idx = 0;
  return {
    async read() {
      if (idx < chunks.length) {
        const value = typeof chunks[idx] === 'string' ? enc.encode(chunks[idx]) : chunks[idx];
        idx += 1;
        return { done: false, value };
      }
      return { done: true, value: undefined };
    },
    async cancel() {},
  };
}

test('turn-liveness.js and sse-transport.js load in browser <script> vm context and contain zero em dashes', () => {
  const livenessSrc = fs.readFileSync(livenessPath, 'utf8');
  const sseSrc = fs.readFileSync(ssePath, 'utf8');

  assert.equal(livenessSrc.includes('\u2014'), false, 'turn-liveness.js must contain zero em dashes');
  assert.equal(sseSrc.includes('\u2014'), false, 'sse-transport.js must contain zero em dashes');

  const sandbox = {
    window: {},
    TextDecoder,
    Headers,
    ReadableStream,
    setTimeout,
    clearTimeout,
    requestAnimationFrame: (fn) => fn(),
  };
  sandbox.globalThis = sandbox;
  vm.runInNewContext(livenessSrc, sandbox);
  vm.runInNewContext(sseSrc, sandbox);

  assert.ok(sandbox.ModestyTurnLiveness, 'globalThis.ModestyTurnLiveness must be exposed');
  assert.ok(sandbox.window.StudioModules?.TurnLiveness, 'window.StudioModules.TurnLiveness must be exposed');
  assert.equal(sandbox.ModestyTurnLiveness.QUIET_THRESHOLD_MS, 12000);
  assert.equal(sandbox.ModestyTurnLiveness.STALLED_THRESHOLD_MS, 45000);
  assert.equal(sandbox.ModestyTurnLiveness.RENDER_TICK_MS, 250);

  assert.ok(sandbox.ModestySseTransport, 'globalThis.ModestySseTransport must be exposed');
  assert.ok(sandbox.window.StudioModules?.SseTransport, 'window.StudioModules.SseTransport must be exposed');
  assert.equal(typeof sandbox.readSseEvents, 'function');
  assert.equal(typeof sandbox.createSseActivityTracker, 'function');
  assert.equal(typeof sandbox.isSseKeepaliveFrame, 'function');
  assert.equal(typeof sandbox.parseSseDataPayload, 'function');
});

test('Phase transitions cover full multi-tool turn lifecycle', () => {
  let now = 10000;
  const liveness = TurnLiveness.createTurnLiveness({ nowFn: () => now });

  let view = liveness.getView();
  assert.equal(view.phase, 'connecting');
  assert.equal(view.pillText, 'Connecting');
  assert.equal(view.ledTone, 'accent');
  assert.equal(view.isTerminal, false);

  now += 200;
  view = liveness.onEvent({ event: 'reasoning_delta', text: 'Inspecting workspace\nChecking app.js next' });
  assert.equal(view.phase, 'thinking');
  assert.equal(view.pillText, 'Thinking');
  assert.equal(view.reasoningWhisper, 'Checking app.js next');

  now += 300;
  view = liveness.onEvent({ event: 'tool_call_progress', tool: 'read_file', bytes: 2048 });
  assert.equal(view.phase, 'drafting_tool');
  assert.equal(view.pillText, 'Preparing tool');
  assert.equal(view.toolName, 'read_file');
  assert.equal(view.toolBytes, 2048);

  now += 150;
  view = liveness.onEvent({
    event: 'tool_call_heartbeat',
    call_id: 'call_1',
    tool: 'read_file',
    detail: 'desktop/renderer/app.js',
    elapsed_ms: 450,
    output_tail: 'reading lines 1..100',
  });
  assert.equal(view.phase, 'running_tool');
  assert.equal(view.pillText, 'Running tool');
  assert.equal(view.toolCallId, 'call_1');

  now += 300;
  view = liveness.onEvent({ event: 'tool_executed', tool: 'read_file' });
  assert.equal(view.phase, 'thinking');
  assert.equal(view.toolExecCount, 1);

  now += 100;
  view = liveness.onEvent({ event: 'tir_hop', latency_ms: 120 });
  assert.equal(view.phase, 'thinking');
  assert.equal(view.hopCount, 1);
  assert.equal(view.hopMs, 120);

  now += 250;
  view = liveness.onEvent({ event: 'content_delta', text: 'Here is what I found so far. ' });
  assert.equal(view.phase, 'writing');
  assert.equal(view.pillText, 'Writing');

  // Multi-tool round after content_delta must re-enter drafting_tool / running_tool
  now += 200;
  view = liveness.onEvent({ event: 'tool_call_progress', tool: 'sandbox_test', bytes: 512 });
  assert.equal(view.phase, 'drafting_tool');
  assert.equal(view.toolName, 'sandbox_test');

  now += 200;
  view = liveness.onEvent({
    event: 'tool_call_heartbeat',
    call_id: 'call_2',
    tool: 'sandbox_test',
    detail: 'cargo test',
    elapsed_ms: 1100,
    output_tail: 'running 14 tests',
  });
  assert.equal(view.phase, 'running_tool');
  assert.equal(view.toolCallId, 'call_2');

  now += 1100;
  view = liveness.onEvent({ event: 'tir_hop', latency_ms: 85 });
  assert.equal(view.phase, 'thinking');
  assert.equal(view.hopCount, 2);
  assert.equal(view.hopMs, 205);

  now += 100;
  view = liveness.onEvent({ event: 'content_delta', text: 'All tests passed.' });
  assert.equal(view.phase, 'writing');

  now += 150;
  const trace = { steps: 2, tok_per_sec: 48.2 };
  view = liveness.onEvent({ event: 'done', trace });
  assert.equal(view.phase, 'done');
  assert.equal(view.isTerminal, true);
  assert.equal(view.pillText, 'Ready');
  assert.equal(view.ledTone, 'green');
  assert.deepEqual(view.trace, trace);
});

test('tool_call_heartbeat sanitizes ANSI/control output_tail and resists timer tick clobbering', () => {
  let now = 50000;
  const liveness = TurnLiveness.createTurnLiveness({ nowFn: () => now });

  const noisyTail =
    '\x1b[31mERROR\x1b[0m\t\x1b]0;build-window\x07line1\r\nline2\x00\x1f\x7f\x9b32mok\x1b[0m   ' +
    'x'.repeat(160);
  let view = liveness.onEvent({
    event: 'tool_call_heartbeat',
    call_id: 'hb_1',
    tool: 'sandbox_shell\x1b[1m',
    detail: 'npm\nrun\tbuild',
    elapsed_ms: 4200,
    output_tail: noisyTail,
  });

  assert.equal(view.phase, 'running_tool');
  assert.equal(view.toolName, 'sandbox_shell');
  assert.equal(view.toolDetail, 'npm run build');
  assert.equal(view.toolElapsedMs, 4200);
  assert.equal(view.toolTail.length, 140);
  assert.ok(view.toolTail.startsWith('ERROR line1 line2ok '));
  assert.equal(/[\x00-\x1f\x7f-\x9f]/.test(view.toolTail), false);

  // Advance timer ticks under quiet threshold without clobbering heartbeat fields
  for (let i = 0; i < 10; i++) {
    now += TurnLiveness.RENDER_TICK_MS;
    view = liveness.tick(now);
    assert.equal(view.phase, 'running_tool');
    assert.equal(view.toolName, 'sandbox_shell');
    assert.equal(view.toolDetail, 'npm run build');
    assert.equal(view.toolElapsedMs, 4200);
    assert.equal(view.toolTail.length, 140);
  }
});

test('SSE keepalive frames separate transport liveness from semantic silence and recover cleanly', async () => {
  // 1. Direct frame classification tests
  assert.equal(SseTransport.isSseKeepaliveFrame(': keepalive'), true);
  assert.equal(SseTransport.isSseKeepaliveFrame(':keepalive'), true);
  assert.equal(
    SseTransport.isSseKeepaliveFrame('event: stream\ndata: : keepalive\ndata: \ndata: '),
    true
  );
  assert.equal(SseTransport.isSseKeepaliveFrame(''), false);
  assert.equal(
    SseTransport.isSseKeepaliveFrame('event: stream\ndata: {"event":"thinking"}'),
    false
  );

  // 2. readSseEvents separation with tracker and onKeepalive
  let now = 1000;
  const tracker = SseTransport.createSseActivityTracker(() => now);
  const events = [];
  let keepalives = 0;
  const reader = makeFakeReader([
    ': keepalive\n\n',
    'event: stream\ndata: : keepalive\ndata: \ndata: \n\n',
    'event: stream\ndata: {"event":"reasoning_delta","text":"Step 1"}\n\n',
  ]);

  now = 5000;
  await SseTransport.readSseEvents(
    reader,
    (ev) => events.push(ev),
    {
      tracker,
      onKeepalive: () => {
        keepalives += 1;
      },
    }
  );
  assert.equal(keepalives, 2);
  assert.equal(events.length, 1);
  assert.equal(events[0].event, 'reasoning_delta');
  assert.equal(tracker.lastKeepaliveAt, 5000);
  assert.equal(tracker.lastSemanticEventAt, 5000);

  // Backwards-compatible 2-arg call still works
  const events2 = [];
  await SseTransport.readSseEvents(
    makeFakeReader([': keepalive\n\n', 'data: {"event":"done"}\n\n']),
    (ev) => events2.push(ev)
  );
  assert.equal(events2.length, 1);
  assert.equal(events2[0].event, 'done');

  // 3. Tracker does not reset lastSemanticEventAt on keepalive
  let t = 2000;
  const tr = SseTransport.createSseActivityTracker(() => t);
  assert.equal(tr.lastSemanticEventAt, 2000);
  assert.equal(tr.lastKeepaliveAt, null);
  t = 17000;
  tr.markKeepalive();
  const snap = tr.snapshot();
  assert.equal(snap.lastSemanticEventAt, 2000);
  assert.equal(snap.lastKeepaliveAt, 17000);
  assert.equal(snap.semanticSilenceMs, 15000);
  assert.equal(snap.keepaliveAgeMs, 0);

  // 4. TurnLiveness quiet >= 12s, stalled >= 45s despite keepalives, and recovery
  const recoverableEvents = [
    { event: 'kv_rollback' },
    { event: 'kv_fold' },
    { event: 'file_attached', name: 'out.txt' },
    { event: 'todo_updated', items: [] },
    { event: 'reasoning_delta', text: 'Back online' },
  ];

  for (const recoveryEv of recoverableEvents) {
    let clk = 100000;
    const tl = TurnLiveness.createTurnLiveness({ nowFn: () => clk });
    tl.onEvent({ event: 'reasoning_delta', text: 'Analyzing' }, clk);

    clk += 10000;
    tl.onKeepalive(clk);
    let v = tl.tick(clk);
    assert.equal(v.phase, 'thinking');
    assert.equal(v.connectedToGateway, true);
    assert.equal(v.silenceMs, 10000);

    clk += 2000; // 12000ms since semantic event
    tl.onKeepalive(clk);
    v = tl.tick(clk);
    assert.equal(v.phase, 'quiet');
    assert.equal(v.pillText, 'Quiet (12s)');
    assert.equal(v.ledTone, 'amber');
    assert.equal(v.connectedToGateway, true);

    clk += 33000; // 45000ms since semantic event
    tl.onKeepalive(clk);
    v = tl.tick(clk);
    assert.equal(v.phase, 'stalled');
    assert.equal(v.pillText, 'Stalled (45s)');
    assert.equal(v.ledTone, 'red');
    assert.equal(v.connectedToGateway, true);

    clk += 500;
    v = tl.onEvent(recoveryEv, clk);
    assert.equal(v.phase, 'thinking');
    assert.equal(v.silenceMs, 0);
    assert.equal(v.ledTone, 'accent');
  }
});

test('waiting_user exempts turn from quiet/stalled and exits cleanly; subagents track active count', () => {
  let now = 200000;
  const tl = TurnLiveness.createTurnLiveness({ nowFn: () => now });

  // Approval wait
  let v = tl.onEvent({
    event: 'tool_call_pending',
    approval: { request: { kind: 'terminal' } },
  });
  assert.equal(v.phase, 'waiting_user');
  assert.equal(v.waitKind, 'approval');
  assert.equal(v.pillText, 'Needs approval');
  assert.equal(v.ledTone, 'amber');

  now += 60000;
  v = tl.tick(now);
  assert.equal(v.phase, 'waiting_user', 'waiting_user must stay exempt from quiet/stalled');

  v = tl.onUserResponded(now);
  assert.equal(v.phase, 'thinking');
  assert.equal(v.waitKind, null);
  assert.equal(v.silenceMs, 0);

  // Ask-user wait exiting via post-answer semantic event
  now += 1000;
  v = tl.onEvent({ event: 'ask_user', id: 'ask_1', question: 'Proceed?' });
  assert.equal(v.phase, 'waiting_user');
  assert.equal(v.waitKind, 'answer');
  assert.equal(v.pillText, 'Needs answer');

  now += 50000;
  v = tl.tick(now);
  assert.equal(v.phase, 'waiting_user');

  now += 500;
  v = tl.onEvent({ event: 'reasoning_delta', text: 'Continuing with user choice' });
  assert.equal(v.phase, 'thinking');
  assert.equal(v.waitKind, null);

  // Subagent active count handling
  now += 200;
  v = tl.onEvent({ event: 'subagent_start', role: 'Codebase Researcher' });
  assert.equal(v.phase, 'running_tool');
  assert.equal(v.activeSubagents, 1);
  assert.equal(v.toolTail, 'Codebase Researcher');

  now += 100;
  v = tl.onEvent({ event: 'subagent_start', role: 'Test Runner' });
  assert.equal(v.activeSubagents, 2);

  now += 300;
  v = tl.onEvent({ event: 'subagent_progress', activity: 'Running cargo check' });
  assert.equal(v.phase, 'running_tool');
  assert.equal(v.toolTail, 'Running cargo check');

  now += 500;
  v = tl.onEvent({ event: 'subagent_done' });
  assert.equal(v.activeSubagents, 1);
  assert.equal(v.phase, 'running_tool', 'must remain running_tool while second subagent is active');

  now += 500;
  v = tl.onEvent({ event: 'subagent_done' });
  assert.equal(v.activeSubagents, 0);
  assert.equal(v.phase, 'thinking', 'must return to thinking when last subagent completes');
});

test('Terminal stopped paths (abort, error event, onError, onEofWithoutDone) settle cleanly to Ready', () => {
  let now = 300000;

  // 1. onAbort
  const tAbort = TurnLiveness.createTurnLiveness({ nowFn: () => now });
  tAbort.onEvent({ event: 'reasoning_delta', text: 'Working' });
  let v = tAbort.onAbort(now + 500);
  assert.equal(v.phase, 'stopped');
  assert.equal(v.stopReason, 'abort');
  assert.equal(v.isTerminal, true);
  assert.equal(v.pillText, 'Ready');
  assert.equal(v.ledTone, 'muted');
  assert.equal(tAbort.tick(now + 60000).phase, 'stopped');

  // 2. error SSE event
  const tErrEv = TurnLiveness.createTurnLiveness({ nowFn: () => now });
  v = tErrEv.onEvent({ event: 'error', message: '\x1b[31mUpstream timeout\x1b[0m\nretry' });
  assert.equal(v.phase, 'stopped');
  assert.equal(v.stopReason, 'error');
  assert.equal(v.stopDetail, 'Upstream timeout retry');
  assert.equal(v.isTerminal, true);
  assert.equal(v.pillText, 'Ready');

  // 3. onError
  const tOnErr = TurnLiveness.createTurnLiveness({ nowFn: () => now });
  v = tOnErr.onError('HTTP 502 Bad Gateway');
  assert.equal(v.phase, 'stopped');
  assert.equal(v.stopReason, 'error');
  assert.equal(v.stopDetail, 'HTTP 502 Bad Gateway');
  assert.equal(v.pillText, 'Ready');

  // 4. onEofWithoutDone
  const tEof = TurnLiveness.createTurnLiveness({ nowFn: () => now });
  tEof.onEvent({ event: 'content_delta', text: 'Partial' });
  v = tEof.onEofWithoutDone(now + 1000);
  assert.equal(v.phase, 'stopped');
  assert.equal(v.stopReason, 'eof');
  assert.equal(v.isTerminal, true);
  assert.equal(v.pillText, 'Ready');
  assert.equal(v.ledTone, 'muted');
});

test('a turn that ended here is not shown as running while the gateway winds it down', () => {
  let now = 0;
  const turns = TurnLiveness.createEndedTurns({ graceMs: 10000, nowFn: () => now });
  const running = (...ids) => [...turns.stillRunning(ids)];
  assert.deepEqual(running('main', 'side'), ['main', 'side'], 'work started elsewhere is shown');

  turns.ended('main');
  assert.deepEqual(running('main', 'side'), ['side']);
  now = 3000;
  assert.deepEqual(running('main'), [], 'also in the next poll');
  assert.deepEqual(running(), []);
  assert.deepEqual(running('main'), ['main'], 'the gateway agreed, so this is new work');

  turns.ended('main');
  now += 10001;
  assert.deepEqual(running('main'), ['main'], 'it did not stop after all');

  turns.ended('main');
  turns.started('main');
  assert.deepEqual(running('main'), ['main'], 'the next turn of the same chat');
  turns.ended(null);
  assert.deepEqual(running('side'), ['side']);
});
