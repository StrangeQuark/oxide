# Oxide

Oxide is a native Rust IDE for working with Codex App Server and local Agent Client Protocol v1 agents. It brings an editor, Git review, interactive PTYs, and agent conversations into one window.

## Build and run on Linux

Install Rust 1.100.1 or a newer stable release. On Ubuntu, install the build tools and desktop libraries, plus Git and ripgrep.

```sh
sudo apt-get install build-essential pkg-config libgl1-mesa-dev libegl1-mesa-dev \
  libxkbcommon-dev libx11-dev libwayland-dev git ripgrep
./scripts/build.sh
./scripts/run.sh /path/to/project
```

Run without a path to reopen the most recent workspace or select a folder. Native folder and image pickers use the desktop's XDG portal. Linux also needs an X11 or Wayland session and working OpenGL drivers. Browser sign-in uses your default browser through `xdg-open` (provided by `xdg-utils` on Ubuntu). The IDE requires no bundled browser runtime or JavaScript tooling.

`./scripts/package.sh` uses jq to collect dependency notices and produces a stripped Linux release tarball and checksum under `dist/`. Package on the oldest Linux distribution you intend to support, since the executable links against system libraries. Ubuntu 24.04 is the CI build target.

Published Linux x86-64 releases include a `.deb`, a `.tar.gz`, and an AppImage with SHA-256 checksums. Install the `.deb` with `sudo apt install ./oxide_<version>_amd64.deb`, extract the tarball and run `oxide`, or make the AppImage executable and run it. On systems with FUSE disabled, launch the AppImage with `--appimage-extract-and-run`. The portable formats use the host's desktop libraries and tools described above.

Oxide checks for newer stable releases at startup. **Yes** downloads and verifies the update. For a `.deb` install, Oxide asks for administrator approval through `pkexec`. For an AppImage or extracted tarball, Oxide replaces the AppImage or executable in place. Restart when you're ready to use the new version. Source builds open the release page. **No** dismisses the prompt until the next launch. **No - Don’t Ask Again** turns off the check, which you can re-enable under **View → Check for Oxide Updates at Startup**. Portable installations need `curl`, CA certificates, and `sha256sum` for updates. Tarball updates also need `tar` and `gzip`.

## Workflow

1. Open a workspace and select **Workspace Trust** in the status bar when you are ready to run agents there.
2. Open **View → Agents** and select **Install…** for the agent you want. For Codex, select **Sign in with ChatGPT** in the Assistant and finish in your browser. Oxide shows the composer once Codex confirms your account and loads models. Select **Sign out** next to **History** to sign out of native Codex. Other agents have their own sign-in methods.
3. Pick one of the five recent conversations, select **+ New** to open a blank conversation, or press **Enter** in the composer to start and send in one step. Paste a screenshot into the focused composer with **Ctrl+V**, including before the first native Codex message. Click a thumbnail to preview it, or click its × button to remove it. Use **+** for the active file, selected editor text, or a PNG/JPEG. ACP agents must advertise image support. You can attach up to five items per prompt. Pasted images larger than 4096 pixels on either axis are scaled down, and images exceeding 2 MiB after PNG encoding are converted to JPEG. ACP images must total at most 2 MiB. Type `@` to find and explicitly attach a workspace file. Type `/` for commands the agent advertises. Use **Stop** to interrupt a running turn.
4. Review agent permission choices and requested terminal commands. Use **View changes** under a reply to inspect its file diffs. Client-mediated edits can be undone from that view. **Source Control** shows the Git working tree.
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
| Enter | Send a prompt while the composer is focused |
| Shift+Enter | Add a line to the prompt |

Right-click an Explorer item to create, rename, move, delete, or copy its path. Use **Source Control** to review diffs, stage, unstage, commit, switch local branches, pull with fast-forward only, or push. For remotes that need interactive authentication, sign in through your normal Git credential helper or terminal.

Oxide automatically reloads saved buffers that change on disk. If a file also has unsaved changes, use the conflict controls to compare and choose the version to keep. You can edit UTF-8 files up to 16 MiB. For larger buffers and long lines, Oxide draws only the visible part of the file.

Oxide keeps local recovery copies of unsaved editor changes while you work. When you reopen a workspace after quitting or a crash, use **Recover unsaved work** to compare, restore to a tab, or discard a copy. You can reopen this dialog from the **File** menu. If the disk version changed while you were away, **Save a copy…** preserves the editor version at a separate path.

## Agents and settings

On Linux x86-64, **View → Agents** downloads and verifies the selected integration from its official distribution source. You can keep multiple integrations installed. From that dialog, disconnect an agent before selecting **Remove…** or **Update…**. Downloads live in the `agents` subdirectory of Oxide's state directory. Native Codex uses a separate sign-in for Oxide whether its executable is installed through Oxide or already available locally. Removal preserves your provider login and conversation history.

At startup, Oxide checks for newer stable releases of installed managed agents in the background. Select **Upgrade** in the popup to download and install an update. Choose **Later** to find it again under **View → Agents**.

For managed downloads on Ubuntu, install `curl`, `tar`, `gzip`, `xz-utils`, `zstd`, and `coreutils`. The base release contains no agent executables. Only the managed Gemini package installs a private Node runtime, which is removed with Gemini. A local executable or a custom profile also works. See the [agent compatibility matrix](docs/agent-compatibility.md).

**View → Diagnostics** shows the locations of configuration and state. Copy [config.example.toml](config.example.toml) to the displayed configuration path to override a built-in profile or add a custom one. Restart Oxide after editing the configuration. Use `env_from` for provider secrets. The shell and idle disconnect interval are configurable there.

## Development

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
```

Default tests use deterministic local agent fixtures. For opt-in live tests, see [agent compatibility](docs/agent-compatibility.md). The [architecture](docs/architecture.md), [security and authentication](docs/security.md), and [Linux performance measurements](docs/performance.md) describe the implementation and verification limits.

### Publishing a release

Set `[package].version` in `Cargo.toml` to trigger a release. Run `cargo check` locally to refresh `Cargo.lock`. For version-only bumps, CI can sync the workspace package's lockfile entry before running Cargo with `--locked`. Pull requests run the Rust tests and exercise the release binary on X11. When a new version reaches `main`, CI reuses a passing same-repository PR build if it tested the same Git tree. Otherwise CI tests and builds the `main` checkout. CI then verifies all three packages and publishes `v<version>` on GitHub. The first release uses the version already in the manifest.

To build all formats locally, install `jq`, `curl`, `file`, `dpkg-dev`, `desktop-file-utils`, and `squashfs-tools`, then run `./scripts/package.sh --all`. Run `./scripts/test-linux-packages.sh dist <version>` to check the resulting packages.
