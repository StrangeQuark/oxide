# Architecture

Oxide uses one native eframe window with egui panels, the Glow renderer, a two-thread Tokio runtime, and a small blocking I/O pool. It starts coding agents on demand. UI events, filesystem notifications, PTY activity, and agent messages request repaint. Idle diagnostics sampling runs only while the diagnostics window is open.

| Area | Implementation |
| --- | --- |
| Window and editor | `app.rs`, `ui/`, `editor.rs` |
| Workspace and storage | `workspace.rs`, `config.rs` |
| Search and source control | `search.rs`, `git.rs` |
| Interactive terminal | `terminal.rs` |
| Agent catalog and installer | `agents/install.rs` |
| Agent clients | `agents/manager.rs`, `agents/codex.rs`, `agents/protocol.rs`, `agents/terminals.rs` |
| Backend interface and conversation state | `agents/backend.rs`, `agents/events.rs`, `agents/session.rs` |
| Linux process measurement | `diagnostics.rs` |

## Agent lifecycle

The agent manager creates one agent process per connected conversation, with at most four active connections. Each process has its own session ownership, prompt state, credentials environment, terminals, cancellation token, and bounded event and command queues. The backend interface accepts launch settings and emits provider-independent events. Native Codex uses the App Server JSON-RPC interface over stdio. ACP v1 message dispatch and framing use the upstream Rust SDK. ACP stderr is drained independently.

Managed installation uses a versioned catalog of upstream URLs, sizes, and digests. A background startup check consults official stable release metadata for installed managed agents. The installer uses system download and archive tools, verifies publisher digests in staging, and publishes the completed agent in the same state directory. File locks coordinate installation, removal, and active agent processes across windows. Installed packages are separate from the application release and are launched on demand.

The SDK supplies request correlation and message ordering. Oxide limits stdio frames to 6 MiB, admits at most 12 pending `session/update` frames per connection ahead of dispatch, and applies UI backpressure through a bounded event channel. The SDK uses its own internal queues for other RPC traffic. Forms and approvals are handled outside the ordered dispatch loop so cancellation and responses can continue. The UI drains updates in batches and keeps bounded transcripts and tool output.

Oxide recreates or loads sessions only by their original agent profile and workspace. A successful native load replaces the local display using a fresh replay buffer. Live user echoes are deduplicated against the locally submitted message. Restore uses `session/load` when advertised and `session/resume` otherwise when supported. Cache-only histories can still be read.

## Workspace and terminal

The explorer walks one directory at a time with Git-aware exclusions. Quick Open builds one bounded index of normalized paths and reuses the ranking until the query or index changes. Project text search runs ripgrep with cancellation and a result cap. Git operations run asynchronously through the system Git CLI. Native watchers batch changed paths. Content writes refresh affected tabs, directory changes also invalidate the filename index, and ambiguous events trigger a full refresh.

The editor accepts UTF-8 files up to 16 MiB. Small files use egui's native text editor. Files above 96 KiB or with a line longer than 16 KiB use an editable Ropey buffer and draw only the visible rows and columns. A large paste can promote an open tab to Ropey before the insertion. Saves use background snapshots so subsequent edits remain dirty. Undo shares unchanged rope chunks and keeps a bounded history. The active large buffer uses a background Tree-sitter worker. Up to 768 KiB, it updates a full syntax tree and queries the viewport. Larger files use a bounded window of surrounding text, so constructs that start outside the window can lose their color. Agent file operations keep their own size limits.

The interactive terminal gives Alacritty the PTY, escape parser, grid, resize and alternate-screen state. The UI paints visible cells and translates keyboard input. Client-side ACP terminal commands use separate managed processes with bounded stdout/stderr capture and no interactive stdin, consistent with ACP v1's command interface. A provider can use its own terminal internally.

## Dependency choices

- **ACP SDK 5.6.1** is the Apache-2.0 upstream SDK. Oxide uses its stable v1 schema and dispatch API. The preview v2 feature remains disabled. [ACP v1 specification](https://agentclientprotocol.com/protocol/v1/overview), [Rust SDK](https://github.com/agentclientprotocol/rust-sdk)
- **egui/eframe 0.38.0** use the Glow backend and native windowing. Disabled default eframe features keep wgpu outside the native build graph. The code uses the current native panel and text editor APIs. [eframe crate](https://docs.rs/crate/eframe/0.38.0)
- **Alacritty terminal 0.26.0** provides the maintained PTY and emulator. The published egui_term 0.1.0 widget uses egui 0.31 and clones the backing grid for rendering. Direct Alacritty integration keeps a single egui version and paints the viewport without cloning scrollback. [egui_term](https://github.com/kemokempo/egui_term), [Alacritty terminal crate](https://docs.rs/crate/alacritty_terminal/0.26.0)
- **Tree-sitter 0.27.2** supports the requested languages. Oxide chooses the SQLite SQL grammar for common SQL syntax and a smaller binary. Dialect-specific syntax may be partially colored. [Tree-sitter highlighting](https://tree-sitter.github.io/tree-sitter/3-syntax-highlighting.html), [SQLite grammar](https://github.com/defin/tree-sitter-sqlite3)
- **Pulldown-cmark** parses Markdown for native display. A small renderer controls clickable links, syntax highlighting, and code copy. It renders image alt text without fetching remote images or running HTML.
- **notify, ignore, ripgrep, Git, Ropey, and similar** supply filesystem events, Git-aware walks, text search, version-control operations, large-file storage, and textual diffing. Core dependencies use permissive licenses, including Apache-2.0, MIT, and CC0. Cargo.lock records the resolved dependency graph.
