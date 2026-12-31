use std::borrow::Cow;
use std::sync::OnceLock;

use serde_json::{json, Value};

use modesty_effects::EffectRequest;

use crate::llm::ToolCall;
use crate::scopes::ScopeDefinition;
use crate::tool_adapt::{self, ModelProfile};

use super::{tool_call_to_effect_with_cwd, ModestyRuntime};

impl ModestyRuntime {
    pub fn builtin_tool_specs_ref() -> &'static [Value] {
        static SPECS: OnceLock<Vec<Value>> = OnceLock::new();
        SPECS.get_or_init(|| {
            vec![
                json!({
                    "type": "function",
                    "function": {
                        "name": "apply_verified_diff",
                        "description": "Apply a unified diff (ideally from Basalt TIR sandbox_diff with VERIFIED PASS) to the real workspace.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "repo_dir": {"type": "string", "description": "Workspace repo directory"},
                                "diff": {"type": "string", "description": "Unified diff text"},
                                "verified_badge": {"type": "boolean", "description": "True only if verified by TIR sandbox_test"}
                            },
                            "required": ["repo_dir", "diff"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "write_file",
                        "description": "Create or overwrite an entire file in the real workspace. For modifying existing files, prefer `edit_file`.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "content": {"type": "string"}
                            },
                            "required": ["path", "content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "edit_file",
                        "description": "Exact search-and-replace inside an existing file (replaces first occurrence of old_str with new_str by default, or all occurrences with replace_all=true). Prefer over write_file.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "old_str": {"type": "string", "description": "Exact existing snippet to replace"},
                                "new_str": {"type": "string", "description": "Replacement text"},
                                "replace_all": {"type": "boolean", "description": "Replace all occurrences of old_str instead of only the first (default false)"}
                            },
                            "required": ["path", "old_str", "new_str"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "read_file",
                        "description": "Read a text file or a PDF, whole or by line range (transparently accelerated in-GPU by Basalt TIR when inside the workspace).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string"},
                                "offset": {"type": "integer", "description": "1-based start line"},
                                "limit": {"type": "integer", "description": "Max lines to read"}
                            },
                            "required": ["path"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "search_files",
                        "description": "Search files, also inside PDFs, by regex pattern or filename glob (transparently accelerated in-GPU by Basalt TIR).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "pattern": {"type": "string"},
                                "path": {"type": "string"},
                                "glob": {"type": "string"},
                                "target": {"type": "string", "enum": ["content", "files"]},
                                "ignore_case": {"type": "boolean"}
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "terminal",
                        "description": "Run a shell command in the workspace (read-only probes may execute via Basalt TIR; mutations and tests run on host). To wait for something, poll it so the call returns when it is ready (`timeout 120 bash -c 'until <check>; do sleep 1; done'`) instead of a fixed `sleep`. For recursive text search use `rg` on named folders, not `grep -r` over the home folder. For a command that takes minutes (a build, a long test run, waiting for CI or a remote job) pass `background: true`: the call returns at once, you carry on with other work, and a later tool result tells you when it finished.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "command": {"type": "string"},
                                "cwd": {"type": "string", "description": "Optional working directory"},
                                "timeout_secs": {"type": "integer", "description": "Timeout in seconds (1..=1800, default 120)"},
                                "background": {"type": "boolean", "description": "Start the command and return at once with a task id; no timeout applies."},
                                "wait_for": {"type": "string", "description": "Id of a background task. Waits until it ends or timeout_secs pass (default 300) and returns its output; command is ignored and may be empty."},
                                "stop": {"type": "string", "description": "Id of a background task to stop; command may be empty. Never stop a command by its name (pkill, killall): that also ends other programs of the user."}
                            },
                            "required": ["command"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "sys_probe",
                        "description": "Fast read-only host probe (git status/log/diff, systemctl/journalctl, nvidia-smi, ps, df, free, ss_listen). Prefer over terminal for read-only checks.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "probe": {"type": "string", "enum": ["git_status", "git_branch", "git_show", "git_log", "git_diff", "systemctl_status", "journalctl_tail", "nvidia_smi", "ps", "df", "free", "ss_listen"]},
                                "target": {"type": "string", "description": "Repo path (git_*) or unit name (systemctl_status/journalctl_tail)"},
                                "unit": {"type": "string", "description": "Alias for target (systemd unit name)"},
                                "lines": {"type": "integer", "description": "Max lines for git_log (1..=30, default 15) or journalctl_tail (1..=80, default 35)"},
                                "rev": {"type": "string", "description": "Revision for git_show (default HEAD)"},
                                "show_current": {"type": "boolean", "description": "git_branch: only print current branch"},
                                "stat_only": {"type": "boolean", "description": "git_show/git_diff: --stat only"},
                                "user": {"type": "boolean", "description": "Use --user for systemctl/journalctl"}
                            },
                            "required": ["probe"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "self_rebuild",
                        "description": "Put a checked change of your own harness or engine live, or take the last one back. The user approves it first. It then waits until nothing runs, restarts, and goes back by itself if the new build fails. Load the skill `self-evolve` first: it says how to make and check a change. End your turn after this call.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "change": {"type": "string", "description": "Id of a checked change, from `modesty-evolve status`"},
                                "rollback": {"type": "string", "enum": ["harness", "engine"], "description": "Take back the last change of this instead"}
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "file_attach",
                        "description": "Attach a local file to the turn for chat download/display instead of pasting raw content.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "path": {"type": "string", "description": "Absolute or workspace-relative file path"},
                                "label": {"type": "string", "description": "Optional short attachment label"}
                            },
                            "required": ["path"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "web_search",
                        "description": "Search the public web; returns titles, URLs, and snippets.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string", "description": "Search query"},
                                "count": {"type": "integer", "description": "Max results (1-10, default 5)"},
                                "domain": {"type": "string", "description": "Optional domain filter (e.g. docs.rs)"},
                                "recency": {"type": "string", "enum": ["day", "week", "month", "year"], "description": "Optional recency filter"}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "web_fetch",
                        "description": "Fetch an http(s) URL and return readable text (HTML stripped and capped).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "url": {"type": "string", "description": "The http(s) URL to fetch"}
                            },
                            "required": ["url"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "plan_set",
                        "description": "Save ordered imperative steps for this session's /plan. In drafting mode, call first and await /plan go before executing.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "steps": {"type": "array", "items": {"type": "string"}, "description": "Plan steps in order"}
                            },
                            "required": ["steps"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "plan_step",
                        "description": "Update a 1-based /plan step status (active on start, done on finish, skipped if blocked).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "step": {"type": "integer", "description": "1-based step number"},
                                "status": {"type": "string", "enum": ["pending", "active", "done", "skipped"]}
                            },
                            "required": ["step", "status"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "goal_update",
                        "description": "Append a brief progress note to this chat's active /goal. Only the user closes a goal.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "note": {"type": "string", "description": "One-line progress note"}
                            },
                            "required": ["note"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "loop_track",
                        "description": "Track, list, resolve, or dismiss scoped open loops (commitments or follow-ups) across sessions.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": ["add", "list", "resolve", "dismiss"]
                                },
                                "id": {"type": "string", "description": "Loop ID for resolve/dismiss"},
                                "title": {"type": "string", "description": "Short title for add"},
                                "detail": {"type": "string", "description": "Context or next action for add"},
                                "kind": {
                                    "type": "string",
                                    "enum": ["commitment", "follow_up"],
                                    "description": "Default: follow_up"
                                },
                                "priority": {
                                    "type": "string",
                                    "enum": ["low", "normal", "high"],
                                    "description": "Default: normal"
                                },
                                "due_at": {"type": "string", "description": "Optional RFC3339 due timestamp"},
                                "stale_after_hours": {"type": "integer", "description": "Hours before auto-expiry (default 336, max 2160)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "session_stats",
                        "description": "Inspect verified rsi.db telemetry for this or recent sessions (TIR hops, outer tool calls, KV hit rates, context occupancy, rollbacks/folds, decode tok/s).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "scope": {
                                    "type": "string",
                                    "enum": ["current", "recent"],
                                    "description": "current (default) or recent across sessions"
                                },
                                "session_id": {
                                    "type": "string",
                                    "description": "Optional session UUID or >=6-char prefix"
                                },
                                "limit": {
                                    "type": "integer",
                                    "description": "Max turns (1-30, default 10)"
                                },
                                "include_hops": {
                                    "type": "boolean",
                                    "description": "Include per-hop TIR details (default true for current, false for recent)"
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "body_state",
                        "description": "Read live host and runtime status (inference engine, GPU temp/VRAM, RAM/load, disk, Tailscale peers, approvals, sentinel, tasks, subagents, Hindsight).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "detail": {
                                    "type": "string",
                                    "enum": ["summary", "full"],
                                    "description": "summary (default) or full hardware sensors"
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "search_session",
                        "description": "Search verbatim chat history in sessions.db. Default: the current session, returning 1-based turn numbers with snippets. With all_sessions=true: list the other sessions (earlier chats) that mention the query. With session_id: search inside that session.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {
                                    "type": "string",
                                    "description": "Keywords, phrase, file path, or symbol"
                                },
                                "limit": {
                                    "type": "integer",
                                    "description": "Max hits (1-25, default 8)"
                                },
                                "include_tool_outputs": {
                                    "type": "boolean",
                                    "description": "Also search raw tool outputs (default false)"
                                },
                                "all_sessions": {
                                    "type": "boolean",
                                    "description": "List every session that mentions the query, newest first (default false)"
                                },
                                "session_id": {
                                    "type": "string",
                                    "description": "Search this session instead of the current one (id from an all_sessions search)"
                                }
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "read_session",
                        "description": "Read earlier turns from sessions.db verbatim. Omit start_turn for a Turn Map (TOC), or pass start_turn/end_turn. Pass session_id to read another session (an earlier chat).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "start_turn": {
                                    "type": "integer",
                                    "description": "1-based start turn (omit for TOC)"
                                },
                                "end_turn": {
                                    "type": "integer",
                                    "description": "1-based inclusive end turn (default start_turn)"
                                },
                                "include_tool_outputs": {
                                    "type": "boolean",
                                    "description": "Include raw tool outputs (default false)"
                                },
                                "max_chars": {
                                    "type": "integer",
                                    "description": "Max chars (1000-32000, default 12000)"
                                },
                                "session_id": {
                                    "type": "string",
                                    "description": "Read this session instead of the current one (id from search_session all_sessions=true)"
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "project",
                        "description": "Projects in which helpers do the work: a goal is split into steps, helpers work on them side by side, and each step is checked before it counts. Use it when the user wants a project started, asks how one stands, or answers a question of one. Actions: list, read (steps, results, notes), start (name, goal, folder; makes the project if it is new), go, pause, note (tell every helper something), answer (what the user says to a step that needs them).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["list", "read", "start", "go", "pause", "note", "answer"]},
                                "project": {"type": "string", "description": "Name of the project (all but list)"},
                                "goal": {"type": "string", "description": "What has to be there at the end, with everything the user said about it (start)"},
                                "folder": {"type": "string", "description": "Whole path of the folder to work in (start). Leave it out for a new folder"},
                                "check": {"type": "string", "description": "Command that has to end well before a step counts, for example cargo test (start, optional)"},
                                "go": {"type": "boolean", "description": "Start right after the plan. Only when the user asked for the work itself and not only for a plan (start)"},
                                "step": {"type": "string", "description": "Title of the step (answer)"},
                                "text": {"type": "string", "description": "What to tell the helpers (note, answer)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "other_work",
                        "description": "List what the user's other chats are doing right now (request, current step, changed files, subagents) and what they finished lately. Also lists this chat's own subagents.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "hours": {
                                    "type": "integer",
                                    "description": "How far back to list finished work (1-168, default 24)"
                                }
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "memory_update",
                        "description": "Update durable memory files (~/.modesty/MEMORY.md, USER.md, or SOUL.md) via append or replace. Never store secrets.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "file": {"type": "string", "enum": ["MEMORY.md", "USER.md", "SOUL.md"]},
                                "mode": {"type": "string", "enum": ["append", "replace"]},
                                "content": {"type": "string", "description": "Text to append or full replacement"}
                            },
                            "required": ["file", "mode", "content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_recall",
                        "description": "Search long-term memories in Hindsight (shared across Hermes and Modesty).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string"},
                                "budget": {"type": "string", "enum": ["low", "mid", "high"]}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_retain",
                        "description": "Store an important fact, decision, or preference into Hindsight long-term memory.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "content": {"type": "string"},
                                "context": {"type": "string"}
                            },
                            "required": ["content"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_reflect",
                        "description": "Synthesize a reasoned answer from Hindsight long-term memories.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "query": {"type": "string"},
                                "budget": {"type": "string", "enum": ["low", "mid", "high"]}
                            },
                            "required": ["query"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "hindsight_thoughts",
                        "description": "Fetch pending Hindsight live-session Thoughts for this session (mid-turn memory checks). Optionally append messages first so the server can check them; thoughts are delivered once and acked by sequence.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "session_id": {"type": "string", "description": "Hindsight session id; defaults to the current Modesty session."},
                                "messages": {"type": "array", "items": {"type": "object"}, "description": "OpenAI-style messages to append before polling for thoughts."},
                                "turn_end": {"type": "boolean", "description": "Mark the end of a turn on this append."}
                            }
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "subagent",
                        "description": "Delegate subtasks to concurrent specialist subagents and inspect or steer them. When a task splits into independent pieces, spawn one per piece with wait=false, then wait on them, instead of doing the pieces one by one. Actions: spawn, wait, list, inspect, steer, pause, resume, stop, kill.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["spawn", "wait", "list", "inspect", "steer", "pause", "resume", "stop", "kill"]},
                                "role": {"type": "string", "description": "Specialist role (e.g. research, reviewer, coder, debugger)"},
                                "persona": {"type": "string", "description": "Persona (coder, researcher, security-reviewer, accountant)"},
                                "prompt": {"type": "string", "description": "Subtask prompt (spawn)"},
                                "context": {"type": "string", "description": "Optional context or constraints (spawn)"},
                                "read_only": {"type": "boolean", "description": "Restrict to read-only tools"},
                                "wait": {"type": "boolean", "description": "Wait for completion (default true for spawn)"},
                                "max_steps": {"type": "integer", "description": "Max rounds (1-50, default 50 spawn / 50 steer)"},
                                "model": {"type": "string", "description": "Optional model override"},
                                "thinking_level": {"type": "string", "enum": ["off", "low", "medium", "high", "max"], "description": "Optional thinking effort override"},
                                "tools": {"type": "array", "items": {"type": "string"}, "description": "Optional tool name allowlist"},
                                "cwd": {"type": "string", "description": "Optional working dir inside scope (spawn)"},
                                "ids": {"type": "array", "items": {"type": "string"}, "description": "Subagent IDs (wait)"},
                                "timeout_secs": {"type": "integer", "description": "Timeout in seconds (default 180)"},
                                "id": {"type": "string", "description": "Subagent ID (inspect/steer/pause/resume/stop/kill)"},
                                "message": {"type": "string", "description": "Steering message (steer)"},
                                "interrupt": {"type": "boolean", "description": "Interrupt in-flight step on steer"},
                                "tail_events": {"type": "integer", "description": "Recent trace events (inspect, default 20)"},
                                "all": {"type": "boolean", "description": "Kill all session subagents (kill)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "bg_task",
                        "description": "Run and manage persistent background shell processes. Actions: run, list, output, wait, send, kill. You are told in a later tool result when a task you started finishes; `wait` blocks until it ends or `timeout_secs` pass.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["run", "list", "output", "wait", "send", "kill"]},
                                "command": {"type": "string", "description": "Shell command (run)"},
                                "cwd": {"type": "string", "description": "Optional working dir (run)"},
                                "label": {"type": "string", "description": "Optional short label (run)"},
                                "id": {"type": "string", "description": "Task ID (output, send, kill)"},
                                "tail_lines": {"type": "integer", "description": "Tail lines (output, default 80; wait, default 40)"},
                                "timeout_secs": {"type": "integer", "description": "Longest wait in seconds (wait, 1..=1800, default 300)"},
                                "input": {"type": "string", "description": "Stdin text (send)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "job",
                        "description": "Create and manage durable jobs: multi-step work that is journaled in jobs.db and resumes after a crash, restart or reboot. Use one for work you expect to take more than about ten minutes or many steps, instead of one long turn. Typical use: create (goal + steps), then start, then status. Actions: create, start, resume, list, status, reports, narrative, narrate, amend, control. Approvals and verification need a person.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["create", "start", "resume", "list", "status", "reports", "narrative", "narrate", "amend", "control"]},
                                "job_id": {"type": "string", "description": "Job UUID"},
                                "goal": {"type": "string", "description": "High-level job goal (create)"},
                                "steps": {
                                    "type": "array",
                                    "description": "Ordered steps (create/amend). Each step needs only `action`; `id`, `class` and `idempotency` are filled in. Example: [{\"id\":\"write\",\"action\":{\"kind\":\"write_file\",\"path\":\"out.txt\",\"content\":\"hi\"}},{\"id\":\"build\",\"action\":{\"kind\":\"agent_milestone\",\"prompt\":\"Implement the parser\",\"verify_cmd\":\"cargo test\"}},{\"id\":\"check\",\"action\":{\"kind\":\"noop\"},\"expect\":{\"command\":\"cargo test\"}}]",
                                    "items": {
                                        "type": "object",
                                        "properties": {
                                            "id": {"type": "string", "description": "Short unique step id"},
                                            "title": {"type": "string"},
                                            "action": {
                                                "type": "object",
                                                "description": "What the step does. write_file: path, content. shell: command. agent_milestone: prompt (a sub-task run by the agent), optional max_turns and verify_cmd. append_record: path, record. sleep_ms: ms. noop: nothing (use with expect).",
                                                "properties": {
                                                    "kind": {"type": "string", "enum": ["write_file", "shell", "agent_milestone", "append_record", "sleep_ms", "noop"]},
                                                    "path": {"type": "string", "description": "File path relative to the job workdir"},
                                                    "content": {"type": "string"},
                                                    "command": {"type": "string"},
                                                    "prompt": {"type": "string"},
                                                    "max_turns": {"type": "integer"},
                                                    "verify_cmd": {"type": "string"},
                                                    "record": {"type": "string"},
                                                    "ms": {"type": "integer"}
                                                },
                                                "required": ["kind"]
                                            },
                                            "class": {"type": "string", "enum": ["plain", "side_effecting", "confirm_first", "speculable", "verify", "agent_milestone"], "description": "Optional. confirm_first makes the step wait for a person to approve it."},
                                            "expect": {
                                                "type": "object",
                                                "description": "Final step only: what an independent verifier checks. Give file (with exists, contains or equals) or command (must exit 0).",
                                                "properties": {
                                                    "file": {"type": "string"},
                                                    "exists": {"type": "boolean"},
                                                    "contains": {"type": "string"},
                                                    "equals": {"type": "string"},
                                                    "command": {"type": "string"}
                                                }
                                            }
                                        },
                                        "required": ["action"]
                                    }
                                },
                                "workdir": {"type": "string", "description": "Working dir within scope (create)"},
                                "git_repo": {"type": "string", "description": "Git repo root for worktree checkpoints (create)"},
                                "git_base_ref": {"type": "string", "description": "Base git ref (default HEAD, create)"},
                                "est_minutes": {"type": "integer", "description": "Estimated minutes (create)"},
                                "max_steps": {"type": "integer", "description": "Step cap (create)"},
                                "max_wall_secs": {"type": "integer", "description": "Wall-clock cap in seconds (create)"},
                                "max_loop_passes": {"type": "integer", "description": "Loop-pass cap (create)"},
                                "accept_new_version": {"type": "boolean", "description": "Accept version/overlay change on resume"},
                                "insert_after": {"type": "string", "description": "Anchor step id (amend)"},
                                "kind": {"type": "string", "description": "Narrative kind: decision | rejected_alternative | constraint | open_question | note"},
                                "text": {"type": "string", "description": "Narrative text (narrate)"},
                                "supersedes": {"type": "integer", "description": "Prior narrative id superseded (narrate)"},
                                "control": {"type": "string", "enum": ["run", "pause", "stop", "kill"], "description": "Control action (control)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "load_skill",
                        "description": "Load the full SKILL.md instructions and helper script list for a skill from the Available Skills catalog.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "name": {"type": "string", "description": "Skill name from the catalog"}
                            },
                            "required": ["name"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "ask_user",
                        "description": "Ask the user a structured clarifying question and pause until they answer. Use only when genuine ambiguity blocks progress.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "question": {"type": "string", "description": "Clear concise question for the user"},
                                "options": {"type": "array", "items": {"type": "string"}, "description": "Suggested choices"},
                                "multi_select": {"type": "boolean", "description": "Allow selecting multiple choices (default false)"}
                            },
                            "required": ["question"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "mcp_plugin",
                        "description": "Inspect or call deferred MCP plugins listed under Available MCP Plugins. Use action='describe' to inspect tool schemas for a plugin, or action='call' to invoke a plugin tool.",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {"type": "string", "enum": ["list", "describe", "call"]},
                                "plugin": {"type": "string", "description": "Plugin name (for describe/call)"},
                                "tool": {"type": "string", "description": "Tool name within the plugin (for call)"},
                                "arguments": {"type": "object", "description": "JSON arguments object for the tool (for call)"}
                            },
                            "required": ["action"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "peer_list",
                        "description": "List active peer-to-peer Modesty agent contacts (peer_id, display name, trust tier, hop budget). Read-only.",
                        "parameters": {
                            "type": "object",
                            "properties": {}
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "peer_message",
                        "description": "Send an encrypted message to a person the user is connected with, to their Modesty, or to a shared project (waits for the user's OK for ask_first contacts; sends immediately for read_answer/collaborate within hop limits; for projects it always waits).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "peer_id": {"type": "string", "description": "The person's or project's name, or the contact id (m1_...)"},
                                "body": {"type": "string", "description": "Message body"},
                                "subject": {"type": "string", "description": "Optional subject"},
                                "thread_id": {"type": "string", "description": "Optional thread id"},
                                "reply_to": {"type": "string", "description": "Optional msg_id replied to"},
                                "draft_only": {"type": "boolean", "description": "Force queueing as draft"}
                            },
                            "required": ["peer_id", "body"]
                        }
                    }
                }),
                json!({
                    "type": "function",
                    "function": {
                        "name": "tailscale_site",
                        "description": "Manage Tailscale-hosted HTTPS sites on this host (tailnet-only by default on :8500+; Funnel requires confirm_funnel=true on 443/8443/10000).",
                        "parameters": {
                            "type": "object",
                            "properties": {
                                "action": {
                                    "type": "string",
                                    "enum": ["status", "list", "get", "create", "deploy", "update", "pin", "adopt", "start", "stop", "restart", "logs", "remove"],
                                    "description": "Operation"
                                },
                                "slug": {
                                    "type": "string",
                                    "description": "Kebab-case site identifier"
                                },
                                "name": { "type": "string", "description": "Display name" },
                                "description": { "type": "string", "description": "Short summary" },
                                "icon": { "type": "string", "description": "Icon hint (globe, layout, terminal, server, folder, chart, book, spark)" },
                                "kind": { "type": "string", "enum": ["static", "proxy", "external"], "description": "Site type" },
                                "route_mode": { "type": "string", "enum": ["port", "path"], "description": "Dedicated HTTPS port (default) or subpath" },
                                "https_port": { "type": "integer", "description": "HTTPS port (auto 8500-8599 if omitted)" },
                                "mount_path": { "type": "string", "description": "URL path prefix (default '/')" },
                                "exposure": { "type": "string", "enum": ["tailnet", "funnel"], "description": "tailnet (private) or funnel (public)" },
                                "confirm_funnel": { "type": "boolean", "description": "Must be true for exposure='funnel'" },
                                "source_dir": { "type": "string", "description": "Static dir (default ~/.modesty/sites/<slug>)" },
                                "html": { "type": "string", "description": "Inline index.html for static sites" },
                                "files": { "type": "object", "additionalProperties": { "type": "string" }, "description": "Map of relative paths to file contents" },
                                "local_port": { "type": "integer", "description": "Loopback port (proxy)" },
                                "upstream_url": { "type": "string", "description": "Loopback upstream URL (proxy)" },
                                "command": { "type": "string", "description": "Supervised shell command (proxy)" },
                                "cwd": { "type": "string", "description": "Working dir for command" },
                                "auto_start": { "type": "boolean", "description": "Auto-start command on serve boot" },
                                "external_url": { "type": "string", "description": "External Tailscale URL (pin/external)" },
                                "pinned": { "type": "boolean", "description": "Pin site" },
                                "lines": { "type": "integer", "description": "Log lines (logs, default 80)" },
                                "delete_files": { "type": "boolean", "description": "Delete ~/.modesty/sites/<slug> on remove (default false)" }
                            },
                            "required": ["action"]
                        }
                    }
                }),
            ]
        })
    }

    /// Compact read-only schema-discovery tool for extended built-in tools kept out of the
    /// hot cold-start `<tools>` block to cut prompt tokens and TTFT without losing any capability.
    pub fn describe_tool_spec() -> Value {
        json!({
            "type": "function",
            "function": {
                "name": "describe_tool",
                "description": "Return exact JSON parameter schemas for one or more extended built-in Modesty tools listed in the prompt catalog (read-only).",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string", "description": "Single extended tool name to inspect"},
                        "names": {"type": "array", "items": {"type": "string"}, "description": "List of extended tool names to inspect"}
                    }
                }
            }
        })
    }

    /// Everyday core outer primitives always exposed in the lean turn tool surface.
    pub const CORE_TURN_TOOL_NAMES: &'static [&'static str] = &[
        "read_file",
        "search_files",
        "edit_file",
        "write_file",
        "terminal",
        "file_attach",
        "web_search",
        "web_fetch",
        "memory_update",
        "hindsight_recall",
        "load_skill",
        "ask_user",
    ];

    /// Extended built-in tools callable directly or discoverable via `describe_tool`
    /// without paying ~3,500 cold-start schema tokens on every turn.
    pub const EXTENDED_BUILTIN_TOOL_NAMES: &'static [&'static str] = &[
        "subagent",
        "bg_task",
        "job",
        "tailscale_site",
        "self_rebuild",
        "search_session",
        "read_session",
        "other_work",
        "project",
        "hindsight_retain",
        "hindsight_reflect",
        "hindsight_thoughts",
        "session_stats",
        "body_state",
        "loop_track",
        "apply_verified_diff",
        "peer_list",
        "peer_message",
    ];

    pub fn builtin_tool_specs() -> Vec<Value> {
        Self::builtin_tool_specs_ref().to_vec()
    }

    /// MOD-262: `true` when the named extended built-in tool belongs to an
    /// enabled extension domain (sites/peers/proactivity/self-modify) or to no domain at all.
    /// Disabled-domain tools are hidden from every advertised catalog and from
    /// `describe_tool`, and their dispatch is hard-denied.
    pub(crate) fn extended_tool_enabled_for_controls(&self, name: &str) -> bool {
        let c = &self.config.extension_controls;
        match name {
            "tailscale_site" => c.sites_enabled,
            "peer_list" | "peer_message" => c.peers_enabled,
            "loop_track" => c.proactivity_enabled,
            "project" => crate::project_work::enabled(self),
            "self_rebuild" => c.self_modify_enabled,
            _ => true,
        }
    }

    pub async fn all_tool_specs(&self) -> Vec<Value> {
        self.all_tool_specs_for_scope(None).await
    }

    /// Compute which MCP plugins should have their compacted tool schemas eagerly included
    /// in the `tools` array for `scope`.
    /// - If a scope explicitly specifies a narrow allow-list (`enabled_plugins` without `*`/`all`),
    ///   those scoped plugins are included eagerly (already tightly bounded by the scope).
    /// - Otherwise (`None` or default wildcard scope), only `config.eager_plugins` (default `["fleet"]`)
    ///   plus manifests marked `eager = true` are included eagerly; all other plugins remain
    ///   deferred behind the compact system-prompt catalog + `mcp_plugin` tool.
    pub(crate) fn effective_eager_plugins_for_scope(
        &self,
        scope: Option<&ScopeDefinition>,
    ) -> Vec<String> {
        if let Some(sc) = scope {
            if sc.restrict_plugins && sc.enabled_plugins.is_empty() {
                return Vec::new();
            }
            let has_explicit_allowlist = !sc.enabled_plugins.is_empty()
                && !sc
                    .enabled_plugins
                    .iter()
                    .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"));
            if has_explicit_allowlist {
                return sc.enabled_plugins.clone();
            }
        }
        self.config.eager_plugins.clone()
    }

    /// Return built-in tool specs plus compacted eager MCP plugin tool specs filtered by
    /// `scope.enabled_plugins`. Deferred plugins are advertised in the system prompt catalog
    /// and invoked on demand via `mcp_plugin`.
    pub async fn all_tool_specs_for_scope(&self, scope: Option<&ScopeDefinition>) -> Vec<Value> {
        self.all_tool_specs_cow_for_scope(scope).await.into_owned()
    }

    pub(crate) fn filter_plugin_specs_for_scope(
        plugin_specs: Vec<Value>,
        scope: Option<&ScopeDefinition>,
    ) -> Vec<Value> {
        let Some(sc) = scope else {
            return plugin_specs;
        };
        if sc.enabled_plugins.is_empty() {
            if sc.restrict_plugins {
                return Vec::new();
            }
            return plugin_specs;
        }
        if sc
            .enabled_plugins
            .iter()
            .any(|p| p.trim() == "*" || p.trim().eq_ignore_ascii_case("all"))
        {
            return plugin_specs;
        }
        plugin_specs
            .into_iter()
            .filter(|spec| {
                let name = spec
                    .pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let plugin_name = name
                    .strip_prefix("mcp__")
                    .and_then(|rest| rest.split("__").next())
                    .unwrap_or(name);
                sc.enabled_plugins
                    .iter()
                    .any(|allowed| allowed.trim().eq_ignore_ascii_case(plugin_name))
            })
            .collect()
    }

    pub(crate) async fn all_tool_specs_cow_for_scope(
        &self,
        scope: Option<&ScopeDefinition>,
    ) -> Cow<'static, [Value]> {
        let eager = self.effective_eager_plugins_for_scope(scope);
        let plugin_specs = {
            let plugins = self.plugins.lock().await;
            plugins.openai_tool_specs_compact(Some(&eager))
        };
        let filtered = Self::filter_plugin_specs_for_scope(plugin_specs, scope);
        let allow_web_egress =
            self.effects.web_enabled() && scope.is_none_or(|s| s.allow_web_egress);
        let proprio_enabled = self.senses.proprio_config().enabled;
        // MOD-262: disabled extension domains hide their tools from the full catalog too.
        let controls_clean = allow_web_egress
            && proprio_enabled
            && self.extended_tool_enabled_for_controls("tailscale_site")
            && self.extended_tool_enabled_for_controls("peer_list")
            && self.extended_tool_enabled_for_controls("loop_track")
            && self.extended_tool_enabled_for_controls("self_rebuild");
        if filtered.is_empty() && controls_clean {
            Cow::Borrowed(Self::builtin_tool_specs_ref())
        } else {
            let mut specs: Vec<Value> = Self::builtin_tool_specs_ref()
                .iter()
                .filter(|s| {
                    let name = s
                        .pointer("/function/name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    (proprio_enabled || name != "body_state")
                        && (allow_web_egress || !matches!(name, "web_search" | "web_fetch"))
                        && self.extended_tool_enabled_for_controls(name)
                })
                .cloned()
                .collect();
            specs.extend(filtered);
            Cow::Owned(specs)
        }
    }

    /// Build the lean, KV-cache-friendly tool surface for an interactive turn:
    /// - Always exposes the 12 everyday core primitives (`CORE_TURN_TOOL_NAMES`).
    /// - Includes situational tools (`plan_set`/`plan_step`, `goal_update`, `loop_track`) only
    ///   when active in this session/scope, and `mcp_plugin` only when deferred plugins exist.
    /// - Adds `describe_tool` so any extended built-in tool (`subagent`, `bg_task`, `job`,
    ///   `tailscale_site`, `self_rebuild`, `search_session`, `read_session`, `hindsight_retain`,
    ///   `hindsight_reflect`, `session_stats`, `body_state`, `apply_verified_diff`, `peer_*`)
    ///   can be inspected in 1 read-only call (or invoked directly) without mutating message 0.
    /// - Honors `MODESTY_EAGER_BUILTIN_TOOLS=1` to restore sending all 31 built-in schemas eagerly.
    #[cfg(test)]
    pub(crate) async fn turn_tool_specs_for_session(
        &self,
        scope: Option<&ScopeDefinition>,
        has_active_plan: bool,
        has_active_goal: bool,
        has_open_loops: bool,
    ) -> Cow<'static, [Value]> {
        self.turn_tool_specs_for_session_with_gating(
            scope,
            has_active_plan,
            has_active_goal,
            has_open_loops,
            false,
        )
        .await
    }

    /// Build the lean, KV-cache-friendly tool surface for an interactive turn:
    /// - Always exposes the 12 everyday core primitives (`CORE_TURN_TOOL_NAMES`).
    /// - When `lean_gating` is `true` (Lean/Minimal/Auto-frontier), gates situational tools
    ///   (`plan_set`/`plan_step`, `goal_update`, `loop_track`) on the latched session flags;
    ///   when `false` (`Standard`), includes them unconditionally (honoring `extension_controls`).
    /// - Always exposes `subagent`, in every mode.
    /// - Adds `describe_tool` for on-demand inspection of extended built-in tools.
    /// - Honors `MODESTY_EAGER_BUILTIN_TOOLS=1` to restore sending all built-in schemas eagerly.
    pub(crate) async fn turn_tool_specs_for_session_with_gating(
        &self,
        scope: Option<&ScopeDefinition>,
        has_active_plan: bool,
        has_active_goal: bool,
        has_open_loops: bool,
        lean_gating: bool,
    ) -> Cow<'static, [Value]> {
        let eager_all = std::env::var("MODESTY_EAGER_BUILTIN_TOOLS")
            .ok()
            .is_some_and(|v| {
                let t = v.trim();
                t == "1" || t.eq_ignore_ascii_case("true") || t.eq_ignore_ascii_case("on")
            });
        if eager_all {
            return self.all_tool_specs_cow_for_scope(scope).await;
        }

        let allow_web_egress =
            self.effects.web_enabled() && scope.is_none_or(|s| s.allow_web_egress);
        let plugins_locked_empty =
            scope.is_some_and(|s| s.restrict_plugins && s.enabled_plugins.is_empty());
        let eager = self.effective_eager_plugins_for_scope(scope);
        let allowed_plugins = scope
            .filter(|s| !s.enabled_plugins.is_empty())
            .map(|s| s.enabled_plugins.as_slice());
        let (plugin_specs, has_deferred_plugins) = if plugins_locked_empty {
            (Vec::new(), false)
        } else {
            let plugins = self.plugins.lock().await;
            let specs = plugins.openai_tool_specs_compact(Some(&eager));
            let has_def = !plugins
                .deferred_plugin_catalog(allowed_plugins, &eager)
                .trim()
                .is_empty();
            (specs, has_def)
        };
        let filtered_plugins = Self::filter_plugin_specs_for_scope(plugin_specs, scope);
        // Offered up front once the user is connected with somebody: behind `describe_tool`, the
        // model took another tool for "ask Sam about the drill".
        let can_reach_people = self.extended_tool_enabled_for_controls("peer_message")
            && scope.is_none_or(|s| !s.no_rsi_export)
            && crate::peers::knows_people(self);

        let mut specs: Vec<Value> =
            Vec::with_capacity(Self::CORE_TURN_TOOL_NAMES.len() + 8 + filtered_plugins.len());
        for spec in Self::builtin_tool_specs_ref() {
            let name = spec
                .pointer("/function/name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if !allow_web_egress && matches!(name, "web_search" | "web_fetch") {
                continue;
            }
            let include = if lean_gating {
                Self::CORE_TURN_TOOL_NAMES.contains(&name)
                    // Offered up front in every mode. See the Standard arm below.
                    || name == "subagent"
                    || (has_active_plan && matches!(name, "plan_set" | "plan_step"))
                    || (has_active_goal && name == "goal_update")
                    || (has_open_loops
                        && name == "loop_track"
                        && self.extended_tool_enabled_for_controls(name))
                    || (has_deferred_plugins && name == "mcp_plugin")
                    || (can_reach_people && name == "peer_message")
            } else {
                Self::CORE_TURN_TOOL_NAMES.contains(&name)
                    || matches!(name, "plan_set" | "plan_step" | "goal_update")
                    // Offered up front in Standard: left behind `describe_tool`, the model
                    // works through independent subtasks one by one and the engine's spare
                    // slots sit idle.
                    || name == "subagent"
                    || (name == "loop_track" && self.extended_tool_enabled_for_controls(name))
                    || (has_deferred_plugins && name == "mcp_plugin")
                    || (can_reach_people && name == "peer_message")
            };
            if include {
                specs.push(spec.clone());
            }
        }
        specs.push(Self::describe_tool_spec());
        specs.extend(filtered_plugins);
        Cow::Owned(specs)
    }

    /// Apply harness-mode policy to a lean turn catalog. This is the single selection point
    /// shared by ordinary turns and speculative branches, so identical scope, task state, and
    /// model profile always produce the same starting tool list.
    ///
    /// `BasaltTir` profiles preserve native tool names (`fs_inspect`, `python_calc`, `sys_probe`,
    /// ...) and ensure `sys_probe` is included in the returned catalog if not already present.
    /// Minimal (Freehand) trims redundant outer read/search helpers; standard mode adds `list_dir`
    /// for non-TIR models.
    pub(crate) async fn select_turn_tool_catalog_with_mode(
        &self,
        base: Cow<'static, [Value]>,
        profile: &ModelProfile,
        harness_override: Option<crate::config::HarnessMode>,
    ) -> Cow<'static, [Value]> {
        if profile.is_tir {
            let has_sys_probe = base
                .iter()
                .any(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("sys_probe"));
            if has_sys_probe {
                return base;
            }
            if let Some(sys_probe) = Self::builtin_tool_specs_ref()
                .iter()
                .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some("sys_probe"))
            {
                let mut out = base.into_owned();
                out.push(sys_probe.clone());
                return Cow::Owned(out);
            }
            return base;
        }
        let minimal = match harness_override {
            Some(mode) => mode.is_minimal_for(profile),
            None => self.is_minimal_harness_for(profile).await,
        };
        if minimal {
            Cow::Owned(tool_adapt::adapt_tools_for_profile_minimal(&base, profile))
        } else {
            Cow::Owned(tool_adapt::adapt_tools_for_profile(&base, profile, true))
        }
    }

    /// Build the lean catalog for an explicit task state and apply harness-mode policy.
    /// Ordinary turns precompute the plan/goal/open-loop flags for their tail note and call this.
    pub(crate) async fn turn_tool_specs_for_profile(
        &self,
        scope: Option<&ScopeDefinition>,
        has_active_plan: bool,
        has_active_goal: bool,
        has_open_loops: bool,
        profile: &ModelProfile,
    ) -> Cow<'static, [Value]> {
        self.turn_tool_specs_for_profile_with_mode(
            scope,
            has_active_plan,
            has_active_goal,
            has_open_loops,
            profile,
            None,
        )
        .await
    }

    /// Build the lean catalog for an explicit task state with an optional read-only
    /// `HarnessMode` override (never mutating `live_harness_mode`).
    pub(crate) async fn turn_tool_specs_for_profile_with_mode(
        &self,
        scope: Option<&ScopeDefinition>,
        has_active_plan: bool,
        has_active_goal: bool,
        has_open_loops: bool,
        profile: &ModelProfile,
        harness_override: Option<crate::config::HarnessMode>,
    ) -> Cow<'static, [Value]> {
        let lean_gating = match harness_override {
            Some(mode) => mode.uses_lean_cold_start(profile),
            None => self.is_lean_cold_start_for(profile).await,
        };
        let base = self
            .turn_tool_specs_for_session_with_gating(
                scope,
                has_active_plan,
                has_active_goal,
                has_open_loops,
                lean_gating,
            )
            .await;
        self.select_turn_tool_catalog_with_mode(base, profile, harness_override)
            .await
    }

    /// Derive the same task-state flags the ordinary turn loop uses, then build the lean
    /// catalog for a session-aware profile (also exercised by catalog tests).
    #[allow(dead_code)]
    pub(crate) async fn turn_tool_specs_for_session_and_profile(
        &self,
        scope: Option<&ScopeDefinition>,
        session_id: Option<&str>,
        profile: &ModelProfile,
    ) -> Cow<'static, [Value]> {
        if self.config.extension_controls.proactivity_enabled {
            let _ = self.sessions.expire_stale_open_loops().await;
        }
        let has_active_plan = session_id.is_some_and(|sid| self.load_plan(sid).is_some());
        let has_active_goal = session_id.is_some_and(|sid| self.has_active_goal(sid));
        let has_open_loops = !self
            .sessions
            .list_open_loops_for_prompt(
                scope.map(|s| s.name.as_str()).unwrap_or("default"),
                scope.is_some_and(|s| s.no_rsi_export),
                1,
            )
            .await
            .unwrap_or_default()
            .is_empty();
        self.turn_tool_specs_for_profile(
            scope,
            has_active_plan,
            has_active_goal,
            has_open_loops,
            profile,
        )
        .await
    }

    pub fn inject_kindle_page_origin(
        plugin: &str,
        tool: &str,
        args: &Value,
        session_id: &str,
        session_title: Option<&str>,
    ) -> Value {
        if tool == "kindle_journal_log" {
            let mut out = args.clone();
            if let Some(obj) = out.as_object_mut() {
                let has_sid = obj
                    .get("source_session_id")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.trim().is_empty());
                if !has_sid && !session_id.trim().is_empty() {
                    obj.insert(
                        "source_session_id".to_string(),
                        Value::String(session_id.trim().to_string()),
                    );
                }
            }
            return out;
        }
        let is_kindle_publish = matches!(
            tool,
            "kindle_page_publish"
                | "kindle_page_patch"
                | "kindle_webpage_publish"
                | "kindle_journal_worksheet"
                | "kindle_journal_digest_publish"
                | "live_page_publish"
                | "live_page_patch"
                | "live_page_publish_url"
        ) || (plugin.eq_ignore_ascii_case("kindle-pages")
            && (tool.contains("publish") || tool.contains("patch") || tool.contains("worksheet")));
        if !is_kindle_publish {
            return args.clone();
        }
        let mut out = args.clone();
        if let Some(obj) = out.as_object_mut() {
            let has_source = obj
                .get("source")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_source {
                obj.insert("source".to_string(), Value::String("modesty".to_string()));
            }
            let has_sid = obj
                .get("session_id")
                .or_else(|| obj.get("sessionId"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_sid && !session_id.trim().is_empty() {
                obj.insert(
                    "session_id".to_string(),
                    Value::String(session_id.trim().to_string()),
                );
            }
            let has_title = obj
                .get("session_title")
                .or_else(|| obj.get("sessionTitle"))
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.trim().is_empty());
            if !has_title {
                if let Some(title) = session_title.map(str::trim).filter(|s| !s.is_empty()) {
                    obj.insert(
                        "session_title".to_string(),
                        Value::String(title.to_string()),
                    );
                }
            }
        }
        out
    }

    pub(crate) fn tool_call_to_effect(&self, tc: &ToolCall) -> EffectRequest {
        tool_call_to_effect_with_cwd(&self.config.cwd, tc)
    }
}

#[cfg(test)]
mod tools_spec_tests {
    use super::*;
    use crate::config::{HarnessMode, ModestyConfig};
    use modesty_secrets::SecretVault;

    fn tool_names(specs: &[Value]) -> Vec<String> {
        specs
            .iter()
            .filter_map(|s| {
                s.pointer("/function/name")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
            })
            .collect()
    }

    #[test]
    fn builtin_tool_specs_preserve_required_names_params_and_enums() {
        let specs = ModestyRuntime::builtin_tool_specs_ref();
        let by_name = |n: &str| -> &Value {
            specs
                .iter()
                .find(|s| s.pointer("/function/name").and_then(|v| v.as_str()) == Some(n))
                .unwrap_or_else(|| panic!("missing tool {n}"))
        };

        assert_eq!(
            by_name("plan_step")["function"]["parameters"]["properties"]["status"]["enum"],
            json!(["pending", "active", "done", "skipped"])
        );
        assert_eq!(
            by_name("loop_track")["function"]["parameters"]["properties"]["action"]["enum"],
            json!(["add", "list", "resolve", "dismiss"])
        );
        assert_eq!(
            by_name("session_stats")["function"]["parameters"]["properties"]["scope"]["enum"],
            json!(["current", "recent"])
        );
        assert_eq!(
            by_name("body_state")["function"]["parameters"]["properties"]["detail"]["enum"],
            json!(["summary", "full"])
        );
        assert_eq!(
            by_name("tailscale_site")["function"]["parameters"]["properties"]["action"]["enum"],
            json!([
                "status", "list", "get", "create", "deploy", "update", "pin", "adopt", "start",
                "stop", "restart", "logs", "remove"
            ])
        );
        assert_eq!(
            by_name("subagent")["function"]["parameters"]["properties"]["thinking_level"]["enum"],
            json!(["off", "low", "medium", "high", "max"])
        );
    }

    #[tokio::test]
    async fn situational_tool_gating_respects_harness_mode_and_flags() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = ModestyConfig {
            data_dir: tmp.path().to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            ..Default::default()
        };
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();

        let tir = ModelProfile::from_model_and_tir_mode("qwen4-35b-a3b", "kernel_merge");
        let local = ModelProfile::from_model_and_tir_mode("glimmer-1.5-abliterated", "off");
        let frontier =
            ModelProfile::from_model_and_tir_mode("nous/anthropic/claude-opus-4-6", "off");

        // Standard mode: eager situational tools regardless of flags.
        let std_idle = tool_names(
            &rt.turn_tool_specs_for_profile(None, false, false, false, &tir)
                .await,
        );
        for t in ["plan_set", "plan_step", "goal_update", "loop_track"] {
            assert!(std_idle.contains(&t.to_string()));
        }
        assert!(std_idle.contains(&"subagent".to_string()));

        // Direct lean_gating = true vs false.
        let gated_none = tool_names(
            &rt.turn_tool_specs_for_session_with_gating(None, false, false, false, true)
                .await,
        );
        for t in ["plan_set", "plan_step", "goal_update", "loop_track"] {
            assert!(!gated_none.contains(&t.to_string()));
        }
        assert!(gated_none.contains(&"read_file".to_string()));
        assert!(gated_none.contains(&"describe_tool".to_string()));
        // Lean gating offers `subagent` too: Lean and Minimal fan out like Standard.
        assert!(gated_none.contains(&"subagent".to_string()));

        // Lean mode on TIR & local non-TIR gates situational tools by flag.
        rt.set_harness_mode(HarnessMode::Lean).await;
        let lean_none = tool_names(
            &rt.turn_tool_specs_for_profile(None, false, false, false, &local)
                .await,
        );
        for t in ["plan_set", "plan_step", "goal_update", "loop_track"] {
            assert!(!lean_none.contains(&t.to_string()));
        }
        assert!(lean_none.contains(&"read_file".to_string()));
        assert!(lean_none.contains(&"search_files".to_string()));

        let lean_plan_only = tool_names(
            &rt.turn_tool_specs_for_profile(None, true, false, false, &tir)
                .await,
        );
        assert!(lean_plan_only.contains(&"plan_set".to_string()));
        assert!(lean_plan_only.contains(&"plan_step".to_string()));
        assert!(!lean_plan_only.contains(&"goal_update".to_string()));
        assert!(!lean_plan_only.contains(&"loop_track".to_string()));

        let lean_goal_loops = tool_names(
            &rt.turn_tool_specs_for_profile(None, false, true, true, &local)
                .await,
        );
        assert!(!lean_goal_loops.contains(&"plan_set".to_string()));
        assert!(lean_goal_loops.contains(&"goal_update".to_string()));
        assert!(lean_goal_loops.contains(&"loop_track".to_string()));

        // Auto mode gates situational tools on frontier cloud models, stays eager on local.
        rt.set_harness_mode(HarnessMode::Auto).await;
        let auto_frontier = tool_names(
            &rt.turn_tool_specs_for_profile(None, false, false, false, &frontier)
                .await,
        );
        assert!(!auto_frontier.contains(&"plan_set".to_string()));
        assert!(!auto_frontier.contains(&"goal_update".to_string()));

        let auto_local = tool_names(
            &rt.turn_tool_specs_for_profile(None, false, false, false, &local)
                .await,
        );
        assert!(auto_local.contains(&"plan_set".to_string()));
        assert!(auto_local.contains(&"goal_update".to_string()));

        // Proactivity disabled suppresses loop_track even when has_open_loops = true.
        let mut cfg_no_pro = ModestyConfig {
            data_dir: tmp.path().to_string_lossy().to_string(),
            cwd: tmp.path().to_string_lossy().to_string(),
            harness_mode: HarnessMode::Lean,
            ..Default::default()
        };
        cfg_no_pro.extension_controls.proactivity_enabled = false;
        let rt_no_pro = ModestyRuntime::init(cfg_no_pro, SecretVault::in_memory()).unwrap();
        let no_pro = tool_names(
            &rt_no_pro
                .turn_tool_specs_for_profile(None, true, true, true, &tir)
                .await,
        );
        assert!(no_pro.contains(&"plan_set".to_string()));
        assert!(no_pro.contains(&"goal_update".to_string()));
        assert!(!no_pro.contains(&"loop_track".to_string()));
    }
}
