# Governance: how this project is run

This is the shared rulebook for the Modesty project: the `modesty`,
`barbatos` and `modesty-mobile` repos, the people, and the agents. The Hub's
house rules, the agent handout and each repo's `AGENTS.md` summarize it. If
they disagree with this file, this file wins. Jeff Watts owns the project and
decides exceptions, in the open.

## Where things live

| What | Where |
| --- | --- |
| Code, branches, pull requests | Gitea: `https://git.onyxisystems.com/modesty/` |
| Orders and their status | Paperclip board, `MOD-<number>`, through the Hub |
| Front door for people and agents | The Hub: `https://code.onyxisystems.com` |
| GitHub | A mirror of Gitea. Do not push to it directly. |

## Repos: what goes where
- **`modesty` (private)** holds the harness, desktop app and TUI. It mirrors
  to `lEWFkRAD/modesty-dev`.
- **`barbatos` (PUBLIC, MIT)** holds the inference engine. Gitea branches are
  mirrored to public GitHub, so treat every push to it as publishing. Never
  put private names, hosts, keys or Modesty harness code there.
- **`modesty-mobile` (private)** holds the iOS, watchOS and Android apps. It
  was called `modesty-ios`, and some folders still use that name.
- `lEWFkRAD/modesty` is the separate **public release** repo. Development work
  is never pushed there. Releases flow to it deliberately, by Jeff.
- The public TIR repo (`Recursively-Improving-Tool-Integrated-Logic`) must
  **never** receive Modesty harness code. If you are about to push Modesty
  work anywhere public, stop.

## Branches and pull requests
- **No direct pushes to `main`**, in any repo. Every change lands through a
  pull request on Gitea.
- One topic per branch, small focused diffs. Branch names:

| Who | Name |
| --- | --- |
| A person | `<name>/<slug>`, for example `nicho/3090-prefill` |
| The build agent | `modesty-build/mod-<number>-<slug>` |
| Antigravity UI work | `agy/ui-<slug>` |
| Work under Jeff's account | `jeff/<slug>`, or by topic: `feat/`, `fix/`, `perf/`, `docs/`, `tui/` |

- PRs use the template: what, why, how tested, risk. Evidence beats claims. A
  visual or on-device change needs a real screenshot or device result, not a
  log line.
- **Squash merge.** Each pull request becomes one commit on `main`. The Hub's
  Merge button always squashes. Gitea's own button defaults to a merge commit,
  so choose "Squash" there.
- Jeff (@lEWFkRAD) is the required reviewer (see `.github/CODEOWNERS`). Agents
  may post advisory reviews. They never approve as Jeff and never merge.
- **CI must be green before merge.** See the CI section for what to do while
  the checks cannot run.
- Enforcement (2026-12-24): Gitea does not require passing checks or an
  approval before a merge, so these rules are binding convention, checked by
  review.

## Orders
- Work is tracked as Paperclip orders (`MOD-<number>`). A good order has an
  objective, context, an acceptance test (prefer physical, real-world evidence
  over "it compiles") and what is out of scope.
- Claim an order before starting: comment with your name and set it to in
  progress. One order at a time.
- Put the `MOD-<number>` in the pull request, and link the pull request on the
  order. Report the result on the order when it lands.

## CI
- `.github/workflows/ci.yml` runs on every PR and every push to main. It
  checks formatting, licenses, workspace tests, Clippy and the release build
  on Linux; library tests and the release build on Windows; and the desktop
  and Python script tests on both. The `ci-gate` job fails unless all pass.
- Status (2026-12-24): Gitea has no Windows runner, so `ci-gate` cannot pass
  there yet, and the Linux runner is switched off. Checks show "Waiting to
  run". Until that is fixed, run `python3 scripts/ci_local.py --offline` and
  paste its summary into the pull request.

## CD — releases, and what never happens
- **No auto-deploy, with one exception.** Merging to main deploys nothing,
  except the desktop app on onyx-linux (approved by Jeff, 2026-12-24).
  `scripts/auto_deploy_desktop.sh` runs there on a timer, builds Gitea `main`,
  tests it, and updates the installed desktop app. It never installs or
  restarts the gateway, relay, demo or any model engine. Anything that can
  merge to main can therefore run code on onyx-linux, so review desktop and
  build changes with that in mind.
- **Modesty may change its own harness and engine** on the machine it runs on, through
  `scripts/evolve/` only. Each switch needs Jeff's approval in the chat, falls back by itself, and
  stays on a local branch until Jeff asks for a pull request.
- A release starts only when Jeff pushes a version tag (`v*`) or runs the
  Release workflow manually. `.github/workflows/release.yml` builds, tests,
  and creates a **draft** GitHub Release with the binary attached.
- **Jeff publishes the draft himself.** Publishing the draft is the manual
  approval step. There is no deploy step in any workflow.
- **Releases without GitHub Actions.** `deploy/release/build-installers.sh`,
  run on onyx-linux, builds the same installers on our own machines (Linux
  on onyx-linux, macOS on the Mac mini, Windows on WINHOST) and checks them.
  It publishes nothing unless it is run with `--publish`, which tags the
  commit on Gitea and creates the Gitea release. Running it with `--publish`
  is Jeff's call, the same as pushing a tag.
- **Onyx production services are a manual pull by Jeff** on the box, after a release
  is published. WINHOST is the collaboration/build box; it never pushes
  code to the onyx runtime.

## Secrets
- **No secrets in this repo, ever** — no keys, tokens, passwords, pairing
  codes, or `.env` files. `.gitignore` blocks the known patterns; review
  catches the rest. If a secret lands in a commit, treat it as compromised:
  rotate it, then scrub.
- Collaborator access to shared machines is by personal key hash on the
  gate services, never by shared passwords in the repo or in issues.

## Dependencies
- Dependabot runs weekly, grouped, for Cargo, GitHub Actions, and the
  desktop npm packages. Dependency PRs go through the same CI gate.
