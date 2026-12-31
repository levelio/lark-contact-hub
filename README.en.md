# Lark Contact Hub (`@LarkContact`)

> [简体中文](./README.md) | **English**

A **Codex** plugin for Feishu / Lark contacts and conversations — powered by a **single-binary (~1.9 MB) pure Rust stdio MCP server** (no GUI, no background HTTP server, zero Python/Node runtime dependencies) with native support for **OpenAI Composer `@-Mentions` (`openai/mentions`)**, **Structured Settings (`openai/settings`)**, and an **inline MCP App settings panel**.

---

## Key Features

### 1. Native `@LarkContact` Inline Mention Picker
- **Millisecond Hybrid Search**: Search internal colleagues, external contacts, and group chats by Chinese name, full pinyin, pinyin initials (e.g. `lxx`, `zs`), email, or `#group`.
- **Unified Recency Ranking**: Private DMs and group chats are unified and sorted by real latest message activity so active conversations always appear first.
- **Canonical Identity URIs**: Selected mentions attach an unambiguous `feishu://conversation/<self_open_id>/<ou_xxx|oc_xxx>` URI plus real avatars (or SVG monogram fallbacks), eliminating duplicate-name ambiguity and redundant lookups.
- **Near-Real-Time Previews & Bounded Cache**:
  - Quietly refreshes the top active conversations and their latest message previews (`[Image]`, `[Card]`, `[Link]`, `[System]`, `[File]`, or text) + timestamps every **45 seconds** in the background;
  - Background mode checks the cache on startup and refreshes visible DMs and groups in activity order every 15 minutes. The first page is available early. The scan reads up to 50 pages of 100 conversations each and does not enumerate the company directory.
  - Cached keywords return immediately. On a miss, search waits up to 2.5 seconds, prioritizing people unless the query starts with `#`. Late matches update the cache and trigger a resource list change notification when the visible candidates change. The host controls whether the open picker refreshes. You may need to repeat the query.
  - Hard cache caps (**1,000 contacts / 2,000 groups / 160-char stored previews**) with recency-based eviction prevent unbounded disk growth; full chat histories and image blobs are never stored on disk.

### 2. Read & Send Messages Strictly as Yourself
- Reuses your local **`lark-cli`** personal user session (`--as user`) — no custom bot app or AppSecret management required.
- **Plain Text by Default, Agent-Designed Cards on Request**:
  - Normal messages default to clean plain text;
  - Whenever you ask for a Feishu card in chat, the agent can freely design any valid **Feishu Card JSON 2.0** (`schema: "2.0"`) object — with or without headers/color templates, Markdown, dividers, multi-column layouts, tables, collapsible panels, or URL link buttons.

### 3. All-in-One Auth & Settings Panel (Bilingual EN / 中文)
- Plugin details expose a single **`Auth & Settings` / `授权与设置`** entry displaying live authorization status and local cache counts.
- Clicking it opens an inline Codex MCP App panel where you can:
  - **One-click authorize / QR login / grant missing scopes** (including personal sending scope `im:message.send_as_user`);
  - **Drag-and-drop customize `@LarkContact` mention rows** with live FLIP displacement animations and a dark Codex dropdown preview — freely arrange `Type`, `Name`, `Preview`, `Time`, `Dept`, `External`, `Members`, `Email`, `Desc`, and separators (`·`, `Space`, `|`) across `Primary`, `Secondary`, and `Hidden`;
  - Configure **Exclude muted chats**, **Preview length**, **Default message history limit**;
  - **Bilingual UI & Mention Labels**: Defaults to `Auto` (follows Codex `hostContext.locale` / OS locale) with instant `Auto / 中文 / English` switching.

---

## Quick Start

### 1. Prerequisites

- **Node.js 18+** and the official Feishu / Lark CLI (`@larksuite/cli`):

```bash
npm install -g @larksuite/cli
lark-cli config init --new
```

> You can authorize in the terminal (`lark-cli auth login --domain im,contact --scope im:message.send_as_user`) or directly via **`Auth & Settings` → Authorize** inside Codex after installing the plugin.

### 2. One-Line Install / Upgrade (Recommended — No Rust or `codex` CLI Required)

Works on **macOS (Apple Silicon / Intel)** and **Windows (x64 / ARM64)** whether you use the ChatGPT / Codex Desktop app alone or also have `codex` CLI installed. The same command handles both fresh installs and upgrades; on first launch the launcher automatically downloads and caches the matching prebuilt binary from GitHub Releases:

**macOS / Linux:**
```bash
curl -fsSL https://raw.githubusercontent.com/levelio/lark-contact-hub/main/scripts/install.sh | sh
```

**Windows (PowerShell):**
```powershell
irm https://raw.githubusercontent.com/levelio/lark-contact-hub/main/scripts/install.ps1 | iex
```

> If you already have the `codex` CLI on `PATH`, you can also use native commands directly:
> ```bash
> codex plugin marketplace add levelio/lark-contact-hub --ref main
> codex plugin add lark-contact-hub@lark-contact-hub
> ```
> Workspace admins can also import `levelio/lark-contact-hub` in the OpenAI Admin Console (`Workspace > Plugins > Import marketplace`).

**Restart Codex / ChatGPT Desktop**, then:
- Type **`@LarkContact`** in the Codex composer to pick Feishu contacts and group chats;
- Open plugin details and click **`Auth & Settings`** to manage authorization, refresh mode (Background / Real-time), and mention row layout.

### 3. Local Source Build & Install (Developers)

```bash
# macOS / Linux
sh scripts/install-codex-plugin.sh
```

```powershell
# Windows (PowerShell)
.\scripts\install-codex-plugin.ps1
```

Uninstall local plugin:

```bash
sh scripts/uninstall-codex-plugin.sh
```

### 4. Releasing a New Version (Maintainers)

GitHub Actions automatically builds **macOS (arm64 / x64)**, **Windows (x64)**, and **Linux (x64)** binaries and publishes them to GitHub Releases:

- **Automatic release (default)**: Merging a PR into `main` automatically bumps the version (patch by default; add `release:minor` / `release:major` labels to bump minor/major, or `skip-release` label / `[skip release]` in the PR title to skip), syncs `Cargo.toml`, `Cargo.lock`, and `plugin.json`, pushes the `v*` tag, and publishes the GitHub Release.
- **Manual release**: Bump `version` in both `Cargo.toml` and `plugins/lark-contact-hub/.codex-plugin/plugin.json`, then tag and push:

```bash
git tag v0.1.0
git push origin v0.1.0
```

---

## Example Prompts

Pick a contact or group via `@LarkContact` in Codex and ask naturally:

- `@LarkContact[Alex] Summarize what he sent me recently`
- `@LarkContact[Release Group] Draft today's release update and send it as a Feishu card`
- `@LarkContact[Alex] Recall the last message I sent him`
- `@LarkContact[Product Review] List the members of this group`
- `Open Feishu settings and check my authorization status`

---

## MCP Tools

| Tool | Description |
| :--- | :--- |
| `feishu_mention_search` | OpenAI Composer `@LarkContact` search returning `resource_link` items with canonical URIs & avatars |
| `feishu_open_settings` | Opens the inline MCP App Auth & Settings panel |
| `feishu_settings_read` / `feishu_settings_update` | Native Codex `openai/settings` read & persistence |
| `feishu_find_contact` | Hybrid search for contacts & groups by name, pinyin, initials, email, or `#group` |
| `feishu_read_conversation` | Read recent messages of a private or group conversation as the authorized user |
| `feishu_send_message` | Send plain text or an agent-designed Feishu Card JSON 2.0 message as the authorized user |
| `feishu_recall_message` | Recall (withdraw) a previously sent message by `message_id` as the authorized user |
| `feishu_list_chat_members` | List group chat members and cache them locally |
| `feishu_auth_status` / `feishu_authorize` / `feishu_probe` | Check auth/scopes, trigger Device Flow QR/browser login, and sync contacts & previews |

---

## Privacy & Local Storage

- This repository stores **no personal tokens or chat data** and can be safely pushed to team Git repositories.
- User OAuth tokens remain managed exclusively by your local `lark-cli`.
- Only lightweight metadata and preferences are saved locally with private `0600` permissions:
  - macOS: `~/Library/Application Support/lark-contact-hub/{settings.json,state-v2.json}`
  - Linux: `~/.config/lark-contact-hub/{settings.json,state-v2.json}`
  - Override location via the `LARK_HUB_DATA_DIR` environment variable.
  - When `state-v2.json` is absent, the plugin seeds it from `state.json`. Old servers can keep writing the old file without overwriting the larger index. To clear the cache, stop the plugin and remove both files.

---

## Project Structure

```text
lark-contact-hub/
├── .agents/plugins/marketplace.json  # Codex Marketplace catalog (GitHub distribution)
├── .github/workflows/
│   ├── ci.yml                        # macOS + Windows CI check & unit tests
│   └── release.yml                   # Tag-driven multi-platform GitHub Release workflow
├── plugins/lark-contact-hub/         # Lightweight Codex plugin payload (< 15 KB)
│   ├── .codex-plugin/plugin.json     # Plugin manifest (@LarkContact, icon, skill, MCP)
│   ├── .mcp.json                     # Stdio MCP definition (runs ./bin/launcher.mjs)
│   ├── bin/launcher.mjs              # Cross-platform launcher (auto-downloads Release binary)
│   ├── assets/feishu.svg             # Plugin & composer icon
│   └── skills/lark-contact/SKILL.md  # Agent workflow & Feishu Card 2.0 guidelines
├── scripts/
│   ├── install.sh                    # macOS / Linux one-line install & upgrade (no Rust / no codex CLI)
│   ├── install.ps1                   # Windows PowerShell one-line install & upgrade
│   ├── install-codex-plugin.sh       # macOS / Linux local source build & install
│   ├── install-codex-plugin.ps1      # Windows local source build & install
│   └── uninstall-codex-plugin.sh     # Remove local plugin & config entries
└── src/
    ├── main.rs                       # Pure stdio MCP entry point & background near-real-time sync loop
    ├── mcp.rs                        # MCP JSON-RPC, openai/mentions, openai/settings & i18n copy
    ├── service.rs                    # Hybrid search, concurrent preview sync, chat read/send & cards
    ├── feishu.rs                     # lark-cli wrapper (macOS & Windows compatible)
    ├── store.rs                      # Unified recency ranking, pinyin search & bounded LRU cache
    ├── pinyin.rs                     # Chinese pinyin & initials matcher
    ├── config.rs                     # Config persistence, mention layout & locale auto-detection
    └── ui/settings_app.html          # Zero-dependency inline MCP App (QR auth + FLIP drag-and-drop)
```

---

## Development & Tests

```bash
cargo check --all-targets
cargo test
cargo build --release
```
