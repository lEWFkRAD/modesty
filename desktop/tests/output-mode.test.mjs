import test from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import vm from 'node:vm';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DESKTOP = path.resolve(__dirname, '..');
const REPO = path.resolve(DESKTOP, '..');
const MODULE_PATH = path.join(DESKTOP, 'renderer/modules/output-mode.js');
const require = createRequire(import.meta.url);

function loadInMockBrowser(initialStorage = {}) {
  const store = new Map(Object.entries(initialStorage));
  const emitted = [];
  const doc = {
    body: { dataset: {} },
    documentElement: { dataset: {} },
  };
  const win = {};
  const ctx = {
    window: win,
    document: doc,
    localStorage: {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => { store.set(k, String(v)); },
    },
    studioEmit: (event, payload) => { emitted.push({ event, payload }); },
    globalThis: null,
  };
  ctx.globalThis = ctx;
  const src = fs.readFileSync(MODULE_PATH, 'utf8');
  vm.runInNewContext(src, ctx, { filename: 'output-mode.js' });
  return {
    api: ctx.ModestyOutputMode,
    win,
    doc,
    store,
    emitted,
  };
}

function readAllBuiltinToolNames() {
  const rs = fs.readFileSync(path.join(REPO, 'crates/modesty-llm/src/builtin_tools.rs'), 'utf8');
  const names = [];
  const re = /^\s*[A-Z][A-Za-z0-9]*\s*=>\s*"([^"]+)"\s*\{/gm;
  let m;
  while ((m = re.exec(rs)) !== null) {
    names.push(m[1]);
  }
  return names;
}

test('output-mode.js loads cleanly in Node via require and in vm browser context', () => {
  const mod = require(MODULE_PATH);
  assert.deepEqual([...mod.OUTPUT_MODES], ['plain', 'standard', 'technical']);
  assert.equal(mod.getOutputMode(), 'standard');
  assert.equal(mod.getPlainReplyStyle(), true);
  assert.equal(mod.getBackendOutputMode(), 'standard');

  // Bare Node fallback still supports setOutputMode/getOutputMode without document or localStorage
  assert.equal(mod.setOutputMode('plain'), 'plain');
  assert.equal(mod.getOutputMode(), 'plain');
  assert.equal(mod.getBackendOutputMode(), 'plain');
  assert.equal(mod.setPlainReplyStyle(false), false);
  assert.equal(mod.getBackendOutputMode(), 'standard');
  // Reset back to defaults
  mod.setPlainReplyStyle(true);
  mod.setOutputMode('standard');

  const env = loadInMockBrowser();
  assert.equal(env.win.StudioModules.OutputMode, env.api);
  assert.equal(env.doc.body.dataset.outputMode, 'standard');
  assert.equal(env.doc.documentElement.dataset.outputMode, 'standard');
});

test('persistence under modesty_output_mode and modesty_plain_reply_style plus getBackendOutputMode()', () => {
  const env = loadInMockBrowser({
    modesty_output_mode: 'plain',
    modesty_plain_reply_style: '0',
  });
  const { api, doc, store, emitted } = env;

  assert.equal(api.getOutputMode(), 'plain');
  assert.equal(api.getPlainReplyStyle(), false);
  assert.equal(api.getBackendOutputMode(), 'standard');
  assert.equal(doc.body.dataset.outputMode, 'plain');

  assert.equal(api.setPlainReplyStyle(true), true);
  assert.equal(store.get('modesty_plain_reply_style'), '1');
  assert.equal(api.getBackendOutputMode(), 'plain');
  assert.deepEqual(JSON.parse(JSON.stringify(emitted.at(-1))), {
    event: 'outputMode:changed',
    payload: { mode: 'plain', plainReplyStyle: true },
  });

  assert.equal(api.setOutputMode('technical'), 'technical');
  assert.equal(store.get('modesty_output_mode'), 'technical');
  assert.equal(doc.body.dataset.outputMode, 'technical');
  assert.equal(doc.documentElement.dataset.outputMode, 'technical');
  assert.equal(api.getBackendOutputMode(), 'technical');

  // Unknown values normalize safely to standard
  assert.equal(api.setOutputMode('invalid-mode'), 'standard');
  assert.equal(store.get('modesty_output_mode'), 'standard');
  assert.equal(api.getOutputMode(), 'standard');
});

test('extractBasename handles paths, quotes, trailing slashes, clipping, flags, and shell commands', () => {
  const { api } = loadInMockBrowser();

  assert.equal(api.extractBasename('/home/someuser/modesty/desktop/renderer/app.js'), 'app.js');
  assert.equal(api.extractBasename('"C:\\Users\\jeff\\notes.txt"'), 'notes.txt');
  assert.equal(api.extractBasename("'src/foo/bar/'"), 'bar');
  assert.equal(api.extractBasename('app.js'), 'app.js');
  assert.equal(api.extractBasename({ path: 'crates/modesty-core/src/config.rs' }), 'config.rs');

  const longFile = 'a_very_long_filename_that_definitely_exceeds_thirty_six_characters.rs';
  const clipped = api.extractBasename('/tmp/' + longFile);
  assert.equal(clipped.length, 36);
  assert.equal(clipped, longFile.slice(0, 36));

  // Flags and shell argument lines must be ignored
  assert.equal(api.extractBasename('-la'), '');
  assert.equal(api.extractBasename('--verbose'), '');
  assert.equal(api.extractBasename('cargo test --offline'), '');
  assert.equal(api.extractBasename('grep -rn foo src/app.js'), '');
  assert.equal(api.extractBasename('cat /etc/passwd | head'), '');
  assert.equal(api.extractBasename(''), '');
  assert.equal(api.extractBasename(null), '');
});

test('STE-100 mapping covers all 46 BuiltinTool variants, all aliases, and unknown fallback', () => {
  const { api } = loadInMockBrowser();
  const builtinTools = readAllBuiltinToolNames();
  assert.equal(builtinTools.length, 46, 'Expected 46 BuiltinTool variants in builtin_tools.rs');

  const aliases = [
    'fs_inspect',
    'grep',
    'sandbox_shell',
    'exec_command',
    'create_file',
    'sandbox_test',
    'apply_patch',
    'patch',
    'edit',
    'write',
    'plan',
    'todo',
    'memory',
    'job',
    'sandbox_patch',
    'sandbox_diff',
  ];

  const validCategories = new Set([
    'checked_files',
    'updated_files',
    'ran_commands',
    'ran_tests',
    'searched',
    'checked_data',
    'checked_system',
    'attached_files',
    'updated_plan',
    'updated_notes',
    'checked_notes',
    'asked_user',
    'ran_helpers',
    'used_tools',
  ]);

  for (const name of [...builtinTools, ...aliases]) {
    const phrase = api.narrateToolPlain(name, 'src/demo.js');
    assert.ok(phrase && typeof phrase === 'string', `Missing phrase for ${name}`);
    assert.ok(!phrase.startsWith('Using tool:'), `Tool ${name} fell through to unknown fallback`);
    assert.ok(!phrase.includes('\u2014'), `Tool ${name} contains em dash`);
    const cat = api.classifyToolPlainCategory(name);
    assert.ok(validCategories.has(cat), `Invalid category ${cat} for ${name}`);
  }

  // Spot-check specific basename and phrase rules
  assert.equal(api.narrateToolPlain('read_file', 'desktop/renderer/app.js'), 'Reading app.js');
  assert.equal(api.narrateToolPlain('fs_inspect'), 'Reading file');
  assert.equal(api.narrateToolPlain('read_session'), 'Reading session');
  assert.equal(api.narrateToolPlain('list_dir', 'desktop/tests'), 'Listing tests');
  assert.equal(api.narrateToolPlain('edit_file', 'desktop/renderer/app.js'), 'Updating app.js');
  assert.equal(api.narrateToolPlain('apply_patch'), 'Updating file');
  assert.equal(api.narrateToolPlain('write_file', 'src/new.js'), 'Saving new.js');
  assert.equal(api.narrateToolPlain('create_file'), 'Saving file');
  assert.equal(api.narrateToolPlain('terminal', 'cargo test --offline'), 'Running a command');
  assert.equal(api.narrateToolPlain('sandbox_shell'), 'Running a command');
  assert.equal(api.narrateToolPlain('exec_command'), 'Running a command');
  assert.equal(api.narrateToolPlain('sandbox_test'), 'Running tests');
  assert.equal(api.narrateToolPlain('grep'), 'Searching files');
  assert.equal(api.narrateToolPlain('search_session'), 'Searching thread');
  assert.equal(api.narrateToolPlain('web_search_ex'), 'Searching the web');
  assert.equal(api.narrateToolPlain('web_fetch'), 'Reading web page');
  assert.equal(api.narrateToolPlain('file_attach', '/tmp/chart.svg'), 'Attaching chart.svg');
  assert.equal(api.narrateToolPlain('plan_set'), 'Updating task plan');
  assert.equal(api.narrateToolPlain('todo_list'), 'Updating task plan');
  assert.equal(api.narrateToolPlain('memory_update'), 'Saving a note');
  assert.equal(api.narrateToolPlain('hindsight_recall'), 'Checking saved notes');
  assert.equal(api.narrateToolPlain('ask_user'), 'Asking a question');
  assert.equal(api.narrateToolPlain('subagent'), 'Running a helper task');
  assert.equal(api.narrateToolPlain('job'), 'Running a helper task');
  assert.equal(api.narrateToolPlain('mcp_plugin'), 'Using a connected tool');

  // Unknown MCP / external tool fallback
  assert.equal(api.narrateToolPlain('mcp__github__list_prs'), 'Using tool: mcp__github__list_prs');
  assert.equal(api.classifyToolPlainCategory('mcp__github__list_prs'), 'used_tools');
});

test('narrateToolActivitySummary formats singular and plural plain counts', () => {
  const { api } = loadInMockBrowser();

  assert.equal(api.narrateToolActivitySummary({}), '');
  assert.equal(api.narrateToolActivitySummary(null), '');
  assert.equal(
    api.narrateToolActivitySummary({ checked_files: 3, updated_files: 1 }),
    'Checked 3 files, updated 1 file'
  );
  assert.equal(
    api.narrateToolActivitySummary({ ran_commands: 2, ran_tests: 1, searched: 2 }),
    'Ran 2 commands, ran 1 test, ran 2 searches'
  );
  assert.equal(
    api.narrateToolActivitySummary({
      checked_data: 1,
      checked_system: 1,
      attached_files: 2,
      updated_plan: 1,
      updated_notes: 1,
      checked_notes: 2,
      asked_user: 1,
      ran_helpers: 2,
      used_tools: 1,
    }),
    'Checked 1 calculation, checked system status, attached 2 files, updated task plan, saved 1 note, checked 2 notes, asked 1 question, ran 2 helper tasks, used 1 tool'
  );
});

test('formatLivePhase produces distinct plain, standard, and technical output across all phases', () => {
  const { api } = loadInMockBrowser();

  // connecting
  assert.equal(api.formatLivePhase({ phase: 'connecting', elapsedMs: 1200 }, 'plain').text, 'Waiting for reply · 1.2s');
  assert.equal(api.formatLivePhase({ phase: 'connecting', elapsedMs: 1200 }, 'standard').text, 'Waiting for model · 1.2s');
  assert.equal(api.formatLivePhase({ phase: 'connecting', elapsedMs: 1200 }, 'technical').text, 'Connecting · 1.2s');

  // thinking
  const thinkView = { phase: 'thinking', elapsedMs: 3400, reasoningWhisper: 'checking Cargo.toml', hopCount: 2, hopMs: 410 };
  const pThink = api.formatLivePhase(thinkView, 'plain');
  assert.equal(pThink.text, 'Working · 3.4s');
  assert.equal(pThink.meta, '');
  const sThink = api.formatLivePhase(thinkView, 'standard');
  assert.equal(sThink.text, 'Thinking · 3.4s');
  assert.equal(sThink.meta, 'checking Cargo.toml');
  const tThink = api.formatLivePhase(thinkView, 'technical');
  assert.equal(tThink.text, 'Thinking · 3.4s');
  assert.match(tThink.meta, /2 hops \(410ms\)/);
  assert.match(tThink.meta, /checking Cargo\.toml/);

  // drafting_tool
  const draftView = { phase: 'drafting_tool', toolName: 'edit_file', toolBytes: 2048 };
  const pDraft = api.formatLivePhase(draftView, 'plain');
  assert.equal(pDraft.text, 'Preparing file update');
  assert.doesNotMatch(pDraft.text, /KB|edit_file/);
  assert.equal(api.formatLivePhase(draftView, 'standard').text, 'Preparing edit_file (2.0 KB)');
  assert.equal(api.formatLivePhase(draftView, 'technical').text, 'Drafting edit_file (2.0 KB)');

  // running_tool
  const runView = { phase: 'running_tool', toolName: 'terminal', toolDetail: 'cargo test', toolElapsedMs: 14000, toolTail: 'test result: ok' };
  const pRun = api.formatLivePhase(runView, 'plain');
  assert.equal(pRun.text, 'Running a command (14s)');
  assert.equal(pRun.meta, '');
  const sRun = api.formatLivePhase(runView, 'standard');
  assert.equal(sRun.text, 'Running terminal (14s)');
  assert.equal(sRun.meta, 'test result: ok');
  const tRun = api.formatLivePhase(runView, 'technical');
  assert.equal(tRun.text, 'Running terminal (14s)');
  assert.equal(tRun.meta, 'cargo test · test result: ok');

  // writing
  assert.equal(api.formatLivePhase({ phase: 'writing', elapsedMs: 8100 }, 'plain').text, 'Writing reply · 8.1s');

  // waiting_user
  assert.equal(api.formatLivePhase({ phase: 'waiting_user', waitKind: 'approval', toolName: 'exec_command' }, 'plain').text, 'Waiting for your approval');
  assert.equal(api.formatLivePhase({ phase: 'waiting_user', waitKind: 'answer' }, 'standard').text, 'Waiting for your answer');
  assert.equal(api.formatLivePhase({ phase: 'waiting_user', waitKind: 'approval', toolName: 'exec_command' }, 'technical').text, 'Waiting for approval (exec_command)');

  // quiet
  const quietView = { phase: 'quiet', activePhase: 'thinking', silenceMs: 15000, keepaliveAgeMs: 2000, connectedToGateway: true };
  const pQuiet = api.formatLivePhase(quietView, 'plain');
  assert.equal(pQuiet.text, 'Still working, no output for 15s');
  assert.equal(pQuiet.showStop, true);
  assert.equal(pQuiet.showCheck, false);
  assert.equal(api.formatLivePhase(quietView, 'standard').text, 'No output for 15s (connected to gateway)');
  assert.equal(api.formatLivePhase(quietView, 'technical').text, 'No semantic event for 15s (keepalive 2s)');

  // stalled
  const stallView = { phase: 'stalled', activePhase: 'running_tool', silenceMs: 47000 };
  const pStall = api.formatLivePhase(stallView, 'plain');
  assert.equal(pStall.text, 'No response for 47s. You can stop and try again.');
  assert.equal(pStall.showStop, true);
  assert.equal(pStall.showCheck, true);
  assert.equal(api.formatLivePhase(stallView, 'standard').text, 'No response for 47s. Model or tool may be wedged.');
  assert.equal(api.formatLivePhase(stallView, 'technical').text, 'Stalled 47s without semantic frame');

  // stopped
  assert.equal(api.formatLivePhase({ phase: 'stopped', stopReason: 'abort' }, 'plain').text, 'Stopped by you');
  assert.equal(api.formatLivePhase({ phase: 'stopped', stopReason: 'eof' }, 'standard').text, 'Connection lost');
  assert.equal(api.formatLivePhase({ phase: 'stopped', stopReason: 'error', stopDetail: '502 bad gateway' }, 'plain').text, 'Stopped because of an error');
  assert.equal(api.formatLivePhase({ phase: 'stopped', stopReason: 'error', stopDetail: '502 bad gateway' }, 'technical').text, 'Error: 502 bad gateway');
  assert.equal(api.formatLivePhase({ phase: 'stopped', stopReason: 'eof' }, 'technical').text, 'Stream closed without done (EOF)');
});

test('formatTurnFooter formats metadata and controls for all 3 modes', () => {
  const { api } = loadInMockBrowser();
  const stats = { stepCount: 3, tokPerSec: 42.6, elapsedSec: '5.4', kvHitPct: 87.2 };

  assert.deepEqual({ ...api.formatTurnFooter(stats, 'plain') }, {
    metaText: 'Done in 5.4s',
    showFeedback: false,
    showUndo: false,
  });

  assert.deepEqual({ ...api.formatTurnFooter(stats, 'standard') }, {
    metaText: '3 steps · 5.4s',
    showFeedback: true,
    showUndo: false,
  });

  assert.deepEqual({ ...api.formatTurnFooter(stats, 'technical') }, {
    metaText: '3 steps · 43 tok/s · 5.4s · KV hit 87%',
    showFeedback: true,
    showUndo: true,
  });

  assert.equal(api.formatTurnFooter({ stepCount: 1, elapsedSec: 2 }, 'standard').metaText, '1 step · 2.0s');
});

test('formatApprovalPrompt formats plain, standard, and technical approval cards', () => {
  const { api } = loadInMockBrowser();
  const approval = {
    id: 'ap-1',
    risk: 'medium',
    summary: 'Run command: cargo test --offline',
    request: { kind: 'exec_command', command: 'cargo test --offline' },
  };

  const p = api.formatApprovalPrompt(approval, 'plain');
  assert.equal(p.heading, 'Permission needed');
  assert.equal(p.summary, 'Modesty wants to run a command. Click Approve to allow it.');
  assert.equal(p.showRawDetailsCollapsed, true);

  const fileEditPlain = api.formatApprovalPrompt(
    { risk: 'low', request: { kind: 'edit_file', path: 'desktop/renderer/app.js' } },
    'plain'
  );
  assert.equal(fileEditPlain.summary, 'Modesty wants to update app.js. Click Approve to allow it.');

  const s = api.formatApprovalPrompt(approval, 'standard');
  assert.equal(s.heading, 'Approval required · MEDIUM · exec_command');
  assert.equal(s.summary, 'Run command: cargo test --offline');
  assert.equal(s.showRawDetailsCollapsed, false);

  const t = api.formatApprovalPrompt(approval, 'technical');
  assert.equal(t.heading, 'Approval required · MEDIUM · exec_command');
  assert.match(t.summary, /"kind": "exec_command"/);
  assert.match(t.summary, /"command": "cargo test --offline"/);
  assert.equal(t.showRawDetailsCollapsed, false);
});

test('search_session and read_session say when they reach an earlier chat', () => {
  const say = loadInMockBrowser().api.narrateToolPlain;
  assert.equal(typeof say, 'function');
  assert.equal(say('search_session', { query: 'fan curve', all_sessions: true }), 'Searching earlier chats');
  assert.equal(say('search_session', '{"query":"fan curve","all_sessions": true}'), 'Searching earlier chats');
  assert.equal(say('search_session', '{"all_sessions":true,"query":"fan cur'), 'Searching earlier chats');
  assert.equal(say('search_session', { query: 'x', session_id: 'abc-123' }), 'Searching an earlier chat');
  assert.equal(say('read_session', '{"session_id":"abc-123","start_turn":2}'), 'Reading an earlier chat');
  // The current chat keeps its old wording.
  assert.equal(say('search_session', { query: 'x' }), 'Searching thread');
  assert.equal(say('search_session', { query: 'x', all_sessions: false, session_id: '' }), 'Searching thread');
  assert.equal(say('read_session', { start_turn: 1 }), 'Reading session');
});

test('output-mode.js and output-mode.test.mjs contain zero em dashes', () => {
  const modSrc = fs.readFileSync(MODULE_PATH, 'utf8');
  const testSrc = fs.readFileSync(path.join(DESKTOP, 'tests/output-mode.test.mjs'), 'utf8');
  assert.ok(!modSrc.includes('\u2014'), 'output-mode.js must not contain em dashes');
  assert.ok(!testSrc.includes('\u2014'), 'output-mode.test.mjs must not contain em dashes');
});
