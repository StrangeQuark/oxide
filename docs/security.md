# Security and authentication

## Workspace trust

Oxide requires a trust decision before launching a coding agent or running Git actions that can invoke hooks and filters. Trust is recorded by canonical workspace path in local state. Use **Workspace Trust** to revoke the decision and disconnect idle agent processes. External agents run under your operating-system account and their provider's sandbox and approval policies. The client-side checks apply to requests the agent asks Oxide to perform. Agent-side tools may have different access.

Oxide displays the permission options supplied by the agent and sends the chosen option ID. Separately, an ACP `terminal/create` call requires user approval of the executable, argument array, working directory, and environment overrides. Oxide uses argument arrays and does not interpolate commands into a shell. A command that explicitly invokes a shell is displayed as such.

Use the agent's advertised modes to choose the intended access. ACP profiles start with the agent's native defaults. Native Codex starts with workspace write access, sandboxed network access disabled, and on-request approval. The composer also offers **Read only** and **Full access**. Full access allows Codex to run commands with your operating-system account's file and network permissions without Codex approval prompts. You choose it explicitly for the current connection. Output content cannot start a command, fetch a remote image, install software, or change settings on its own. External HTTP(S) links require a separate confirmation, with the Codex sign-in URL handled by the explicit sign-in action.

## Files and processes

On Linux, client-mediated file access resolves relative to an open workspace descriptor using `openat2` with beneath and no-symlink constraints. Reads require regular UTF-8 files. Writes reject protected paths, existing symlinks, and unsaved buffers. They use a same-directory temporary file and atomic replacement. New files use a no-replace rename. Ordinary editor saves check the current disk text and preserve both versions when it changed. These constraints require a modern Linux kernel with `openat2`.

Oxide keeps a bounded before/after record for writes carried out through ACP. Reversal compares the current disk text to the recorded post-write text, rejects unsaved documents, and restores only the previous text. Git status includes all workspace modifications. Agent-supplied diff descriptions are separate from verified client-mediated writes. Concurrent independent processes can still change a workspace file during any filesystem operation.

Each agent process and each client-managed command owns a process group on Linux. Oxide cancels outstanding work, closes idle sessions when supported, and terminates its process groups on disconnect. Daemons that leave the group are outside that lifecycle. User shell terminals are separate from ACP commands and provider processes. Escape sequences in agent command output are displayed as inert text. Clipboard and URL behavior in the PTY is controlled by the desktop terminal UI.

Managed packages require an explicit install action. Oxide downloads pinned assets over HTTPS and checks their lengths and digests before extraction. Downloads use a staging directory inside Oxide's state directory, and the installer invokes the system utilities directly with an argument list. Opening a workspace or receiving agent output does not trigger a download.

## Credentials and local state

Use your provider's official login flow. **Sign in with ChatGPT** asks Codex App Server to initiate its browser flow. App Server handles the browser callback on loopback and tells Oxide when login completes. Oxide updates the Assistant and requests window focus. Account checks and login run without a conversation. With no trusted workspace, their working directory is Oxide's state directory. ACP authentication buttons send an advertised method ID to the agent. Standard terminal sign-in launches the configured executable in a separate PTY with the advertised additional arguments and environment overrides. The app reinitializes after a successful exit. Where the agent expects a provider login outside ACP, use the provider CLI in an interactive terminal.

The client forwards a small baseline environment and the selected profile's `env` and `env_from` entries. Use `env` for non-secret configuration and `env_from` to reference credentials already present in the environment from which you start Oxide. Some native credential stores are read by the external provider process under your user account. Oxide does not read those stores. For Claude, use Anthropic-authorized authentication and the unmodified Claude Code binary where applicable. Product or service integrations should use API keys or a supported cloud provider under Anthropic's terms. [Anthropic authentication and credential-use terms](https://code.claude.com/docs/en/legal-and-compliance)

Local JSON state contains recent workspaces, trust decisions, editor tabs, UI preferences, session IDs, and a bounded plain-text transcript cache. Images, raw tool payloads, client terminal output, and thoughts are kept out of the cache. Agent text and anything typed into a prompt can appear in the transcript, so keep credentials out of chat. Native Codex manages its credentials in the private `codex-home` directory under Oxide's state directory. Oxide handles the browser handoff and account status, while Codex handles the tokens. Runtime errors summarize redacted data, and raw stderr is discarded. Oxide has no telemetry. Provider-owned logging, network use, and session retention follow each provider's configuration.

The Assistant's **Sign out** action disconnects native Codex in the current Oxide window and asks App Server to sign out of the account stored in `codex-home`. It preserves installed agents and conversation history.

**View → Diagnostics** shows the state directory. Close Oxide before deleting `conversations.json` to clear the local transcript cache. Use the agent's native controls to delete provider-side history.
