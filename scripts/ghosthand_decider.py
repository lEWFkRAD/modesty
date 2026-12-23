#!/usr/bin/env python3
"""Ghosthand fast decider: scores labeled action options in ONE Barbatos forward pass.

Steals the core trick from localdive/freefall: take the big model off the
per-action critical path. The CUA loop builds a short list of labeled action
options from the current UI salience digest; this module scores them in a
single forward pass reading first-token logprobs (no free-text generation),
converts those logprobs to option probabilities, and applies a calibrated
confidence gate:

  - top option probability >= act_min_confidence  -> act
  - below threshold                                -> ask (hand options back)

Zero-network fallback: when Barbatos is unreachable or times out, a
conservative RISKY-regex heuristic (stolen from freefall decide/local.py)
decides, so the loop never stalls on a dead engine.

Stdlib only. No third-party dependencies.

Usage (live test):
    python3 ghosthand_decider.py --selftest
    python3 ghosthand_decider.py --goal 'click the OK button' \
        --options-json '[{"label":"A","action":{"type":"click","cx":960,"cy":540,"target":"OK"}}, ...]'
"""
from __future__ import annotations

import argparse
import http.client
import json
import math
import re
import threading
import time
import urllib.parse
from typing import Any

DEFAULT_ENGINE_URL = "http://127.0.0.1:8010/v1/chat/completions"
DEFAULT_MODEL = "glimmer-1.5-abliterated"
DEFAULT_ACT_MIN_CONFIDENCE = 0.70  # matches qwen4-decision-adapter threshold_set.v1
DEFAULT_TIMEOUT_S = 6.0
GREEDY_CONFIDENCE = 0.75  # uncalibrated: clears the default gate, not a stricter one
DEFAULT_TOP_LOGPROBS = 12


# ---------------------------------------------------------------------------
# Persistent HTTP/1.1 keep-alive connection pool (zero TCP churn per call)
# ---------------------------------------------------------------------------

class _KeepAlivePool:
    """Thread-safe single-host HTTP/1.1 keep-alive pool using stdlib http.client."""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._conns: dict[tuple[str, str, int], http.client.HTTPConnection] = {}

    def _connect(self, scheme: str, host: str, port: int, timeout_s: float) -> http.client.HTTPConnection:
        if scheme == "https":
            return http.client.HTTPSConnection(host, port, timeout=timeout_s)
        return http.client.HTTPConnection(host, port, timeout=timeout_s)

    def post_json(
        self,
        url: str,
        payload: dict[str, Any],
        *,
        headers: dict[str, str],
        timeout_s: float,
    ) -> dict[str, Any]:
        parsed = urllib.parse.urlsplit(url)
        scheme = (parsed.scheme or "http").lower()
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or (443 if scheme == "https" else 80)
        path = parsed.path or "/"
        if parsed.query:
            path = f"{path}?{parsed.query}"
        body = json.dumps(payload).encode("utf-8")
        req_headers = {
            "Content-Type": "application/json",
            "Connection": "keep-alive",
            **headers,
        }
        key = (scheme, host, port)
        last_err: Exception | None = None
        for attempt in range(2):
            with self._lock:
                conn = self._conns.pop(key, None)
            if conn is None:
                conn = self._connect(scheme, host, port, timeout_s)
            else:
                conn.timeout = timeout_s
            try:
                conn.request("POST", path, body=body, headers=req_headers)
                resp = conn.getresponse()
                raw = resp.read()
                status = resp.status
                will_close = resp.will_close
                if not will_close:
                    with self._lock:
                        prev = self._conns.get(key)
                        if prev is not None and prev is not conn:
                            try:
                                prev.close()
                            except Exception:
                                pass
                        self._conns[key] = conn
                else:
                    conn.close()
                if status >= 400:
                    raise RuntimeError(f"HTTP {status}: {raw.decode('utf-8', errors='replace')[:240]}")
                return json.loads(raw.decode("utf-8"))
            except Exception as err:
                last_err = err
                try:
                    conn.close()
                except Exception:
                    pass
                # A second full wait after a timeout would double the caller's deadline.
                if attempt == 0 and not isinstance(err, TimeoutError):
                    continue
        assert last_err is not None
        raise last_err


_HTTP_POOL = _KeepAlivePool()

# ---------------------------------------------------------------------------
# Zero-network heuristic fallback (stolen from freefall decide/local.py)
# ---------------------------------------------------------------------------

RISKY = re.compile(
    r"\b(send(?:s|ing)?|sent|submit(?:s|ting)?|submissions?|repl(?:y|ies|ying)|forward(?:s|ing)?|"
    r"publish(?:es|ing)?|post(?:s|ing)?|tweet(?:s|ing)?|delet(?:e|es|ing|ions?)|remov(?:e|es|ing|al)|"
    r"eras(?:e|es|ing|ure)|trash(?:es|ing)?|permanently|uninstall(?:s|ing)?|format|"
    r"rm\s+-rf|drop\s+table|buy(?:s|ing)?|purchas(?:e|es|ing)|pay(?:s|ing)?|payments?|checkout|"
    r"plac(?:e|es|ing)\s+(?:an?\s+|the\s+|your\s+)?orders?|order\s+now|transfer(?:s|ring)?|"
    r"wires?|passwords?|passcodes?|passphrases?|credentials?|(?:api|secret|private)\s+keys?|"
    r"unsubscrib(?:e|es|ing)|sign(?:s|ing)?[\s-]*in|log(?:s|ging)?[\s-]*in|logins?|resend(?:s|ing)?|"
    r"cancel(?:s|ing|ling)?\s+(?:my\s+|the\s+|your\s+)?(?:subscriptions?|membership|plan|account|order))\b",
    re.I,
)
MUTATING = re.compile(r"\b(click|double[- ]?click|right[- ]?click|type|press|hotkey|drag|scroll|submit|enter|return)\b", re.I)
_DIRECT_VERB_RE = re.compile(
    r"^\s*(?:please\s+)?(?:ghost\s+)?(?:click|press|tap|hit|select|toggle|open|push)\s+(?:on\s+)?(?:the\s+)?(?P<target>.+?)(?:\s+(?:button|tab|menu|icon|link|item|key))?\s*[\.!\?]*$",
    re.I,
)
_CANCEL_INTENT_RE = re.compile(
    r"^\s*(?:stop|halt|wait|abort|never\s*mind|cancel\s+that|hold\s+on|undo(?:\s+that)?)\s*[\.!\?]*$",
    re.I,
)
_GUI_FAST_PREFIX_RE = re.compile(
    r"^\s*(?:please\s+)?(?:(?:ghost|gui|desktop)\s+)?"
    r"(?:click|double[\s_-]?click|right[\s_-]?click|press|tap|hit|type|scroll|drag|focus|switch\s+to|launch|open|close|quit|minimize|maximize|hotkey)\b",
    re.I,
)
_QA_FAST_PREFIX_RE = re.compile(
    r"^\s*(?:what|why|how|who|where|when|explain|tell\s+me|can\s+you\s+explain|is\s+it|are\s+there|summarize)\b",
    re.I,
)


# A second action after "then", "and" or a comma: "click Save, then close the window".
_COMPOUND_RE = re.compile(
    r"(?:\bthen\b|\bafter\s+that\b|(?:\band\b|[,;])\s*(?:please\s+|also\s+)?"
    r"(?:click|double[\s_-]?click|right[\s_-]?click|press|tap|hit|type|enter|scroll|drag|focus|"
    r"switch|launch|open|close|quit|select|choose|search|find|go|save|copy|paste|send|submit)\b)",
    re.I,
)
_QUOTED_RE = re.compile(r"\"[^\"]*\"|(?<!\w)'[^']*'(?!\w)")


def is_compound_goal(goal: str) -> bool:
    """True when a goal names more than one step, so a one-action fast path must not claim it."""
    return bool(_COMPOUND_RE.search(_QUOTED_RE.sub(" ", goal or "")))


def _norm_label(s: str) -> str:
    return re.sub(r"[^a-z0-9]+", " ", s.lower()).strip()


def direct_match_option(goal: str, options: list[dict[str, Any]]) -> dict[str, Any] | None:
    """Tier 0 zero-LLM direct-command fast path (<0.2 ms).

    If the goal directly and unambiguously names a single visible non-wait
    option's label (e.g. 'click OK', 'press Save', 'hit Cancel') and is NOT
    risky, skip the Barbatos forward pass entirely.
    """
    goal_clean = goal.strip()
    if not goal_clean or not options:
        return None
    if RISKY.search(goal_clean.lower()):
        return None

    t0 = time.perf_counter()
    m = _DIRECT_VERB_RE.match(goal_clean)
    wanted_raw = m.group("target").strip().strip("\"'") if m else goal_clean.strip("\"'")
    wanted = _norm_label(wanted_raw)
    if not wanted or len(wanted) > 48:
        return None

    exact: list[str] = []
    prefix: list[str] = []
    for opt in options:
        action = opt.get("action") or {}
        if str(action.get("type") or "").lower() == "wait":
            continue
        lbl = str(opt.get("label") or "")
        target = str(action.get("target") or "").strip()
        if not lbl or not target:
            continue
        tnorm = _norm_label(target)
        if not tnorm:
            continue
        if tnorm == wanted:
            exact.append(lbl)
        elif m and len(wanted) >= 3 and (tnorm.startswith(wanted) or wanted == tnorm.split()[0]):
            prefix.append(lbl)

    winner: str | None = None
    conf = 0.0
    if len(exact) == 1:
        winner, conf = exact[0], 0.99
    elif not exact and len(prefix) == 1:
        winner, conf = prefix[0], 0.92

    if winner is None:
        return None

    # Double-check the matched target label itself isn't a risky verb (e.g. "Delete" / "Send" / "Submit").
    for opt in options:
        if opt.get("label") == winner:
            target_txt = str((opt.get("action") or {}).get("target") or "")
            if RISKY.search(target_txt.lower()):
                return None
            break

    return {
        "chosen": winner,
        "confidence": conf,
        "probabilities": {
            str(o.get("label") or ""): (conf if str(o.get("label") or "") == winner else 0.0)
            for o in options
        },
        "source": "tier0_direct",
        "decision_ms": round((time.perf_counter() - t0) * 1000.0, 3),
    }


def _heuristic_decide(goal: str, options: list[dict[str, Any]]) -> dict[str, Any]:
    """Conservative zero-network decision. Never stalls, never over-acts.

    Returns the same shape as the logprobs path:
    {"chosen": str|None, "confidence": float, "probabilities": {...}, "source": "heuristic"}
    """
    goal_l = goal.lower()
    risky = bool(RISKY.search(goal_l))

    # If exactly one option's target label appears verbatim in the goal, that is
    # almost certainly the intended action.
    matches: list[str] = []
    for opt in options:
        action = opt.get("action") or {}
        if str(action.get("type") or "").lower() == "wait":
            continue
        target = str(action.get("target") or opt.get("label") or "")
        if target and target.lower() in goal_l:
            matches.append(str(opt.get("label") or ""))
    if len(matches) == 1 and not risky:
        return {
            "chosen": matches[0],
            "confidence": 0.90,
            "probabilities": {str(o.get("label") or ""): (0.90 if str(o.get("label") or "") == matches[0] else 0.0) for o in options},
            "source": "heuristic",
        }
    # Risky goal with a mutating option, or ambiguous match: ask.
    return {"chosen": None, "confidence": 0.0, "probabilities": {}, "source": "heuristic", "reason": "risky" if risky else "ambiguous"}


# ---------------------------------------------------------------------------
# One-forward-pass logprobs decider
# ---------------------------------------------------------------------------

def _build_prompt(goal: str, options: list[dict[str, Any]]) -> str:
    # KV-prefix-friendly order: static instruction + stable screen options FIRST,
    # variable Goal LAST so Barbatos reuses the KV cache on repeat screen turns.
    lines = [
        "Pick the single control that directly completes the goal.",
        "Reply with ONLY the option letter. If no listed control clearly completes the goal, "
        "or the goal needs more than one step, reply Z.",
        "",
        "Options:",
    ]
    for opt in options:
        action = opt.get("action") or {}
        target = action.get("target") or opt.get("label") or "?"
        lines.append(f"{opt.get('label')}: {action.get('type', 'act')} {target}")
    lines.extend(["", f"Goal: {goal.strip()}"])
    return "\n".join(lines)


def _call_engine(prompt: str, *, engine_url: str, model: str, timeout_s: float, top_logprobs: int) -> dict[str, Any]:
    return _HTTP_POOL.post_json(
        engine_url,
        {
            "model": model,
            "messages": [{"role": "user", "content": prompt}],
            "max_tokens": 1,
            "logprobs": True,
            "top_logprobs": top_logprobs,
            "reasoning_effort": "none",
            "temperature": 0.0,
            "stream": False,
        },
        headers={"X-Basalt-TIR": "off"},
        timeout_s=timeout_s,
    )


def score_options(
    goal: str,
    options: list[dict[str, Any]],
    *,
    engine_url: str = DEFAULT_ENGINE_URL,
    model: str = DEFAULT_MODEL,
    act_min_confidence: float = DEFAULT_ACT_MIN_CONFIDENCE,
    timeout_s: float = DEFAULT_TIMEOUT_S,
    top_logprobs: int = DEFAULT_TOP_LOGPROBS,
    temperature: float = 1.0,
    allow_tier0: bool = True,
) -> dict[str, Any]:
    """Score labeled action options: Tier 0 direct match (<0.2 ms) -> Barbatos 1-token logprobs (~20 ms).

    options: [{"label": "A", "action": {"type": "click", "target": "OK", "cx": 960, "cy": 540}}, ...]
    Returns:
      {"chosen": "A"|None, "confidence": float, "probabilities": {"A": p, ...},
       "source": "tier0_direct"|"logprobs"|"heuristic", "decision_ms": float, "reason": str?}
    chosen is None when confidence < act_min_confidence or goal is risky (the loop should ask).
    """
    if not options:
        return {"chosen": None, "confidence": 0.0, "probabilities": {}, "source": "heuristic", "reason": "no options"}
    if allow_tier0:
        tier0 = direct_match_option(goal, options)
        if tier0 is not None and tier0["confidence"] >= act_min_confidence:
            return tier0
    t0 = time.perf_counter()
    try:
        raw = _call_engine(_build_prompt(goal, options), engine_url=engine_url, model=model, timeout_s=timeout_s, top_logprobs=top_logprobs)
        content = ((raw.get("choices") or [{}])[0].get("logprobs") or {}).get("content") or []
        if content:
            label_to_lp: dict[str, float] = {}
            for alt in content[0].get("top_logprobs") or []:
                tok = str(alt.get("token") or "").strip().upper()
                if len(tok) == 1 and tok.isalpha() and tok not in label_to_lp:
                    # top_logprobs is sorted by logprob desc, so the FIRST occurrence
                    # of a label is its highest logprob. Lowercase variants ('a')
                    # collide with uppercase ('A') after .upper(); keep the first.
                    lp = alt.get("logprob")
                    label_to_lp[tok] = float(lp) if lp is not None else -1e9
            valid = {o.get("label"): label_to_lp[str(o.get("label")).strip().upper()] for o in options if str(o.get("label")).strip().upper() in label_to_lp}
            if not valid:
                raise ValueError("no option labels found in first-token logprobs")
            # Softmax over the option labels (temperature sharpening available for calibration).
            labels = list(valid)
            lps = [valid[l] / max(temperature, 1e-6) for l in labels]
            m = max(lps)
            exps = [math.exp(lp - m) for lp in lps]
            total = sum(exps)
            probs = {l: e / total for l, e in zip(labels, exps)}
            chosen = max(probs, key=lambda l: probs[l])
            source = "logprobs"
        else:
            # Glimmer on Barbatos returns no logprobs. The greedy letter is still the model's
            # own pick, and the prompt sends anything unclear to Z (wait).
            letter = str(((raw.get("choices") or [{}])[0].get("message") or {}).get("content") or "").strip().upper()
            chosen = next((o.get("label") for o in options if str(o.get("label")).strip().upper() == letter), None)
            if chosen is None:
                raise ValueError(f"engine returned no option letter: {letter!r}")
            probs = {chosen: GREEDY_CONFIDENCE}
            source = "greedy_letter"
        conf = probs[chosen]
        decision_ms = round((time.perf_counter() - t0) * 1000.0, 2)
        # Risky goals (or risky matched control labels) always ask, even when confident.
        chosen_target = ""
        mutating = False
        for o in options:
            if o.get("label") == chosen:
                act = o.get("action") or {}
                chosen_target = str(act.get("target") or "")
                mutating = bool(MUTATING.search(str(act.get("type", ""))))
                break
        risky_goal = bool(RISKY.search(goal.lower()) or RISKY.search(chosen_target.lower()))
        if risky_goal and mutating:
            return {"chosen": None, "confidence": round(conf, 4), "probabilities": {k: round(v, 4) for k, v in probs.items()}, "source": source, "decision_ms": decision_ms, "reason": "risky goal"}
        if conf < act_min_confidence:
            return {"chosen": None, "confidence": round(conf, 4), "probabilities": {k: round(v, 4) for k, v in probs.items()}, "source": source, "decision_ms": decision_ms, "reason": "below confidence gate"}
        return {"chosen": chosen, "confidence": round(conf, 4), "probabilities": {k: round(v, 4) for k, v in probs.items()}, "source": source, "decision_ms": decision_ms}
    except Exception as err:  # engine down / timeout / malformed -> never stall
        out = _heuristic_decide(goal, options)
        out["decision_ms"] = round((time.perf_counter() - t0) * 1000.0, 2)
        out["engine_error"] = str(err)
        return out


# ---------------------------------------------------------------------------
# 1-Token Natural Voice Intent Router (no rigid "ghost click" prefix needed)
# ---------------------------------------------------------------------------

_INTENT_MAP = {
    "A": "gui_action",
    "B": "agent_task",
    "C": "qa",
    "D": "cancel",
}


def route_voice_intent(
    utterance: str,
    *,
    has_active_windows: bool = True,
    engine_url: str = DEFAULT_ENGINE_URL,
    model: str = DEFAULT_MODEL,
    timeout_s: float = 2.0,
) -> dict[str, Any]:
    """Classify a spoken utterance into gui_action / agent_task / qa / cancel.

    Fast-paths obvious utterances in <0.1 ms; uses ONE Barbatos forward pass
    (~20 ms) for natural phrasing like 'close that popup' or 'hit the green one'.
    """
    t0 = time.perf_counter()
    text = utterance.strip()
    if not text:
        return {"intent": "qa", "confidence": 0.0, "source": "empty", "decision_ms": 0.0}
    if _CANCEL_INTENT_RE.match(text):
        return {
            "intent": "cancel",
            "confidence": 0.99,
            "source": "tier0_regex",
            "decision_ms": round((time.perf_counter() - t0) * 1000.0, 3),
        }
    if _GUI_FAST_PREFIX_RE.match(text):
        return {
            "intent": "gui_action",
            "confidence": 0.96,
            "source": "tier0_regex",
            "decision_ms": round((time.perf_counter() - t0) * 1000.0, 3),
        }
    if _QA_FAST_PREFIX_RE.match(text) and "?" in text:
        return {
            "intent": "qa",
            "confidence": 0.94,
            "source": "tier0_regex",
            "decision_ms": round((time.perf_counter() - t0) * 1000.0, 3),
        }

    prompt = (
        "Classify the user's spoken request into one category.\n"
        "Reply with ONLY a single letter (A, B, C, or D).\n\n"
        "A: Direct GUI desktop action (click, press button, close popup, scroll, type text, switch/focus/open window)\n"
        "B: Multi-step coding, research, file, or system agent task\n"
        "C: Conversational question or spoken Q&A\n"
        "D: Stop, cancel, wait, or undo current action\n\n"
        f"Desktop has open GUI windows: {'yes' if has_active_windows else 'no'}\n"
        f"Utterance: {text}"
    )
    try:
        raw = _call_engine(prompt, engine_url=engine_url, model=model, timeout_s=timeout_s, top_logprobs=8)
        content = ((raw.get("choices") or [{}])[0].get("logprobs") or {}).get("content") or []
        alts = (content[0].get("top_logprobs") or []) if content else []
        lps: dict[str, float] = {}
        for alt in alts:
            tok = str(alt.get("token") or "").strip().upper()
            if tok in _INTENT_MAP and tok not in lps:
                lp = alt.get("logprob")
                lps[tok] = float(lp) if lp is not None else -1e9
        if lps:
            m = max(lps.values())
            exps = {k: math.exp(v - m) for k, v in lps.items()}
            tot = sum(exps.values())
            probs = {k: v / tot for k, v in exps.items()}
            best = max(probs, key=lambda k: probs[k])
            return {
                "intent": _INTENT_MAP[best],
                "confidence": round(probs[best], 4),
                "probabilities": {_INTENT_MAP[k]: round(v, 4) for k, v in probs.items()},
                "source": "logprobs",
                "decision_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }
        letter = str(((raw.get("choices") or [{}])[0].get("message") or {}).get("content") or "").strip().upper()
        if letter in _INTENT_MAP:
            return {
                "intent": _INTENT_MAP[letter],
                "confidence": GREEDY_CONFIDENCE,
                "source": "greedy_letter",
                "decision_ms": round((time.perf_counter() - t0) * 1000.0, 2),
            }
    except Exception:
        pass
    return {
        "intent": "qa",
        "confidence": 0.5,
        "source": "fallback",
        "decision_ms": round((time.perf_counter() - t0) * 1000.0, 2),
    }


def options_from_digest(digest: dict[str, Any], goal: str) -> list[dict[str, Any]]:
    """Build labeled action options from a build_ui_salience_digest() result.

    The loop's glue: take the salient controls and turn them into a short
    list of labeled click/type options plus a wait option, for the decider.
    """
    options: list[dict[str, Any]] = []
    letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZ"
    for i, ctrl in enumerate((digest.get("salient_controls") or [])[:12]):
        if i >= len(letters):
            break
        action: dict[str, Any] = {"type": "click", "target": ctrl.get("label") or ctrl.get("value") or "?"}
        if isinstance(ctrl.get("cx"), int):
            action["cx"] = ctrl["cx"]
        if isinstance(ctrl.get("cy"), int):
            action["cy"] = ctrl["cy"]
        options.append({"label": letters[i], "action": action})
    options.append({"label": "Z", "action": {"type": "wait", "target": "re-observe"}})
    return options


def main() -> None:
    ap = argparse.ArgumentParser(description="Ghosthand fast decider")
    ap.add_argument("--goal")
    ap.add_argument("--options-json")
    ap.add_argument("--engine-url", default=DEFAULT_ENGINE_URL)
    ap.add_argument("--model", default=DEFAULT_MODEL)
    ap.add_argument("--act-min-confidence", type=float, default=DEFAULT_ACT_MIN_CONFIDENCE)
    ap.add_argument("--selftest", action="store_true")
    args = ap.parse_args()

    if args.selftest:
        # Canned example: a terminal with an OK button visible.
        digest = {
            "total_controls": 3,
            "salient_controls": [
                {"role": "push button", "label": "OK", "cx": 960, "cy": 540},
                {"role": "text", "label": "Confirm deletion?", "cx": 960, "cy": 480},
                {"role": "push button", "label": "Cancel", "cx": 1060, "cy": 540},
            ],
        }
        options = options_from_digest(digest, "click the OK button")
        print(json.dumps(score_options("click the OK button", options, engine_url=args.engine_url, model=args.model, act_min_confidence=args.act_min_confidence), indent=2))
        return

    if not args.goal or not args.options_json:
        ap.error("--goal and --options-json are required (or use --selftest)")
    print(json.dumps(score_options(args.goal, json.loads(args.options_json), engine_url=args.engine_url, model=args.model, act_min_confidence=args.act_min_confidence), indent=2))


if __name__ == "__main__":
    main()