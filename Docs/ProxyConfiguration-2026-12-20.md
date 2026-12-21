# Proxy configuration (2026-12-20)

RCommander routes outbound HTTP(S) provider traffic through a single saved proxy
choice in `settings.proxy` (Options → **Proxy**). The default is **System
settings**.

## Modes

- **System settings (default)** — on Windows reads the static WinHTTP and
  current-user Internet Explorer/WinINET proxy settings (the same static
  address a browser can be configured with) and the bypass list. On other
  platforms the static desktop setting is not read; the proxy environment is
  used as the fallback.
- **Environment variables** — uses `HTTP_PROXY`, `HTTPS_PROXY` and `NO_PROXY`
  with the existing safe precedence rules.
- **Direct (no proxy)** — explicit direct connections.
- **Manual proxy** — `host:port` or `http://host:port` plus a comma/semicolon
  bypass list. Credentials in the URL are refused; a malformed endpoint is
  rejected and leaves the previous valid choice untouched.

## What is used by which request

The saved choice applies to all outbound HTTP endpoints that already use the
shared transport: hosted model chat (including **DeepSeek**, Ollama Cloud,
Strata and OpenAI-compatible connections), model discovery, AI diagnostics,
MCP HTTP, plugins, workloads and the agent panel. Local loopback endpoints
(`127.0.0.1`/`localhost`) are never sent through a proxy. A configured proxy is
reported explicitly when a request fails; it is never silently bypassed.

## Security and current limitations

- PAC scripts and WPAD discovery are never executed. If a browser reports a
  PAC/WPAD automatic configuration, the Proxy page says so; enter the static
  proxy address manually.
- Proxy credentials in the endpoint URL are rejected and never echoed. HTTP 407
  proxy authentication (Basic/Digest/NTLM/Negotiate) is detected and reported as
  a proxy-authentication failure; automatic NTLM/Kerberos sign-in is not
  implemented in this slice.
- The Windows system-proxy reader is static configuration only; a per-user
  proxy set only by a running browser extension or a live PAC evaluation is not
  visible to the app. Use Manual mode in that case.
- Ollama Cloud reached through a **local Ollama endpoint** (`127.0.0.1:11434`) is a
  loopback connection: RCommander never proxies loopback traffic. In that setup the
  local Ollama service itself must use the corporate proxy (through its own
  environment/system configuration). A direct Ollama Cloud or DeepSeek connection
  configured in RCommander does use this Proxy page.
- No proxy test sends user content to a third party; the **Check configuration**
  action validates the choice and shows the sanitized static system report.
  DeepSeek/hosted requests use the selected proxy on their normal path.

## Verification

- `rc_core::network` proxy resolver and `rc_network::proxy` tests cover System,
  environment, manual, direct, bypass and fail-closed automatic-proxy cases.
- `model::dialogs::tests::proxy_options_default_to_system_and_validate_manual_endpoints_without_echoing_credentials`
  covers the Proxy page state and refusal of credentialed endpoints.
- `ui::dialogs::responsiveness_tests::every_configuration_tab_renders...`
  renders the new Proxy tab with the rest of Options.
