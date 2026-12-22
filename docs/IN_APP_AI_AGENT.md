# In-app AI Agent

Rustudio's **AI Agent Console** is an OpenAI-compatible chat and tool-calling agent embedded in the editor. Its default provider URL is `https://openminds.one/v1`, and its default model is `gpt-6.1-sol`. The provider URL and model can be changed in the panel; the model picker includes the model IDs supplied for the OpenMinds endpoint.

## Setup

1. Open the **AI Agent** button in the top ribbon.
2. Confirm the base URL and model.
3. Enter an API key and choose **Save securely**. Rustudio stores the key in the platform keyring (Android Keystore-backed storage on Android), not in the project, source tree, or APK.
4. Ask for a change. Review the proposed Studio tool calls, then approve or reject them.

The endpoint must use HTTPS, except that HTTP is allowed for localhost development. Requests use the OpenAI-compatible `/chat/completions` path, bearer authentication, function calling, `parallel_tool_calls: false`, and `store: false`.

## Scope

The agent calls Rustudio editor handlers directly on the UI thread; it does not need the MCP server, an MCP client, or a shell. Its allowlist covers reading the place, creating/editing instances and scripts, running Luau in the current editor DataModel, building supported scene presets, editing RuANIMATOR content, and creating common Roblox VFX instances.

Calls that open or save places, publish to Roblox, commit Team Create drafts, capture screenshots, or publish animations are not exposed to the agent. Place-changing tool calls require an explicit approval in the console. Luau execution is powerful: only approve code you intend to run in the currently open place.

The AI model itself runs at the configured provider. Prompts, relevant conversation history, tool schemas, and tool results are sent to that provider; the model is not bundled or run offline in the APK.
