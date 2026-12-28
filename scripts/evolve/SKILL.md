---
name: self-evolve
description: Change your own harness (the Modesty program) or engine (Barbatos) yourself. Edit in a separate worktree, check it, ask the user, switch gracefully, with automatic fallback. Use when asked to fix, improve or add something in Modesty or its engine, to restart or roll back a build, or to say which build is live.
---

# Change yourself, with a way back

`modesty-evolve` does the dangerous parts. You write the change, it proves it, the user decides.

| Part | What it is | Source |
| --- | --- | --- |
| harness | the Modesty program: chats, tools, prompts, gateway | Rust, map in `SELF_MAP.md` of the worktree |
| engine | Barbatos: runs the model on the GPU | Rust and CUDA |

## Steps

1. **Look first.** `modesty-evolve status` shows the live builds and open changes. A change that is
   already open for the same thing: continue it.
2. **Start.** `modesty-evolve new harness <short-name> --why "<one sentence for the user>"`
   (or `new engine ...`). It prints the worktree. It starts from the build that is really live.
3. **Reproduce the problem** before you change anything. Write down the command and its output.
4. **Edit only in that worktree.** Use absolute paths. Keep the change small. Add a test that fails
   without it. For a fast answer run one crate: `cargo test --offline -p modesty-core <test name>`
   in the worktree, with `timeout_secs` 1200.
5. **Check.** `modesty-evolve check <id> -m "<what and why>" --wait`, with `timeout_secs` 1800. It
   commits, runs all tests and builds. For the harness it also starts the build on a copy of the
   chats, runs a real turn with a tool, and makes sure that the old build still opens the data.
   If it says FAILED: read the log it names, fix the cause, check again. Never skip or weaken a test
   to get through.
6. **Ask and switch.** If you did not write the change in this chat, read its diff first and tell the
   user what it does. Call the tool `self_rebuild` with `change: "<id>"`. The user sees what was
   checked and decides. Then **end your turn**: the switch waits until nothing runs, and your own
   turn counts. Do not wait or poll in the same turn.
7. **You are told in this chat** how it went. If it is live, repeat the command from step 3 and show
   the user both outputs. If it was taken back, the message says why. Start again at step 3.

## What happens by itself

- The switch waits for running turns, subagents and background tasks, for 20 minutes at most.
- An engine build first runs beside the live engine. If it fails there, live is not touched.
- After the switch: right build, healthy, right answer. Then 10 minutes of watching. A crash,
  silence or a wrong build puts the old one back, also after a power cut.
- To take back a build that passed but is bad: `self_rebuild` with `rollback: "harness"` or
  `"engine"`. The user can do the same in a terminal, without you: `modesty-evolve rollback harness`.

## Rules

- Never edit `~/modesty` or `~/barbatos`, or the worktree of another change. Commits in `~/modesty`
  on onyx are pushed to GitHub by a timer.
- Never push an engine branch: Barbatos branches are public. Push a harness branch or open a pull
  request only when the user asks.
- Never restart, stop or replace `modesty.service` or `glimmer-chat.service` with `systemctl` or
  `cp`. That has no way back.
- Never weaken the deny patterns, secret redaction, scope isolation or the audit log. A change that
  touches that code is marked for the user. Say yourself what it does.
- Changes to `scripts/evolve/` never go live through a switch. The user installs them with
  `scripts/evolve/install.sh`, after `python3 scripts/evolve/drill.py` has passed.
- Files in `desktop/` are not installed by a switch. They go live when their pull request is merged.
- Settings, skills, prompts in `~/.modesty` and plugins are not part of a build. Change them
  directly, with a backup, and skip all of this.
- Say what you measured. "It should work" is not a result.
