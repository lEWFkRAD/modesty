// Deterministic turn liveness and phase state machine.
// Zero-DOM classic script loadable via <script src="modules/turn-liveness.js">
// and Node require/vm tests.

(function (root) {
  'use strict';

  const QUIET_THRESHOLD_MS = 12000;
  const STALLED_THRESHOLD_MS = 45000;
  const RENDER_TICK_MS = 250;

  const TURN_PHASES = Object.freeze([
    'connecting',
    'thinking',
    'drafting_tool',
    'running_tool',
    'writing',
    'waiting_user',
    'quiet',
    'stalled',
    'stopped',
    'done',
  ]);

  function sanitizeSingleLine(raw, maxLen = 140) {
    if (raw == null) return '';
    let s = String(raw);
    // Strip ANSI OSC/DCS/SOS/PM/APC sequences (7-bit ESC ]/P/X/^/_ and C1 variants)
    s = s.replace(/\x1b[\]PX^_][\s\S]*?(?:\x07|\x1b\\|$)/g, '');
    s = s.replace(/[\x9d\x90\x98\x9e\x9f][\s\S]*?(?:\x07|\x9c|\x1b\\|$)/g, '');
    // Strip ANSI CSI sequences (ESC [ ... final) and C1 CSI (0x9b ... final)
    s = s.replace(/\x1b\[[0-?]*[ -/]*[@-~]/g, '');
    s = s.replace(/\x9b[0-?]*[ -/]*[@-~]/g, '');
    // Strip any remaining 2-byte ESC sequences or incomplete ESC prefixes
    s = s.replace(/\x1b[\x20-\x2f]*[\x20-\x7e]?/g, '');
    // Turn line breaks and tabs into spaces before stripping other control chars
    s = s.replace(/[\r\n\t]+/g, ' ');
    // Strip C0 and C1 control characters
    s = s.replace(/[\x00-\x1f\x7f-\x9f]/g, '');
    // Collapse whitespace runs and trim
    s = s.replace(/\s+/g, ' ').trim();
    if (typeof maxLen === 'number' && maxLen >= 0 && s.length > maxLen) {
      return s.slice(0, maxLen);
    }
    return s;
  }

  function extractReasoningWhisper(buf) {
    if (!buf) return '';
    const lines = String(buf).split(/\r?\n/);
    for (let i = lines.length - 1; i >= 0; i--) {
      const cleaned = sanitizeSingleLine(lines[i], 72);
      if (cleaned) return cleaned;
    }
    return '';
  }

  function computeLedTone(phase) {
    switch (phase) {
      case 'connecting':
      case 'thinking':
      case 'drafting_tool':
      case 'running_tool':
      case 'writing':
        return 'accent';
      case 'waiting_user':
      case 'quiet':
        return 'amber';
      case 'stalled':
        return 'red';
      case 'done':
        return 'green';
      case 'stopped':
      default:
        return 'muted';
    }
  }

  function computePillText(phase, waitKind, silenceMs) {
    const sec = Math.max(0, Math.floor(silenceMs / 1000));
    switch (phase) {
      case 'connecting':
        return 'Connecting';
      case 'thinking':
        return 'Thinking';
      case 'drafting_tool':
        return 'Preparing tool';
      case 'running_tool':
        return 'Running tool';
      case 'writing':
        return 'Writing';
      case 'waiting_user':
        return waitKind === 'approval' ? 'Needs approval' : 'Needs answer';
      case 'quiet':
        return `Quiet (${sec}s)`;
      case 'stalled':
        return `Stalled (${sec}s)`;
      case 'stopped':
      case 'done':
      default:
        return 'Ready';
    }
  }

  function createTurnLiveness(opts = {}) {
    const nowFn = typeof opts.nowFn === 'function' ? opts.nowFn : () => Date.now();
    const quietMs =
      typeof opts.quietMs === 'number' && opts.quietMs > 0 ? opts.quietMs : QUIET_THRESHOLD_MS;
    const stalledMs =
      typeof opts.stalledMs === 'number' && opts.stalledMs > 0 ? opts.stalledMs : STALLED_THRESHOLD_MS;

    const initialTs = nowFn();
    let phase = 'connecting';
    let activePhase = 'connecting';
    let startedAt = initialTs;
    let phaseStartedAt = initialTs;
    let lastSemanticEventAt = initialTs;
    let lastKeepaliveAt = null;

    let toolName = '';
    let toolCallId = '';
    let toolDetail = '';
    let toolBytes = 0;
    let toolElapsedMs = 0;
    let toolTail = '';
    let reasoningWhisper = '';
    let reasoningBuf = '';
    let waitKind = null;
    let stopReason = null;
    let stopDetail = '';
    let hopCount = 0;
    let hopMs = 0;
    let toolExecCount = 0;
    let activeSubagents = 0;
    let trace = null;

    function isTerminalPhase(p = phase) {
      return p === 'done' || p === 'stopped';
    }

    function setActivePhase(nextPhase, ts) {
      if (phase !== nextPhase) {
        phaseStartedAt = ts;
      }
      phase = nextPhase;
      activePhase = nextPhase;
    }

    function restoreFromSilence(ts) {
      if (phase === 'quiet' || phase === 'stalled') {
        const fallback = activePhase && activePhase !== 'connecting' ? activePhase : 'thinking';
        phase = fallback;
        activePhase = fallback;
        phaseStartedAt = ts;
      }
    }

    function getView(ts = nowFn()) {
      const elapsedMs = Math.max(0, ts - startedAt);
      const silenceMs = Math.max(0, ts - lastSemanticEventAt);
      const keepaliveAgeMs = lastKeepaliveAt == null ? null : Math.max(0, ts - lastKeepaliveAt);
      const connectedToGateway = keepaliveAgeMs != null && keepaliveAgeMs < stalledMs;
      return {
        phase,
        activePhase,
        isTerminal: isTerminalPhase(phase),
        startedAt,
        phaseStartedAt,
        lastSemanticEventAt,
        lastKeepaliveAt,
        elapsedMs,
        silenceMs,
        keepaliveAgeMs,
        connectedToGateway,
        toolName,
        toolCallId,
        toolDetail,
        toolBytes,
        toolElapsedMs,
        toolTail,
        reasoningWhisper,
        waitKind,
        stopReason,
        stopDetail,
        hopCount,
        hopMs,
        toolExecCount,
        activeSubagents,
        trace,
        ledTone: computeLedTone(phase),
        pillText: computePillText(phase, waitKind, silenceMs),
      };
    }

    function onKeepalive(ts = nowFn()) {
      lastKeepaliveAt = ts;
      return getView(ts);
    }

    function onUserResponded(ts = nowFn()) {
      if (isTerminalPhase()) return getView(ts);
      waitKind = null;
      lastSemanticEventAt = ts;
      phase = 'thinking';
      activePhase = 'thinking';
      phaseStartedAt = ts;
      return getView(ts);
    }

    function onEvent(ev, ts = nowFn()) {
      if (!ev || typeof ev !== 'object') return getView(ts);
      if (isTerminalPhase()) return getView(ts);

      const kind = ev.event || ev.type;
      lastSemanticEventAt = ts;

      switch (kind) {
        case 'reasoning_delta': {
          if (ev.text) {
            reasoningBuf += String(ev.text);
            if (reasoningBuf.length > 1024) {
              reasoningBuf = reasoningBuf.slice(-1024);
            }
            const nextWhisper = extractReasoningWhisper(reasoningBuf);
            if (nextWhisper) reasoningWhisper = nextWhisper;
          }
          waitKind = null;
          setActivePhase('thinking', ts);
          break;
        }
        case 'tool_call_progress': {
          waitKind = null;
          toolName = sanitizeSingleLine(ev.tool || 'tool');
          toolBytes = Number(ev.bytes || 0);
          toolTail = '';
          setActivePhase('drafting_tool', ts);
          break;
        }
        case 'tool_call_heartbeat': {
          const prevCallId = toolCallId;
          const prevPhase = phase;
          waitKind = null;
          toolCallId = String(ev.call_id || '');
          toolName = sanitizeSingleLine(ev.tool || 'tool');
          toolDetail = sanitizeSingleLine(ev.detail || '');
          toolElapsedMs = Math.max(0, Number(ev.elapsed_ms || 0));
          toolTail = sanitizeSingleLine(ev.output_tail || '', 140);
          phase = 'running_tool';
          activePhase = 'running_tool';
          if (
            toolElapsedMs > 0 ||
            (toolCallId && toolCallId !== prevCallId) ||
            prevPhase !== 'running_tool'
          ) {
            phaseStartedAt = ts - toolElapsedMs;
          }
          break;
        }
        case 'tir_hop': {
          hopCount += 1;
          hopMs += Number(ev.latency_ms || 0);
          waitKind = null;
          setActivePhase('thinking', ts);
          break;
        }
        case 'tool_executed': {
          toolExecCount += 1;
          waitKind = null;
          if (
            (phase === 'running_tool' ||
              phase === 'drafting_tool' ||
              phase === 'waiting_user' ||
              phase === 'quiet' ||
              phase === 'stalled') &&
            activeSubagents === 0
          ) {
            setActivePhase('thinking', ts);
          } else {
            restoreFromSilence(ts);
          }
          break;
        }
        case 'content_delta': {
          if (ev.text) {
            waitKind = null;
            setActivePhase('writing', ts);
          } else {
            restoreFromSilence(ts);
          }
          break;
        }
        case 'tool_call_pending': {
          waitKind = 'approval';
          const reqKind = ev.approval && ev.approval.request ? ev.approval.request.kind : '';
          toolName = sanitizeSingleLine(reqKind || ev.tool || 'effect');
          setActivePhase('waiting_user', ts);
          break;
        }
        case 'ask_user': {
          waitKind = 'answer';
          setActivePhase('waiting_user', ts);
          break;
        }
        case 'subagent_start': {
          activeSubagents += 1;
          waitKind = null;
          toolName = 'subagent';
          toolTail = sanitizeSingleLine(ev.role || ev.prompt_preview || '');
          setActivePhase('running_tool', ts);
          break;
        }
        case 'subagent_progress': {
          activeSubagents = Math.max(1, activeSubagents);
          waitKind = null;
          toolName = 'subagent';
          toolTail = sanitizeSingleLine(ev.activity || ev.role || '');
          setActivePhase('running_tool', ts);
          break;
        }
        case 'subagent_done': {
          activeSubagents = Math.max(0, activeSubagents - 1);
          if (
            activeSubagents === 0 &&
            (phase === 'running_tool' || phase === 'quiet' || phase === 'stalled')
          ) {
            setActivePhase('thinking', ts);
          } else {
            restoreFromSilence(ts);
          }
          break;
        }
        case 'kv_rollback':
        case 'kv_fold':
        case 'file_attached':
        case 'todo_updated': {
          restoreFromSilence(ts);
          break;
        }
        case 'error': {
          phase = 'stopped';
          stopReason = 'error';
          stopDetail = sanitizeSingleLine(ev.message || 'Unknown error', 160);
          phaseStartedAt = ts;
          break;
        }
        case 'done': {
          phase = 'done';
          trace = ev.trace || null;
          phaseStartedAt = ts;
          break;
        }
        default: {
          restoreFromSilence(ts);
          break;
        }
      }

      return getView(ts);
    }

    function onAbort(ts = nowFn()) {
      if (!isTerminalPhase()) {
        phase = 'stopped';
        stopReason = 'abort';
        stopDetail = '';
        phaseStartedAt = ts;
      }
      return getView(ts);
    }

    function onEofWithoutDone(ts = nowFn()) {
      if (!isTerminalPhase()) {
        phase = 'stopped';
        stopReason = 'eof';
        stopDetail = '';
        phaseStartedAt = ts;
      }
      return getView(ts);
    }

    function onError(detail = '', ts = nowFn()) {
      if (!isTerminalPhase()) {
        phase = 'stopped';
        stopReason = 'error';
        stopDetail = sanitizeSingleLine(detail || 'Error', 160);
        phaseStartedAt = ts;
      }
      return getView(ts);
    }

    function tick(ts = nowFn()) {
      if (isTerminalPhase() || phase === 'waiting_user') {
        return getView(ts);
      }
      const silenceMs = Math.max(0, ts - lastSemanticEventAt);
      if (silenceMs >= stalledMs) {
        if (phase !== 'stalled') phaseStartedAt = ts;
        phase = 'stalled';
      } else if (silenceMs >= quietMs) {
        if (phase !== 'quiet') phaseStartedAt = ts;
        phase = 'quiet';
      }
      return getView(ts);
    }

    return {
      onKeepalive,
      onUserResponded,
      onEvent,
      onAbort,
      onEofWithoutDone,
      onError,
      tick,
      getView,
    };
  }

  /* The gateway says which chats are working. While a turn winds down it can still name the chat of
     a turn that this app saw end or stopped itself. That one is left out, until the gateway agrees
     or `graceMs` is over. */
  function createEndedTurns({ graceMs = 10000, nowFn = () => performance.now() } = {}) {
    const endedAt = new Map();
    return {
      started: (id) => endedAt.delete(id),
      ended: (id) => { if (id) endedAt.set(id, nowFn()); },
      stillRunning(ids) {
        const running = new Set(ids);
        for (const [id, at] of endedAt) {
          if (running.has(id) && nowFn() - at <= graceMs) running.delete(id);
          else endedAt.delete(id);
        }
        return running;
      },
    };
  }

  const api = {
    QUIET_THRESHOLD_MS,
    STALLED_THRESHOLD_MS,
    RENDER_TICK_MS,
    TURN_PHASES,
    sanitizeSingleLine,
    createTurnLiveness,
    createEndedTurns,
  };

  if (root) {
    root.ModestyTurnLiveness = api;
  }
  if (typeof window !== 'undefined') {
    window.StudioModules = window.StudioModules || {};
    window.StudioModules.TurnLiveness = api;
  }
  if (typeof module !== 'undefined' && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== 'undefined' ? globalThis : this);
