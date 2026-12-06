# Agent compatibility

The installation references below come from the official registry and provider documentation. Oxide runs existing executables. Registry package versions are guidance for installation and are independent of the versions verified locally. [ACP registry](https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json)

| Agent and command | Install and sign in | Local verification |
| --- | --- | --- |
| Codex · `codex-acp` | `npm install -g @agentclientprotocol/codex-acp@2.13.0`. Use the ChatGPT flow advertised by the adapter or export `CODEX_API_KEY` / `OPENAI_API_KEY` for the API key method. [Codex adapter](https://github.com/agentclientprotocol/codex-acp) | Profile configured. Executable and authenticated workflows unverified. |
| Claude Code · `claude-agent-acp` | `npm install -g @agentclientprotocol/claude-agent-acp@0.115.0`. Follow Anthropic's native login and licensing terms, or supply an authorized `ANTHROPIC_API_KEY` or supported provider configuration. [Claude adapter](https://github.com/agentclientprotocol/claude-agent-acp), [Anthropic terms](https://code.claude.com/docs/en/legal-and-compliance) | Profile configured. Executable and authenticated workflows unverified. |
| Gemini CLI · `gemini --acp` | `npm install -g @google/gemini-cli@0.72.0`. Use Gemini's advertised login, Gemini API key, or Vertex AI setup. [ACP mode](https://github.com/google-gemini/gemini-cli/blob/main/docs/cli/acp-mode.md), [Gemini authentication](https://geminicli.com/docs/get-started/authentication/) | Profile configured. Executable and authenticated workflows unverified. |
| Grok Build · `grok agent stdio` | Use the provider installer and `grok login` for browser login, `grok login --device-auth` for device login, or `XAI_API_KEY` for API key authentication. [Grok Build setup](https://docs.grok.com/build/overview), [Grok ACP command](https://docs.grok.com/build/cli/headless-scripting) | **Live handshake only** with installed `grok 0.2.106 (bde89716f6)` using a disposable provider home and no credentials. ACP v1 negotiation succeeded, one auth method was advertised, and the process closed. Prompts and authentication remain unverified. |
| OpenCode · `opencode acp` | Install OpenCode through its official distribution. Configure your provider or local model in OpenCode. Use `opencode auth login` or its advertised ACP terminal method. [OpenCode ACP](https://opencode.ai/docs/cli/acp/) | Profile configured. Executable and authenticated workflows unverified. |
| Custom ACP agent | Configure `[[agents]]` in `config.toml` with an executable, arguments, optional workspace-relative working directory and environment references. | Deterministic fixture exercised real stdio and the shared SDK client. |

Gemini and Grok built-in profiles use the native commands listed above. Codex App Server and provider-specific AI APIs are outside this implementation. ACP v1 loading, resuming, listing, closing and deleting depend on negotiated capabilities. Details differ by agent version. The UI supports the common lifecycle, select and boolean settings, legacy model and mode selectors, session and authentication form elicitation, ACP filesystem and terminal calls, and streamed text, tools and plans. Preview forks, child session controls, other request-scoped forms and URL elicitation, and vendor extensions remain unverified or unimplemented. Provider questions can differ from standard session forms.

## Verification

By default `cargo test` runs the local mock and workspace tests. Tests cover authentication-required responses, initialization, session lifecycle and replay, streaming, pressure on a slow reader, settings, permission choices, forms, client filesystem and terminal requests, output truncation, cancellation, malformed frames, unknown notifications, ownership, concurrent sessions, conflicts and process group cleanup. This is client coverage. Each external provider still needs its own authenticated pass.

The opt-in runner supports the same commands for all five profiles. Run handshake in a disposable home, then sign in using the official provider flow to verify the remaining features. The script never sends a real prompt without an explicit charge opt-in.

```sh
./scripts/smoke-agent.sh codex handshake
OXIDE_LIVE_ALLOW_CHARGES=yes ./scripts/smoke-agent.sh codex prompt
OXIDE_LIVE_ALLOW_CHARGES=yes ./scripts/smoke-agent.sh codex edit
OXIDE_LIVE_ALLOW_CHARGES=yes ./scripts/smoke-agent.sh codex cancel
```

Replace `codex` with `claude`, `gemini`, `grok`, or `opencode`. The `edit` run uses a disposable `fixture.txt` by default. It shows approval requests and waits for a choice. Set `OXIDE_LIVE_CONFIG` to test an explicit configuration. For restoration, keep a disposable workspace containing `fixture.txt`, pass it through `OXIDE_LIVE_WORKSPACE`, record the session ID from a successful prompt, and rerun with `OXIDE_LIVE_RESTORE` set to that ID.

For each live pass, record the exact executable version and test native authentication, opening and restoring sessions, model and mode controls, streamed prompts, cancellation, a small file edit and command, and the approval behavior for the default mode. Use the desktop UI to verify form rendering, diff review, and terminal login when advertised.
