# Ask about code from an ACP editor

`jewel-acp` is an optional [Agent Client Protocol](https://agentclientprotocol.com/) v1 stdio agent for text questions. It sends the text you select or type to a shared model through the Jewel gateway. Its requests use the budget of one Run. Answers appear in your editor. They do not change Run state, create reviews, approve a merge or edit files.

## Connect

1. Install the agent from a trusted Jewel checkout in a dedicated Python 3.11+ environment:

   ```sh
   python3 -m venv ~/.venvs/jewel-acp
   ~/.venvs/jewel-acp/bin/python -m pip install ./agent
   ```

   On Windows, use the environment's `Scripts` directory. Configure your editor's ACP client to launch the **absolute path** to that environment's `python` with the argument array `["-I", "-B", "-m", "jewel_agent.acp"]`. Isolated mode prevents the opened repository and `PYTHONPATH` from supplying Python modules. Use a trusted editor configuration outside the repository. Disable MCP, additional directories, automatic context attachments and custom system prompts for this connection.

2. Choose a Run and an authorized shared model from `GET /api/v1/runs/{run_id}/models`. Ask an administrator to issue a dedicated short-lived credential with `POST /api/v1/models/{model_id}/tokens`. Example body (substitute the Run UUID):

   ```json
   {"run_id":"<run UUID>","ttl_seconds":600,"input_budget":8192,"output_budget":1024,"requests_per_minute":6}
   ```

   Keep the returned `token_id` for revocation. The one-time `token` can spend the specified Run's budget directly through the gateway. Give it only to a trusted client. Personal allocations cannot issue these credentials. See [spending limits](API.md#gateway-spending-limits) for reservation and charging rules.

3. Use the editor's protected process environment or a trusted launcher to supply the four variables below. Keep the token out of command arguments, project settings, shell history, prompts and logs. Do not give the editor provider keys, administrator sessions or instance automation tokens.

   | Variable | Value |
   |---|---|
   | `JEWEL_ACP_ORIGIN` | The Jewel HTTPS origin, e.g. `https://forge.example.org`, without a path or trailing slash. Local HTTP requires `127.0.0.1` or `[::1]` and an explicit port, e.g. `http://127.0.0.1:3000`. |
   | `JEWEL_ACP_MODEL_ID` | Lowercase model profile UUID, from `model_id` |
   | `JEWEL_ACP_RUN_ID` | Lowercase Run UUID matching the credential |
   | `JEWEL_ACP_TOKEN` | The credential's one-time `token` |

4. Start a new conversation. Paste `def first(xs): return xs[0]` and ask what can fail. Follow up with “Which test should I add?” Have the administrator verify the request count and input/output totals for that Run with `GET /api/v1/models/{model_id}/usage`. When finished, stop the agent and have the administrator revoke the credential with `POST /api/v1/models/{model_id}/tokens/{token_id}/revoke` (204). Revoke promptly if the client or its environment may have leaked a token.

## What is sent

The agent supports `initialize`, `session/new`, `session/prompt` and the `session/cancel` notification. It accepts text and `resource_link` display names. It labels links as unopened and ignores URI and description fields. **Display names and text can themselves contain private information**; review them before sending. Embedded resources, images, audio, external tools and MCP servers are rejected. The agent never opens the session's `cwd`, invokes Git or requests access to the editor's filesystem or terminal.

Each question sends a fixed instruction, prior completed exchanges from that session and the new question to Jewel's [chat endpoint](API.md#gateway-chat). Each turn requests at most 256 output tokens. A complete answer arrives as a `session/update` text chunk followed by `end_turn`. A truncated or filtered response ends with `max_tokens` or `refusal`. Only `end_turn` exchanges enter history. Sessions are held in memory and disappear when the process exits. An editor or model provider may have its own retention policy.

One process accepts up to eight sessions, 16 completed exchanges per session, 64 blocks and 32 KiB of UTF-8 prompt text per turn, 96 KiB of combined input text per request, and 128 KiB per incoming JSON line. Exceeding the session limit requires restarting the agent. An oversized or incomplete frame closes the connection.

Only one request can be in flight per process. Cancellation immediately returns `cancelled` for the active turn and discards its late reply. The slot stays busy until the gateway call finishes. Cancellation or disconnect cannot reverse an admitted charge. On any ambiguous failure, check usage and access before asking again. The adapter sends one request; Jewel's existing provider retry rules still apply. To change Run, model or credential, stop the process and start a new one with the new settings.
