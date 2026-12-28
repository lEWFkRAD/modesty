// 3-Way Output Mode state, persistence, STE-100 tool narrator, and UI formatters.
// Loaded before app.js in index.html; also usable in Node via require() or vm.
(function (root) {
  'use strict';

  var OUTPUT_MODES = Object.freeze(['plain', 'standard', 'technical']);
  var STORAGE_MODE_KEY = 'modesty_output_mode';
  var STORAGE_PLAIN_REPLY_KEY = 'modesty_plain_reply_style';

  var memoryStore = Object.create(null);

  function getSafeLocalStorage() {
    try {
      if (typeof window !== 'undefined' && window) {
        if (typeof localStorage !== 'undefined' && localStorage) {
          return localStorage;
        }
        return window.localStorage || null;
      }
      if (typeof globalThis !== 'undefined' && globalThis) {
        var desc = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
        if (desc && 'value' in desc && desc.value) {
          return desc.value;
        }
      }
    } catch (_err) {}
    return null;
  }

  function readStorage(key) {
    try {
      var ls = getSafeLocalStorage();
      if (ls && typeof ls.getItem === 'function') {
        return ls.getItem(key);
      }
    } catch (_err) {}
    return Object.prototype.hasOwnProperty.call(memoryStore, key) ? memoryStore[key] : null;
  }

  function writeStorage(key, value) {
    memoryStore[key] = String(value);
    try {
      var ls = getSafeLocalStorage();
      if (ls && typeof ls.setItem === 'function') {
        ls.setItem(key, String(value));
      }
    } catch (_err) {}
  }

  function normalizeOutputMode(raw) {
    var val = String(raw || '').trim().toLowerCase();
    if (val === 'plain' || val === 'plain_ste100' || val === 'ste100' || val === 'ste-100') {
      return 'plain';
    }
    if (val === 'technical' || val === 'tech') {
      return 'technical';
    }
    if (val === 'standard' || val === 'std' || val === 'default') {
      return 'standard';
    }
    return 'standard';
  }

  function emitOutputModeChanged(mode, plainReplyStyle) {
    var payload = { mode: mode, plainReplyStyle: plainReplyStyle };
    try {
      if (typeof studioEmit === 'function') {
        studioEmit('outputMode:changed', payload);
        return;
      }
    } catch (_err) {}
    try {
      if (typeof window !== 'undefined' && window.StudioHost && typeof window.StudioHost.emit === 'function') {
        window.StudioHost.emit('outputMode:changed', payload);
      }
    } catch (_err) {}
  }

  function applyDomOutputMode(mode) {
    try {
      if (typeof document !== 'undefined' && document) {
        if (document.body && document.body.dataset) {
          document.body.dataset.outputMode = mode;
        }
        if (document.documentElement && document.documentElement.dataset) {
          document.documentElement.dataset.outputMode = mode;
        }
      }
    } catch (_err) {}
  }

  function getOutputMode() {
    return normalizeOutputMode(readStorage(STORAGE_MODE_KEY));
  }

  function getPlainReplyStyle() {
    var raw = readStorage(STORAGE_PLAIN_REPLY_KEY);
    return raw !== '0';
  }

  function setOutputMode(mode) {
    var normalized = normalizeOutputMode(mode);
    writeStorage(STORAGE_MODE_KEY, normalized);
    applyDomOutputMode(normalized);
    emitOutputModeChanged(normalized, getPlainReplyStyle());
    return normalized;
  }

  function setPlainReplyStyle(enabled) {
    var flag = Boolean(enabled);
    writeStorage(STORAGE_PLAIN_REPLY_KEY, flag ? '1' : '0');
    emitOutputModeChanged(getOutputMode(), flag);
    return flag;
  }

  function getBackendOutputMode() {
    var mode = getOutputMode();
    if (mode === 'plain' && !getPlainReplyStyle()) {
      return 'standard';
    }
    return mode;
  }

  function extractDetailString(detailOrArgs) {
    if (detailOrArgs == null) return '';
    if (typeof detailOrArgs === 'string') return detailOrArgs;
    if (typeof detailOrArgs === 'object') {
      var candidate =
        detailOrArgs.path ||
        detailOrArgs.file_path ||
        detailOrArgs.file ||
        detailOrArgs.target ||
        detailOrArgs.repo_dir ||
        detailOrArgs.name ||
        '';
      return typeof candidate === 'string' ? candidate : '';
    }
    return '';
  }

  function extractBasename(detail) {
    var raw = extractDetailString(detail).trim();
    if (!raw) return '';

    if (
      (raw.charAt(0) === '"' && raw.charAt(raw.length - 1) === '"') ||
      (raw.charAt(0) === "'" && raw.charAt(raw.length - 1) === "'")
    ) {
      raw = raw.slice(1, -1).trim();
    } else {
      raw = raw.replace(/^["']+|["']+$/g, '').trim();
    }
    if (!raw) return '';

    // Ignore CLI flags and shell pipelines/argument lists.
    if (raw.charAt(0) === '-') return '';
    if (/[|;&><$`\r\n]/.test(raw)) return '';
    if (/\s--?[A-Za-z0-9]/.test(raw)) return '';

    var hasSlash = raw.indexOf('/') !== -1 || raw.indexOf('\\') !== -1;
    var hasSpace = /\s/.test(raw);

    if (hasSpace) {
      var looksRootedPath =
        raw.charAt(0) === '/' ||
        raw.slice(0, 2) === '~/' ||
        raw.slice(0, 2) === './' ||
        raw.slice(0, 3) === '../' ||
        /^[A-Za-z]:[/\\]/.test(raw);
      if (!hasSlash || !looksRootedPath) {
        return '';
      }
    }

    if (hasSlash) {
      var parts = raw.split(/[/\\]+/).filter(Boolean);
      if (!parts.length) return '';
      var seg = parts[parts.length - 1];
      if (!seg || seg === '.' || seg === '..') return '';
      return seg.length > 36 ? seg.slice(0, 36) : seg;
    }

    // Bare single-token filename with an extension (e.g., "app.js").
    if (/^[A-Za-z0-9._-]+\.[A-Za-z0-9_-]+$/.test(raw) && raw !== '..') {
      return raw.length > 36 ? raw.slice(0, 36) : raw;
    }

    return '';
  }

  // Deterministic mapping for all BuiltinTool variants plus aliases.
  var TOOL_PLAIN_SPEC = Object.freeze({
    // Read / inspect files & sessions
    read_file: { verb: 'Reading', fallback: 'Reading file', category: 'checked_files', useBase: true },
    view_image: { verb: 'Viewing', fallback: 'Viewing picture', category: 'checked_files', useBase: true },
    fs_inspect: { verb: 'Reading', fallback: 'Reading file', category: 'checked_files', useBase: true },
    read_session: { verb: 'Reading', fallback: 'Reading session', category: 'checked_files', useBase: true },
    list_dir: { verb: 'Listing', fallback: 'Listing folder', category: 'checked_files', useBase: true },
    web_fetch: { fallback: 'Reading web page', category: 'checked_files', useBase: false },

    // Search files, context & web
    search_files: { fallback: 'Searching files', category: 'searched', useBase: false },
    grep: { fallback: 'Searching files', category: 'searched', useBase: false },
    ctx_grep: { fallback: 'Searching files', category: 'searched', useBase: false },
    ctx_lines: { fallback: 'Searching files', category: 'searched', useBase: false },
    ctx_info: { fallback: 'Searching files', category: 'searched', useBase: false },
    search_session: { fallback: 'Searching thread', category: 'searched', useBase: false },
    web_search: { fallback: 'Searching the web', category: 'searched', useBase: false },
    web_search_ex: { fallback: 'Searching the web', category: 'searched', useBase: false },

    // Edit / write / test file changes
    edit_file: { verb: 'Updating', fallback: 'Updating file', category: 'updated_files', useBase: true },
    apply_verified_diff: { verb: 'Updating', fallback: 'Updating file', category: 'updated_files', useBase: true },
    apply_patch: { verb: 'Updating', fallback: 'Updating file', category: 'updated_files', useBase: true },
    patch: { verb: 'Updating', fallback: 'Updating file', category: 'updated_files', useBase: true },
    edit: { verb: 'Updating', fallback: 'Updating file', category: 'updated_files', useBase: true },
    write_file: { verb: 'Saving', fallback: 'Saving file', category: 'updated_files', useBase: true },
    create_file: { verb: 'Saving', fallback: 'Saving file', category: 'updated_files', useBase: true },
    write: { verb: 'Saving', fallback: 'Saving file', category: 'updated_files', useBase: true },
    sandbox_patch: { fallback: 'Testing a file change', category: 'updated_files', useBase: false },
    sandbox_diff: { fallback: 'Testing a file change', category: 'updated_files', useBase: false },

    // Commands & tests
    terminal: { fallback: 'Running a command', category: 'ran_commands', useBase: false },
    sandbox_shell: { fallback: 'Running a command', category: 'ran_commands', useBase: false },
    exec_command: { fallback: 'Running a command', category: 'ran_commands', useBase: false },
    self_rebuild: { fallback: 'Rebuilding Modesty', category: 'ran_commands', useBase: false },
    sandbox_test: { fallback: 'Running tests', category: 'ran_tests', useBase: false },

    // Data & system checks
    python_calc: { fallback: 'Checking numbers', category: 'checked_data', useBase: false },
    sys_probe: { fallback: 'Checking system status', category: 'checked_system', useBase: false },
    body_state: { fallback: 'Checking system status', category: 'checked_system', useBase: false },
    session_stats: { fallback: 'Checking system status', category: 'checked_system', useBase: false },
    other_work: { fallback: 'Checking your other chats', category: 'checked_system', useBase: false },
    project: { fallback: 'Working with your project', category: 'checked_system', useBase: false },
    project_note: { fallback: 'Telling the other helpers', category: 'updated_notes', useBase: false },
    load_skill: { fallback: 'Loading tool help', category: 'checked_system', useBase: false },
    skills_list: { fallback: 'Loading tool help', category: 'checked_system', useBase: false },
    skill_view: { fallback: 'Loading tool help', category: 'checked_system', useBase: false },
    describe_tool: { fallback: 'Loading tool help', category: 'checked_system', useBase: false },

    // Attachments
    file_attach: { verb: 'Attaching', fallback: 'Attaching file', category: 'attached_files', useBase: true },

    // Plan & todo
    plan_set: { fallback: 'Updating task plan', category: 'updated_plan', useBase: false },
    plan_step: { fallback: 'Updating task plan', category: 'updated_plan', useBase: false },
    plan: { fallback: 'Updating task plan', category: 'updated_plan', useBase: false },
    goal_update: { fallback: 'Updating task plan', category: 'updated_plan', useBase: false },
    loop_track: { fallback: 'Updating task plan', category: 'updated_plan', useBase: false },
    todo: { fallback: 'Updating task plan', category: 'updated_plan', useBase: false },
    todo_list: { fallback: 'Updating task plan', category: 'updated_plan', useBase: false },

    // Memory & notes
    memory_update: { fallback: 'Saving a note', category: 'updated_notes', useBase: false },
    memory: { fallback: 'Saving a note', category: 'updated_notes', useBase: false },
    hindsight_retain: { fallback: 'Saving a note', category: 'updated_notes', useBase: false },
    hindsight_recall: { fallback: 'Checking saved notes', category: 'checked_notes', useBase: false },
    hindsight_reflect: { fallback: 'Checking saved notes', category: 'checked_notes', useBase: false },
    hindsight_thoughts: { fallback: 'Checking saved notes', category: 'checked_notes', useBase: false },

    // User interaction & background helpers
    ask_user: { fallback: 'Asking a question', category: 'asked_user', useBase: false },
    subagent: { fallback: 'Running a helper task', category: 'ran_helpers', useBase: false },
    bg_task: { fallback: 'Running a helper task', category: 'ran_helpers', useBase: false },
    job: { fallback: 'Running a helper task', category: 'ran_helpers', useBase: false },

    // Plugins, peers & sites
    mcp_plugin: { fallback: 'Using a connected tool', category: 'used_tools', useBase: false },
    peer_list: { fallback: 'Messaging a peer', category: 'used_tools', useBase: false },
    peer_message: { fallback: 'Messaging a peer', category: 'used_tools', useBase: false },
    tailscale_site: { fallback: 'Updating site link', category: 'used_tools', useBase: false },
  });

  function classifyToolPlainCategory(toolName) {
    var key = String(toolName || '').trim().toLowerCase();
    var spec = Object.prototype.hasOwnProperty.call(TOOL_PLAIN_SPEC, key) ? TOOL_PLAIN_SPEC[key] : null;
    return spec ? spec.category : 'used_tools';
  }

  // search_session and read_session reach other chats when asked to. The arguments arrive as an
  // object, as JSON text, or as JSON text that is still being written.
  function narrateEarlierChat(key, detailOrArgs) {
    if (key !== 'search_session' && key !== 'read_session') return '';
    var text = '';
    try {
      text = typeof detailOrArgs === 'string' ? detailOrArgs : JSON.stringify(detailOrArgs || {});
    } catch (e) {
      return '';
    }
    if (/"all_sessions"\s*:\s*true/.test(text)) return 'Searching earlier chats';
    if (/"session_id"\s*:\s*"[^"]/.test(text)) {
      return key === 'search_session' ? 'Searching an earlier chat' : 'Reading an earlier chat';
    }
    return '';
  }

  function narrateToolPlain(toolName, detailOrArgs) {
    var rawName = String(toolName || '').trim();
    var key = rawName.toLowerCase();
    var earlier = narrateEarlierChat(key, detailOrArgs);
    if (earlier) return earlier;
    var spec = Object.prototype.hasOwnProperty.call(TOOL_PLAIN_SPEC, key) ? TOOL_PLAIN_SPEC[key] : null;
    if (!spec) {
      return rawName ? 'Using tool: ' + rawName : 'Using a tool';
    }
    if (spec.useBase && spec.verb) {
      var base = extractBasename(detailOrArgs);
      if (base) {
        return spec.verb + ' ' + base;
      }
    }
    return spec.fallback;
  }

  function narrateDraftToolPlain(toolName, detailOrArgs) {
    var key = String(toolName || '').trim().toLowerCase();
    var base = extractBasename(detailOrArgs);
    if (
      key === 'edit_file' ||
      key === 'apply_verified_diff' ||
      key === 'apply_patch' ||
      key === 'patch' ||
      key === 'edit' ||
      key === 'sandbox_patch' ||
      key === 'sandbox_diff'
    ) {
      return base ? 'Preparing update for ' + base : 'Preparing file update';
    }
    if (key === 'write_file' || key === 'create_file' || key === 'write') {
      return base ? 'Preparing file ' + base : 'Preparing file save';
    }
    if (key === 'terminal' || key === 'sandbox_shell' || key === 'exec_command') {
      return 'Preparing command';
    }
    if (key === 'sandbox_test') {
      return 'Preparing tests';
    }
    var phrase = narrateToolPlain(toolName, detailOrArgs);
    return 'Preparing: ' + phrase;
  }

  var SUMMARY_ORDER = [
    ['checked_files', function (n) { return 'checked ' + n + ' ' + (n === 1 ? 'file' : 'files'); }],
    ['updated_files', function (n) { return 'updated ' + n + ' ' + (n === 1 ? 'file' : 'files'); }],
    ['ran_commands', function (n) { return 'ran ' + n + ' ' + (n === 1 ? 'command' : 'commands'); }],
    ['ran_tests', function (n) { return 'ran ' + n + ' ' + (n === 1 ? 'test' : 'tests'); }],
    ['searched', function (n) { return 'ran ' + n + ' ' + (n === 1 ? 'search' : 'searches'); }],
    ['checked_data', function (n) { return 'checked ' + n + ' ' + (n === 1 ? 'calculation' : 'calculations'); }],
    ['checked_system', function (n) { return n === 1 ? 'checked system status' : 'checked system ' + n + ' times'; }],
    ['attached_files', function (n) { return 'attached ' + n + ' ' + (n === 1 ? 'file' : 'files'); }],
    ['updated_plan', function (n) { return n === 1 ? 'updated task plan' : 'updated task plan ' + n + ' times'; }],
    ['updated_notes', function (n) { return 'saved ' + n + ' ' + (n === 1 ? 'note' : 'notes'); }],
    ['checked_notes', function (n) { return 'checked ' + n + ' ' + (n === 1 ? 'note' : 'notes'); }],
    ['asked_user', function (n) { return 'asked ' + n + ' ' + (n === 1 ? 'question' : 'questions'); }],
    ['ran_helpers', function (n) { return 'ran ' + n + ' ' + (n === 1 ? 'helper task' : 'helper tasks'); }],
    ['used_tools', function (n) { return 'used ' + n + ' ' + (n === 1 ? 'tool' : 'tools'); }],
  ];

  function narrateToolActivitySummary(stats) {
    if (!stats || typeof stats !== 'object') return '';
    var parts = [];
    for (var i = 0; i < SUMMARY_ORDER.length; i++) {
      var key = SUMMARY_ORDER[i][0];
      var fmt = SUMMARY_ORDER[i][1];
      var count = Number(stats[key] || 0);
      if (Number.isFinite(count) && count > 0) {
        parts.push(fmt(Math.floor(count)));
      }
    }
    if (!parts.length) return '';
    var joined = parts.join(', ');
    return joined.charAt(0).toUpperCase() + joined.slice(1);
  }

  function formatLivePhase(view, mode) {
    var m = mode != null ? normalizeOutputMode(mode) : getOutputMode();
    var v = view && typeof view === 'object' ? view : {};
    var phase = String(v.phase || 'connecting');
    var elapsedSec = (Math.max(0, Number(v.elapsedMs || 0)) / 1000).toFixed(1);
    var silenceSec = Math.max(0, Math.floor(Number(v.silenceMs || 0) / 1000));
    var toolSec = Math.max(0, Math.floor(Number(v.toolElapsedMs || 0) / 1000));
    var kaSec = v.keepaliveAgeMs == null ? null : Math.max(0, Math.floor(Number(v.keepaliveAgeMs) / 1000));
    var toolName = String(v.toolName || 'tool').trim() || 'tool';
    var toolDetail = String(v.toolDetail || '').trim();
    var toolTail = String(v.toolTail || '').trim();
    var whisper = String(v.reasoningWhisper || '').trim();
    var kb = (Math.max(0, Number(v.toolBytes || 0)) / 1024).toFixed(1);
    var hopCount = Math.max(0, Number(v.hopCount || 0));
    var hopMs = Math.max(0, Math.round(Number(v.hopMs || 0)));

    if (phase === 'connecting') {
      if (m === 'plain') {
        return { text: 'Waiting for reply · ' + elapsedSec + 's', meta: '', showStop: false, showCheck: false };
      }
      if (m === 'technical') {
        return { text: 'Connecting · ' + elapsedSec + 's', meta: '', showStop: false, showCheck: false };
      }
      return { text: 'Waiting for model · ' + elapsedSec + 's', meta: '', showStop: false, showCheck: false };
    }

    if (phase === 'thinking') {
      if (m === 'plain') {
        return { text: 'Working · ' + elapsedSec + 's', meta: '', showStop: false, showCheck: false };
      }
      if (m === 'technical') {
        var metaParts = [];
        if (hopCount > 0) {
          metaParts.push(hopCount + ' ' + (hopCount === 1 ? 'hop' : 'hops') + ' (' + hopMs + 'ms)');
        }
        if (whisper) metaParts.push(whisper);
        return { text: 'Thinking · ' + elapsedSec + 's', meta: metaParts.join(' · '), showStop: false, showCheck: false };
      }
      return { text: 'Thinking · ' + elapsedSec + 's', meta: whisper, showStop: false, showCheck: false };
    }

    if (phase === 'drafting_tool') {
      if (m === 'plain') {
        return { text: narrateDraftToolPlain(toolName, toolDetail), meta: '', showStop: false, showCheck: false };
      }
      if (m === 'technical') {
        return { text: 'Drafting ' + toolName + ' (' + kb + ' KB)', meta: '', showStop: false, showCheck: false };
      }
      return { text: 'Preparing ' + toolName + ' (' + kb + ' KB)', meta: '', showStop: false, showCheck: false };
    }

    if (phase === 'running_tool') {
      if (m === 'plain') {
        var phrase = narrateToolPlain(toolName, toolDetail);
        return { text: phrase + ' (' + toolSec + 's)', meta: '', showStop: false, showCheck: false };
      }
      if (m === 'technical') {
        var techMeta = [toolDetail, toolTail].filter(Boolean).join(' · ');
        return { text: 'Running ' + toolName + ' (' + toolSec + 's)', meta: techMeta, showStop: false, showCheck: false };
      }
      return { text: 'Running ' + toolName + ' (' + toolSec + 's)', meta: toolTail, showStop: false, showCheck: false };
    }

    if (phase === 'writing') {
      return { text: 'Writing reply · ' + elapsedSec + 's', meta: '', showStop: false, showCheck: false };
    }

    if (phase === 'waiting_user') {
      var isAnswer = v.waitKind === 'answer';
      if (m === 'technical' && !isAnswer) {
        return {
          text: 'Waiting for approval (' + toolName + ')',
          meta: '',
          showStop: false,
          showCheck: false,
        };
      }
      return {
        text: isAnswer ? 'Waiting for your answer' : 'Waiting for your approval',
        meta: '',
        showStop: false,
        showCheck: false,
      };
    }

    if (phase === 'quiet') {
      if (m === 'plain') {
        return {
          text: 'Still working, no output for ' + silenceSec + 's',
          meta: '',
          showStop: true,
          showCheck: false,
        };
      }
      if (m === 'technical') {
        var kaText = kaSec == null ? 'no keepalive' : 'keepalive ' + kaSec + 's';
        return {
          text: 'No semantic event for ' + silenceSec + 's (' + kaText + ')',
          meta: v.activePhase ? 'last phase: ' + v.activePhase : '',
          showStop: true,
          showCheck: false,
        };
      }
      return {
        text: v.connectedToGateway
          ? 'No output for ' + silenceSec + 's (connected to gateway)'
          : 'No output for ' + silenceSec + 's',
        meta: '',
        showStop: true,
        showCheck: false,
      };
    }

    if (phase === 'stalled') {
      if (m === 'plain') {
        return {
          text: 'No response for ' + silenceSec + 's. You can stop and try again.',
          meta: '',
          showStop: true,
          showCheck: true,
        };
      }
      if (m === 'technical') {
        return {
          text: 'Stalled ' + silenceSec + 's without semantic frame',
          meta: v.activePhase ? 'last phase: ' + v.activePhase : '',
          showStop: true,
          showCheck: true,
        };
      }
      return {
        text: 'No response for ' + silenceSec + 's. Model or tool may be wedged.',
        meta: '',
        showStop: true,
        showCheck: true,
      };
    }

    if (phase === 'stopped') {
      var reason = v.stopReason;
      var stopDetail = String(v.stopDetail || '').trim();
      if (m === 'plain') {
        var plainStop =
          reason === 'abort'
            ? 'Stopped by you'
            : reason === 'eof'
              ? 'Connection lost'
              : 'Stopped because of an error';
        return { text: plainStop, meta: '', showStop: false, showCheck: false };
      }
      if (m === 'technical') {
        var techStop =
          reason === 'abort'
            ? 'Stopped by user (abort)'
            : reason === 'eof'
              ? 'Stream closed without done (EOF)'
              : stopDetail
                ? 'Error: ' + stopDetail
                : 'Stream error';
        return { text: techStop, meta: elapsedSec + 's', showStop: false, showCheck: false };
      }
      var stdStop =
        reason === 'abort'
          ? 'Stopped by you'
          : reason === 'eof'
            ? 'Connection lost'
            : stopDetail
              ? 'Error: ' + stopDetail
              : 'Error';
      return { text: stdStop, meta: '', showStop: false, showCheck: false };
    }

    if (phase === 'done') {
      return { text: 'Done · ' + elapsedSec + 's', meta: '', showStop: false, showCheck: false };
    }

    return { text: 'Working · ' + elapsedSec + 's', meta: '', showStop: false, showCheck: false };
  }

  function formatTurnFooter(stats, mode) {
    var m = mode != null ? normalizeOutputMode(mode) : getOutputMode();
    var s = stats && typeof stats === 'object' ? stats : {};
    var stepCount = Math.max(0, Math.floor(Number(s.stepCount || 0)));
    var elapsedStr =
      typeof s.elapsedSec === 'string' && s.elapsedSec.trim()
        ? s.elapsedSec.trim()
        : (Number.isFinite(Number(s.elapsedSec)) ? Number(s.elapsedSec).toFixed(1) : '0.0');

    if (m === 'plain') {
      return {
        metaText: 'Done in ' + elapsedStr + 's',
        showFeedback: false,
        showUndo: false,
      };
    }

    var stepLabel = stepCount + ' ' + (stepCount === 1 ? 'step' : 'steps');

    if (m === 'technical') {
      var parts = [stepLabel];
      if (s.tokPerSec != null && Number.isFinite(Number(s.tokPerSec))) {
        parts.push(Math.round(Number(s.tokPerSec)) + ' tok/s');
      }
      parts.push(elapsedStr + 's');
      if (s.kvHitPct != null && Number.isFinite(Number(s.kvHitPct))) {
        parts.push('KV hit ' + Math.round(Number(s.kvHitPct)) + '%');
      }
      return {
        metaText: parts.join(' · '),
        showFeedback: true,
        showUndo: true,
      };
    }

    return {
      metaText: stepLabel + ' · ' + elapsedStr + 's',
      showFeedback: true,
      showUndo: false,
    };
  }

  function plainApprovalSentence(approval) {
    var req = approval && approval.request && typeof approval.request === 'object' ? approval.request : {};
    var kind = String(req.kind || approval && approval.tool_name || '').trim().toLowerCase();
    var base = extractBasename(req.path || req.repo_dir || approval && approval.summary || '');

    if (kind === 'exec_command' || kind === 'terminal' || kind === 'sandbox_shell') {
      return 'Modesty wants to run a command. Click Approve to allow it.';
    }
    if (kind === 'write_file' || kind === 'create_file') {
      return 'Modesty wants to save ' + (base || 'a file') + '. Click Approve to allow it.';
    }
    if (kind === 'edit_file' || kind === 'apply_verified_diff' || kind === 'apply_patch') {
      return 'Modesty wants to update ' + (base || 'a file') + '. Click Approve to allow it.';
    }
    if (kind === 'file_attach') {
      return 'Modesty wants to attach ' + (base || 'a file') + '. Click Approve to allow it.';
    }
    if (kind === 'web_search' || kind === 'web_search_ex') {
      return 'Modesty wants to search the web. Click Approve to allow it.';
    }
    if (kind === 'web_fetch') {
      return 'Modesty wants to read a web page. Click Approve to allow it.';
    }
    if (kind === 'send_message') {
      return 'Modesty wants to send a message. Click Approve to allow it.';
    }
    if (kind === 'self_rebuild') {
      var why = String((req && req.card) || '').split('\n')[0].trim();
      return (
        'Modesty wants to change itself. ' +
        (why ? why + '. ' : '') +
        'The old version comes back by itself if this fails. Click Approve to allow it.'
      );
    }
    if (kind === 'plugin_tool' || kind === 'mcp_plugin') {
      return 'Modesty wants to use a connected tool. Click Approve to allow it.';
    }
    return 'Modesty wants to do an action. Click Approve to allow it.';
  }

  function formatApprovalPrompt(approval, mode) {
    var m = mode != null ? normalizeOutputMode(mode) : getOutputMode();
    var ap = approval && typeof approval === 'object' ? approval : {};
    var req = ap.request && typeof ap.request === 'object' ? ap.request : null;
    var riskUpper = String(ap.risk || 'medium').toUpperCase();
    var kindLabel = String((req && req.kind) || ap.tool_name || 'effect');

    if (m === 'plain') {
      return {
        heading: 'Permission needed',
        summary: plainApprovalSentence(ap),
        showRawDetailsCollapsed: true,
      };
    }

    if (m === 'technical') {
      var rawPayload = req ? JSON.stringify(req, null, 2) : String(ap.summary || '');
      return {
        heading: 'Approval required · ' + riskUpper + ' · ' + kindLabel,
        summary: rawPayload,
        showRawDetailsCollapsed: false,
      };
    }

    return {
      heading: 'Approval required · ' + riskUpper + ' · ' + kindLabel,
      summary: String(ap.summary || (req ? JSON.stringify(req, null, 2) : 'Action requires confirmation')),
      showRawDetailsCollapsed: false,
    };
  }

  // Initialize DOM attribute if loaded in browser.
  applyDomOutputMode(getOutputMode());

  var api = {
    OUTPUT_MODES: OUTPUT_MODES,
    getOutputMode: getOutputMode,
    setOutputMode: setOutputMode,
    getPlainReplyStyle: getPlainReplyStyle,
    setPlainReplyStyle: setPlainReplyStyle,
    getBackendOutputMode: getBackendOutputMode,
    extractBasename: extractBasename,
    narrateToolPlain: narrateToolPlain,
    classifyToolPlainCategory: classifyToolPlainCategory,
    narrateToolActivitySummary: narrateToolActivitySummary,
    formatLivePhase: formatLivePhase,
    formatTurnFooter: formatTurnFooter,
    formatApprovalPrompt: formatApprovalPrompt,
  };

  root.ModestyOutputMode = api;
  if (typeof window !== 'undefined' && window) {
    window.StudioModules = window.StudioModules || {};
    window.StudioModules.OutputMode = api;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
