# Agent compatibility

Use **View → Agents** to install or connect to any of the built-in profiles. The Linux x86-64 catalog provides pinned downloads for initial installs. At startup, Oxide checks its managed installations against stable release metadata from GitHub Releases, npm, or the xAI download host. Oxide offers only updates with a matching package layout and a publisher checksum. The selected integration is downloaded directly from its source into Oxide's local state after approval. The sizes below describe the bundled catalog versions. [ACP registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json)

| Managed integration | Download | Installed | Sign-in and distribution |
| --- | ---: | ---: | --- |
| Codex App Server 0.179.0 | 110.2 MB | 383.2 MB | **Sign in with ChatGPT** launches the browser. [App Server](https://learn.chatgpt.com/docs/app-server), [GitHub release](https://github.com/openai/codex/releases/tag/rust-v0.179.0) |
| Claude Code ACP 0.118.1 | 208.9 MB | 425.9 MB | Use the provider's advertised methods, including Claude Code authentication when applicable. [GitHub release](https://github.com/agentclientprotocol/claude-agent-acp/releases/tag/v0.118.1), [Anthropic terms](https://code.claude.com/docs/en/legal-and-compliance) |
| Gemini CLI 0.74.1 | 57.4 MB | 249.5 MB | Includes Node 24.24.0 and PTY support. Select Gemini's advertised login, API key, or Vertex AI method. [npm package](https://www.npmjs.com/package/@google/gemini-cli/v/0.74.1), [Gemini authentication](https://geminicli.com/docs/get-started/authentication/) |
| Grok Build 2.0.25 | 165.4 MB | 339.8 MB | Use Grok's terminal browser or device sign-in, or `XAI_API_KEY`. [xAI distribution](https://storage.googleapis.com/grok-build-public-artifacts/cli/unified/install.sh), [Grok sign-in](https://docs.grok.com/build/overview) |
| OpenCode 2.6.5 | 129.9 MB | 271.2 MB | Sign in through OpenCode for your selected provider, or configure a local model. [GitHub release](https://github.com/anomalyco/opencode/releases/tag/v2.6.5), [OpenCode ACP](https://opencode.ai/docs/cli/acp/) |

Sizes use decimal MB and count file lengths. A configured override and existing ACP conversations keep their ACP path. Without a managed installation, Oxide can find `codex app-server`, `codex-acp`, `claude-agent-acp`, `gemini --acp`, `grok agent stdio`, and `opencode acp` on the local system as applicable. Configure `[[agents]]` to choose a different executable or customize the arguments, workspace-relative working directory, or environment references.

Existing managed Gemini installs can upgrade their private Node runtime through the startup prompt or **View → Agents**. If Gemini CLI is current, Oxide downloads only the runtime and keeps the installed CLI. [Node 24.24.0 security release](https://nodejs.org/en/blog/release/v24.24.0/)

Native Codex checks for a ChatGPT account and available models before showing conversation controls. This check is separate from conversations and its process exits after checking or signing in. Its `CODEX_HOME` is `codex-home` under Oxide's state directory for both managed and locally available binaries. Configure a Codex ACP profile to use the adapter's other authentication methods. Native Codex supports new and resumed threads, streamed turns, model and effort choices, tool approvals, and interruption. Native slash-command discovery and provider-side deletion from the IDE are unavailable. The other built-in agents use ACP v1. Loading, resuming, listing, closing, and deleting depend on negotiated capabilities. ACP supports advertised settings, commands, forms, client filesystem and terminal calls, and streamed text, tools, and plans.

The Assistant uses the same connection panel for ACP agents and offers sign-out when the agent advertises it. Oxide checks account status when an ACP connection starts and uses the agent's advertised browser, terminal, or protocol sign-in method. The composer groups model, reasoning, and speed settings when the session provides them. Completed ACP file changes appear in the reply's change card after Oxide checks that the reported result matches the workspace.

### Slash commands

Oxide shows each connected ACP session's own commands and argument hints. Claude Code can advertise its skills and commands, Gemini CLI has an ACP command list that includes commands such as `/memory` and `/init`, Grok Build supplies its own list over ACP, and OpenCode can advertise `/compact` plus workspace commands and skills. [ACP command discovery](https://agentclientprotocol.com/protocol/v1/slash-commands) · [Claude Code commands](https://code.claude.com/docs/en/commands) · [Gemini CLI ACP commands](https://github.com/google-gemini/gemini-cli/blob/v0.74.1/packages/cli/src/acp/acpCommandHandler.ts) · [Grok Build commands](https://docs.grok.com/build/modes-and-commands) · [OpenCode ACP commands](https://opencode.ai/docs/cli/acp#commands)

Oxide also offers `/status`, `/ide-context`, and, where applicable, `/rename`, `/review`, `/model`, `/reasoning`, and `/fast`. `/fork` opens a new tab for the branch when the agent supports forking and reopening the session. Agent commands take precedence when names overlap. For example, use `/oxide:review` to review the Git diff when a workspace defines its own `/review`. For ACP agents, selecting a command fills in the prompt so you can add arguments before sending.

## Verification

By default `cargo test` runs local mock and workspace tests. The native Codex fixture exercises browser sign-in messages, thread replay, streaming, settings, approval, and interruption. On Linux x86-64, all five pinned official packages were downloaded, verified, installed, connected through stdio, and removed in disposable storage. A desktop smoke test installed Codex and OpenCode side by side, removed Codex while OpenCode stayed connected, and verified that native Codex hands its sign-in URL to the desktop browser launcher. Authentication with real accounts and billable turns are still unverified.

To repeat a managed installation and unsigned-in handshake, choose an ID from `codex`, `claude`, `gemini`, `grok`, or `opencode`.

```sh
OXIDE_VERIFY_MANAGED_AGENT=codex cargo test --locked --test managed_agents -- --ignored --nocapture
```

The existing opt-in smoke runner checks local ACP installations, including the older Codex ACP adapter. The script requires an explicit charge opt-in to send a real prompt.

```sh
./scripts/smoke-agent.sh codex handshake
OXIDE_LIVE_ALLOW_CHARGES=yes ./scripts/smoke-agent.sh codex prompt
OXIDE_LIVE_ALLOW_CHARGES=yes ./scripts/smoke-agent.sh codex edit
OXIDE_LIVE_ALLOW_CHARGES=yes ./scripts/smoke-agent.sh codex cancel
```

Replace `codex` with `claude`, `gemini`, `grok`, or `opencode`. The `edit` run uses a disposable `fixture.txt` by default. It shows approval requests and waits for a choice. Set `OXIDE_LIVE_CONFIG` to test an explicit configuration. For restoration, keep a disposable workspace containing `fixture.txt`, pass it through `OXIDE_LIVE_WORKSPACE`, record the session ID from a successful prompt, and rerun with `OXIDE_LIVE_RESTORE` set to that ID.

For each live pass, record the exact executable version and test native authentication, opening and restoring sessions, model and mode controls, streamed prompts, cancellation, a small file edit and command, and the approval behavior for the default mode. Use the desktop UI to verify form rendering, diff review, and terminal login when advertised.
