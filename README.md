# Oxide

Oxide is a native Rust IDE for working with local coding agents through Agent Client Protocol v1. It brings an editor, Git review, interactive PTYs, and agent conversations into one window.

## Build and run on Linux

Install Rust 1.100.1 or a newer stable release. On Ubuntu, install the build tools and desktop libraries, plus Git and ripgrep.

```sh
sudo apt-get install build-essential pkg-config libgl1-mesa-dev libegl1-mesa-dev \
  libxkbcommon-dev libx11-dev libwayland-dev git ripgrep
./scripts/build.sh
./scripts/run.sh /path/to/project
```

Run without a path to reopen the most recent workspace or select a folder. Native folder and image pickers use the desktop's XDG portal. Linux also needs an X11 or Wayland session and working OpenGL drivers. The IDE requires no browser runtime or JavaScript tooling. Individual agents may have additional dependencies.

`./scripts/package.sh` uses jq to collect dependency notices and produces a stripped Linux release tarball and checksum under `dist/`. Package on the oldest Linux distribution you intend to support, since the executable links against system libraries. Ubuntu 24.04 is the CI build target.

## Workflow

1. Open a workspace and select **Workspace Trust** in the status bar when you are ready to run agents there.
2. Choose a local agent and select **+ New**. Use the agent's sign-in controls or follow the provider's documented terminal flow. Oxide launches an agent when you start or restore a conversation.
3. Enter a prompt. Use **Attach** for the active file, selected editor text, or a compatible image. Type `@` to find and explicitly attach a workspace file. Type `/` for commands the agent advertises.
4. Review agent permission choices and requested terminal commands. Use **Review workspace diff** for the Git working tree and **Changes made through Oxide** for reversible client-mediated edits.
5. Select **History** to reopen a conversation. When the agent supports history loading, Oxide reloads the native transcript. The local transcript cache is available when restoration is unsupported.

| Shortcut | Action |
| --- | --- |
| Ctrl+O | Open a workspace folder |
| Ctrl+P | Quick Open |
| Ctrl+S / Ctrl+Shift+S | Save / Save All |
| Ctrl+F / Ctrl+Shift+F | Find and replace / search the workspace |
| Ctrl+G | Go to line |
| Ctrl+Tab / Ctrl+W | Cycle / close editor tabs |
| Ctrl+` / Ctrl+Shift+` | Toggle / create a terminal |
| Ctrl+Shift+A | Show and focus the assistant |
| Ctrl+Enter | Send a prompt |

Right-click an Explorer item to create, rename, move, delete, or copy its path. Use **Source Control** to review diffs, stage, unstage, commit, switch local branches, pull with fast-forward only, or push. For remotes that need interactive authentication, sign in through your normal Git credential helper or terminal.

Oxide automatically reloads saved buffers that change on disk. If a file also has unsaved changes, use the conflict controls to compare and choose the version to keep. Files above 384 KiB and files with exceptionally long lines open in read-only preview up to 1 MiB. Use the terminal for files over that limit.

## Agents and settings

The built-in profiles start `codex-acp`, `claude-agent-acp`, `gemini --acp`, `grok agent stdio`, and `opencode acp`. Install the agents you want through their official distribution channels. See the [agent compatibility matrix](docs/agent-compatibility.md) for install commands, authentication, and verification status.

**View → Diagnostics** shows the locations of configuration and state. Copy [config.example.toml](config.example.toml) to the displayed configuration path to override a built-in profile or add a custom one. Restart Oxide after editing the configuration. Use `env_from` for provider secrets. The shell and idle disconnect interval are configurable there.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

Default tests use a deterministic local ACP executable. For opt-in live tests, see [agent compatibility](docs/agent-compatibility.md). The [architecture](docs/architecture.md), [security and authentication](docs/security.md), and [Linux performance measurements](docs/performance.md) describe the implementation and verification limits.
