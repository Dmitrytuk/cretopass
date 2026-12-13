# cretopass

Rust ratatui-based TUI app with a custom tree data structure (not file-system), vim-style navigation, search/filter, and edit/add forms. In-memory editing with atomic autosave to an age-encrypted file.

## Coding Conventions

Read the applicable doc before writing or modifying code in its area:

- Main coding rules at: `@docs/conventions/rust_coding_rules.md`
- Detailed rules how to use borrowing: `@docs/conventions/rust_ownership_rules.md`

## Workflow Rules

### Branch Rules
- Never commit directly to `master`.
- [Mandatory] Before start implementing a plan or edit files in any way,
  create dedicated git branch, and start working only after checkout to it.
- Work in a feature branch (`feat/...`, `fix/...`, `hotfix/...`, `refactor/...`), checkout on it before build.
- The `git-committer` subagent must verify the branch before committing.

### Workflow
1. Do one logical task. Follow the `Coding conventions`.
2. If one logical task is completed, then run subagent "git-committer".
3. Print subagent output.

### Commit Workflow
- If subagent "git-committer" fails do not perform commits.

### Roadmap Tracking
- Track progress through `roadmap-tracker` (in `.opencode/agents/`):
  - **After completing a task:** invoke with `task: <substring from roadmap line>,
    percent: <N>` (e.g. `task: crypt refactor, percent: 100`).
  - **When starting work on a task:** invoke with `task: <substring>,
    in_progress: true` — sets `#in_progress` and `25%`.
  - **At session start (no arguments):** invoke without arguments — tracker audits
    git log and proposes updates for any unreflected work.
  - Tracker manages `#in_progress`/`#done` tags automatically (`#in_progress` = 25%,
    mutually exclusive with `#done`; reaching 100% removes `#in_progress`).
  - Never edit `project-planning/project-roadmap.mw` by hand; always delegate to
    `roadmap-tracker`.
  - The roadmap is a **local working file**: `project-planning/` is gitignored and
    never committed. A fresh clone has none, so the tracker seeds it on first use
    (see `roadmap-tracker`), and roadmap edits stay out of review diffs.

### Learning & error accumulation
- The `lesson-logger` subagent in `.opencode/agents/` is the project's
  institutional memory. After any non-trivial error, unexpected behaviour, or
  hard-won fix, invoke it to record the lesson.
- Lessons live in `learning/YYYY-MM-DD-slug.md` with YAML frontmatter (tags,
  severity, status). The agent also maintains `learning/INDEX.md` — a taxonomy
  of patterns with cross-references.
- **Before starting work on a module or problem area**, read the relevant
  entries in `learning/` and `learning/INDEX.md`. Past errors on the same
  component are the cheapest form of prevention.
- **When reporting an incident**, the sub-agent deduplicates by similarity
  (same root cause → update existing entry, don't create a duplicate) and
  extracts the minimal reproducible trigger, the misdiagnosis (if any), the
  fix, and a prevention rule.
- **After lesson-logger completes**, invoke `lesson-executor` (in
  `.opencode/agents/`) to apply prevention items: `[doc:mutable]` → edit
  `docs/conventions/rust_coding_rules.md`, `[ci]`/`[adr]` → add to roadmap,
  `[doc:immutable]` → flag `docs/conventions/rust_ownership_rules.md`
  for review.

## Build & Run

```sh
cargo build                          # debug build
cargo run                            # launch TUI
cargo doc --open                     # generate and open API docs from doc comments
```

## Architecture

Architecture decisions are documented as ADRs. See the overview for the module
map and cross-module data flow.

- [0000 — Architecture overview](./docs/adr/0000-architecture-overview.md) — module map, data flow, design principles, dependencies
- [0001 — I/O gateway (`file_handling`)](./src/file_handling/docs/adr/0001-io-gateway.md) — filesystem access, atomic save, import/export
- [0002 — crypt](./src/crypt/docs/adr/0002-crypt.md) — age-based encryption/decryption
- [0003 — cursor](./src/cursor/docs/adr/0003-cursor.md) — UTF-8 byte-offset editing, TUI span helpers
- [0004 — theming](./src/theming/docs/adr/0004-theming.md) — keybinding dispatch, styles, icons, strings
- [0005 — tree](./src/tree/docs/adr/0005-tree-module.md) — Node model, TreeState, InputMode, event loop, rendering, autosave
- [0006 — vault](./src/vault/docs/adr/0006-vault-module.md) — Home screen, ActiveVaultState, configuration persistence
- [0007 — file_browser](./src/file_browser/docs/adr/0007-file-browser.md) — directory browser overlay
- [0008 — CLI lifecycle commands](./docs/adr/0008-cli-lifecycle-commands.md) — `remove` architecture, self-managed installs, detached helper (the `update` half was removed in ADR 0027)
- [0009 — CLI module](./src/cli/docs/adr/0009-cli-module.md) — `cli` module facade + sub-module layout (`detect`, `remove`)
- [0010 — Asynchronous tree autosave](./docs/adr/0010-async-tree-autosave.md) — background writer, latest-wins snapshots, bounded exit flush
- [0011 — Animated status spinner](./docs/adr/0011-animated-status-spinner.md) — busy glyph and title-bar status
- [0012 — Password generator](./docs/adr/0012-password-generator.md) — strict-leaf generator, `Ctrl+G` modal, symbol checklist, session settings
- [0013 — Login word generator](./docs/adr/0013-login-word-generator.md) — syllable-assembled `Login` words, type-dispatched `Ctrl+G`, coalescing undo
- [0014 — Unified status bar](./docs/adr/0014-status-bar-unification.md) — one renderer, `[MODE] hints`, cross-screen badge colour vocabulary
- [0015 — Default Dark colour scheme](./docs/adr/0015-default-dark-colour-scheme.md) — the single terminal-independent TrueColor palette, derived from the VS Code Astro Dark theme
- [0018 — App-owned background fill](./docs/adr/0018-app-owned-background-fill.md) — `paint_background` paints the `BASE_BG` canvas across every screen so the terminal background never shows, with `SURFACE` panels above or below it
- [0019 — Runtime colour-scheme switching](./docs/adr/0019-runtime-colour-scheme-switching.md) — a process-wide `Palette` cell swapped from the Home Configuration modal, replacing ADR 0015's compile-time-only scheme choice
- [0020 — Feedback and issue reporting](./docs/adr/0020-feedback-and-issue-reporting.md) — GitHub Issues as the single feedback channel, Private Vulnerability Reporting for security, and one set of link constants shared by the About overlay (`?`) and `--help`
- [0021 — Home modals report intents](./src/vault/docs/adr/0021-home-intent-contract.md) — Home modals are pure input returning a `HomeAction`; a single orchestrator performs the I/O and screen transitions
- [0022 — User-chosen export destination](./docs/adr/0022-user-chosen-export-destination.md) — the File Browser names where an export is written, in both the Home and Tree flows; the export never overwrites a secret file
- [0023 — Sharing a vault subtree](./docs/adr/0023-sharing-a-vault-subtree.md) — a share bundle: a re-encrypted node (with or without its children) or whole file plus a `HOW-TO-OPEN.txt` instruction, named by the File Browser and written atomically
- [0024 — Browsing never reads file contents](./docs/adr/0024-browsing-never-reads-file-contents.md) — name-only listing and background directory/disk loaders so a slow or hung filesystem cannot freeze the TUI
- [0025 — Clipboard gateway](./docs/adr/0025-clipboard-gateway.md) — `arboard` on every platform with a command-line helper fallback, a process-wide keep-alive handle, and an honest copy verdict
- [0026 — Deterministic mouse input](./docs/adr/0026-deterministic-mouse-input.md) — mouse capture owned by the app: a wheel tick is navigation, a click is hit-tested into the same `Action` its key produces
- [0027 — No in-app network access](./docs/adr/0027-no-in-app-network-access.md) — `cretopass update` removed: the binary makes no network requests, updating is out of process
- [0028 — Node id uniqueness](./docs/adr/0028-node-id-uniqueness.md) — a vault never holds two nodes with the same id: import remints all ids, load heals duplicates keep-first and notifies; the PWA will adopt the same heal
