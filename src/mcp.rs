use crate::config::{Language, MentionDisplayConfig, ResolvedLang, SyncMode};
use crate::service::HubService;
use crate::store::{CandidateKind, CandidateRow, SearchScope, conversation_uri, now_ms};
use anyhow::Result;
use base64::Engine as _;
use chrono::{Datelike, Local, TimeZone};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

pub const SETTINGS_RESOURCE_URI: &str = "ui://lark-contact/settings";
pub const MCP_APP_MIME: &str = "text/html;profile=mcp-app";
const SETTINGS_APP_HTML: &str = include_str!("ui/settings_app.html");

/// Embedded Agent Skill delivered natively via MCP `InitializeResult.instructions`
/// and `prompts/list` (in addition to `skills/lark-contact/SKILL.md`).
pub const MCP_EMBEDDED_INSTRUCTIONS: &str = r#"You are connected to Feishu (`lark-contact-hub`), a Codex plugin operating Feishu/Lark strictly under the user's personal identity (`lark-cli`).

Identity & Mentions:
- Selected Codex composer mentions carry canonical URIs like `feishu://conversation/<self_open_id>/<ou_xxx|oc_xxx>` (as well as `feishu:user/<open_id>` or `feishu:chat/<chat_id>`). Pass the URI unchanged as `target` to `feishu_read_conversation` or `feishu_send_message` — never re-search when a URI is already present.
- If the user refers to a person or group by plain text (Chinese name, pinyin, initials like `lxx`, or `#group`), call `feishu_find_contact` first.
- If multiple people share the same name, list their department/external tag and ask the user to clarify instead of guessing.

Reading Conversations:
- Always call `feishu_read_conversation` before answering or summarizing what was said in any Feishu chat. Never fabricate chat content.

Sending Messages:
- Messages are sent strictly as the authorized personal user (`--as user`, requires `im:message.send_as_user`). Keep content concise, natural, and free of unsolicited footers.
- Default format is plain text (`text`). Omit `format` and `card` for normal messages.
- When the user asks to send as a Feishu card (e.g. "用飞书卡片发送"), freely design a Feishu Card JSON 2.0 (`schema: "2.0"`) object tailored to the content and pass it via `card` (you may freely choose whether to include a `header`/color `template`/`subtitle`/`text_tag_list`, `markdown`, `hr`, `column_set`, `table`, `collapsible_panel`, link `button`, etc.; avoid bot-callback actions since messages are sent as the personal user). Or pass `format: "card"` with `text` for a minimalist Markdown card.
- Never claim a message was delivered unless `feishu_send_message` succeeds and returns a `message_id`.

Recalling Messages:
- Only call `feishu_recall_message` when the user explicitly asks to recall/withdraw a message.
- Obtain the exact `message_id` (`om_...`) from a prior `feishu_send_message` response or by calling `feishu_read_conversation` first (each rendered line includes `[om_...]`). If multiple candidate messages could match, list them and ask the user to confirm before recalling.
- Recalling runs strictly as the personal user (`--as user`), so only messages sent by the user (or permitted by group owner/admin rules) within Feishu's recall window can be withdrawn.

Settings & Personal Authorization:
- When the user asks to configure Feishu, check authorization, or log in with QR code / one-click auth, call `feishu_open_settings` (renders the interactive settings & QR auth UI inline).
- If a scope such as `im:message.send_as_user` is missing, call `feishu_open_settings` or `feishu_authorize` and share the verification URL & code."#;

/// Run the stdio MCP server (used directly by Codex via `.mcp.json`).
pub async fn run_stdio_mcp(service: Arc<HubService>) -> Result<()> {
    let stdin = tokio::io::stdin();
    let mut stdout = tokio::io::stdout();
    let mut lines = BufReader::new(stdin).lines();
    let mut changes = service.subscribe_resources_changed();
    let mut initialized = false;
    let mut mentions = tokio::task::JoinSet::new();
    let mut eof = false;

    while !eof || !mentions.is_empty() {
        tokio::select! {
            Some(result) = mentions.join_next(), if !mentions.is_empty() => {
                if let Some(resp) = result? {
                    stdout.write_all(format!("{resp}\n").as_bytes()).await?;
                    stdout.flush().await?;
                }
            }
            maybe_line = lines.next_line(), if !eof && mentions.len() < 8 => {
                let Some(line) = maybe_line? else {
                    eof = true;
                    continue;
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let req: Value = match serde_json::from_str(trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        let err = jsonrpc_error(Value::Null, -32700, format!("parse error: {e}"));
                        stdout.write_all(format!("{err}\n").as_bytes()).await?;
                        stdout.flush().await?;
                        continue;
                    }
                };
                // A slow prefix miss must not block a subsequent cached keyword.
                // Keep mutations serialized and all writes on the same stdout task.
                if initialized && req["method"] == "tools/call"
                    && req.pointer("/params/name").and_then(Value::as_str) == Some("feishu_mention_search")
                {
                    let svc = Arc::clone(&service);
                    mentions.spawn(async move { handle_jsonrpc(&svc, req).await });
                    continue;
                }
                let is_inited = req.get("method").and_then(|v| v.as_str()) == Some("notifications/initialized");
                if let Some(resp) = handle_jsonrpc(&service, req).await {
                    stdout.write_all(format!("{resp}\n").as_bytes()).await?;
                    stdout.flush().await?;
                } else if is_inited {
                    while changes.try_recv().is_ok() {}
                    initialized = true;
                }
            }
            ev = changes.recv(), if initialized => {
                match ev {
                    Ok(()) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        let note = json!({
                            "jsonrpc": "2.0",
                            "method": "notifications/resources/list_changed"
                        });
                        stdout.write_all(format!("{note}\n").as_bytes()).await?;
                        stdout.flush().await?;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {}
                }
            }
        }
    }
    Ok(())
}

pub async fn handle_jsonrpc(service: &Arc<HubService>, req: Value) -> Option<Value> {
    let id = req.get("id").cloned();
    let method = req.get("method").and_then(|v| v.as_str()).unwrap_or("");
    let params = req.get("params").cloned().unwrap_or_else(|| json!({}));

    if id.is_none() || method.starts_with("notifications/") {
        return None;
    }
    let id = id.unwrap_or(Value::Null);

    let result = match method {
        "initialize" => {
            let requested = params
                .get("protocolVersion")
                .and_then(|v| v.as_str())
                .unwrap_or("2025-06-18");
            let lang = service.resolved_lang();
            let search_hint = if lang.is_en() {
                "Search Feishu contacts, pinyin, or group chats"
            } else {
                "搜索飞书联系人、拼音或群聊"
            };
            Ok(json!({
                "protocolVersion": requested,
                "capabilities": {
                    "tools": { "listChanged": false },
                    "resources": { "listChanged": true },
                    "prompts": { "listChanged": false },
                    "extensions": {
                        "openai/mentions": {
                            "searchTool": "feishu_mention_search",
                            "searchHint": search_hint
                        },
                        "openai/settings": {
                            "readTool": "feishu_settings_read",
                            "updateTool": "feishu_settings_update"
                        }
                    }
                },
                "serverInfo": {
                    "name": "lark-contact-hub",
                    "version": env!("CARGO_PKG_VERSION")
                },
                "instructions": MCP_EMBEDDED_INSTRUCTIONS
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tool_definitions(service.resolved_lang()) })),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            Ok(dispatch_tool(service, name, args).await)
        }
        "resources/list" => Ok(json!({
            "resources": [{
                "uri": SETTINGS_RESOURCE_URI,
                "name": "飞书通讯设置与授权",
                "description": "Interactive Feishu personal authorization (QR code + scope repair), contact sync, and messaging settings.",
                "mimeType": MCP_APP_MIME
            }]
        })),
        "resources/read" => {
            let uri = params.get("uri").and_then(|v| v.as_str()).unwrap_or("");
            if uri == SETTINGS_RESOURCE_URI {
                Ok(json!({
                    "contents": [{
                        "uri": SETTINGS_RESOURCE_URI,
                        "mimeType": MCP_APP_MIME,
                        "text": SETTINGS_APP_HTML,
                        "_meta": {
                            "openai/ui": {
                                "availableDisplayModes": ["inline", "fullscreen"]
                            }
                        }
                    }]
                }))
            } else {
                Err((-32602, format!("unknown resource uri: {uri}")))
            }
        }
        "prompts/list" => Ok(json!({
            "prompts": [{
                "name": "feishu_workflow",
                "description": "Feishu/Lark contact lookup, conversation reading, and personal-identity messaging guidelines.",
                "arguments": []
            }]
        })),
        "prompts/get" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            match name {
                "feishu_workflow" => Ok(json!({
                    "description": "Feishu/Lark Assistant Guidelines",
                    "messages": [{
                        "role": "user",
                        "content": {
                            "type": "text",
                            "text": MCP_EMBEDDED_INSTRUCTIONS
                        }
                    }]
                })),
                _ => Err((-32602, format!("unknown prompt: {name}"))),
            }
        }
        _ => Err((-32601, format!("method not found: {method}"))),
    };

    Some(match result {
        Ok(res) => json!({ "jsonrpc": "2.0", "id": id, "result": res }),
        Err((code, msg)) => jsonrpc_error(id, code, msg),
    })
}

fn jsonrpc_error(id: Value, code: i32, message: String) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

fn text_result(text: String, is_error: bool) -> Value {
    let mut obj = json!({
        "content": [{ "type": "text", "text": text }]
    });
    if is_error {
        obj["isError"] = Value::Bool(true);
    }
    obj
}

async fn settings_read_payload(service: &Arc<HubService>) -> Value {
    let auth = service.auth_status().await;
    let (cached_people, cached_chats) = service.store.counts();
    let en = service.resolved_lang().is_en();

    let status_desc = if auth.authorized {
        let user = auth
            .user_name
            .as_deref()
            .unwrap_or(if en { "current user" } else { "当前账号" });
        if auth.missing_scopes.is_empty() {
            if en {
                format!(
                    "Authorized: {user} (all scopes ready) · {cached_people} contacts / {cached_chats} groups cached"
                )
            } else {
                format!(
                    "已授权：{user}（权限完整）· 已缓存 {cached_people} 位联系人 / {cached_chats} 个群"
                )
            }
        } else if en {
            format!(
                "Authorized: {user}, missing scopes ({}) · Click to grant & configure",
                auth.missing_scopes.join(", ")
            )
        } else {
            format!(
                "已授权：{user}，缺少权限（{}）· 点击补齐权限与配置",
                auth.missing_scopes.join(", ")
            )
        }
    } else if !auth.cli_installed {
        if en {
            "lark-cli not found — install with: npm install -g @larksuite/cli".to_string()
        } else {
            "未检测到 lark-cli，请先安装 npm install -g @larksuite/cli".to_string()
        }
    } else if en {
        "Not authorized · Click to authorize Feishu, sync contacts, and customize display"
            .to_string()
    } else {
        "未授权 · 点击完成飞书个人授权、联系人同步与会话偏好设置".to_string()
    };

    json!({
        "schema": {
            "type": "object",
            "properties": {}
        },
        "values": {},
        "layout": [
            {
                "kind": "group",
                "title": if en { "Feishu" } else { "飞书通讯" },
                "items": [
                    {
                        "kind": "tool",
                        "tool": "feishu_open_settings",
                        "description": status_desc
                    }
                ]
            }
        ]
    })
}

fn avatar_monogram_data_url(row: &CandidateRow) -> String {
    let bg = match row.kind {
        CandidateKind::Chat => "#0EA5A4",
        CandidateKind::Person if row.is_external => "#8B5CF6",
        CandidateKind::Person => "#3370FF",
    };
    let initial: String = row
        .name
        .chars()
        .find(|c| !c.is_whitespace())
        .map(|c| c.to_uppercase().to_string())
        .unwrap_or_else(|| "飞".to_string());
    let escaped = initial
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;");
    let svg = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='64' height='64' viewBox='0 0 64 64'>\
         <rect width='64' height='64' rx='18' fill='{bg}'/>\
         <text x='32' y='40' text-anchor='middle' fill='#FFFFFF' \
         font-family='-apple-system,BlinkMacSystemFont,PingFang SC,sans-serif' \
         font-size='28' font-weight='600'>{escaped}</text></svg>"
    );
    let b64 = base64::engine::general_purpose::STANDARD.encode(svg.as_bytes());
    format!("data:image/svg+xml;base64,{b64}")
}

fn truncate_display_width(s: &str, max_units: usize) -> String {
    let mut used = 0usize;
    let mut out = String::new();
    let mut chars = s.chars().peekable();
    while let Some(ch) = chars.next() {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if used + w > max_units {
            if chars.peek().is_some() || used > 0 {
                out.push('…');
            }
            return out;
        }
        used += w;
        out.push(ch);
    }
    out
}

fn format_short_time(ts_ms: i64, now_epoch_ms: i64, lang: ResolvedLang) -> Option<String> {
    if ts_ms <= 0 {
        return None;
    }
    let dt = Local.timestamp_millis_opt(ts_ms).single()?;
    let now = Local.timestamp_millis_opt(now_epoch_ms).single()?;
    if dt.year() == now.year() && dt.ordinal() == now.ordinal() {
        return Some(dt.format("%H:%M").to_string());
    }
    if dt.year() == now.year() && now.ordinal().saturating_sub(dt.ordinal()) == 1 {
        return Some(if lang.is_en() { "Yesterday" } else { "昨天" }.to_string());
    }
    if dt.year() == now.year() {
        return Some(dt.format("%m/%d").to_string());
    }
    Some(dt.format("%y/%m/%d").to_string())
}

fn localize_preview(raw: &str, lang: ResolvedLang) -> String {
    if !lang.is_en() {
        return raw.to_string();
    }
    if let Some(rest) = raw.strip_prefix("[文件]") {
        return format!("[File]{rest}");
    }
    if let Some(rest) = raw.strip_prefix("[富文本]") {
        return format!("[Post]{rest}");
    }
    match raw {
        "[图片]" => "[Image]".to_string(),
        "[卡片]" => "[Card]".to_string(),
        "[链接]" => "[Link]".to_string(),
        "[系统消息]" => "[System]".to_string(),
        "[语音]" => "[Audio]".to_string(),
        "[视频]" => "[Video]".to_string(),
        "[表情]" => "[Sticker]".to_string(),
        "[合并转发]" => "[Forwarded]".to_string(),
        "[已撤回]" => "[Recalled]".to_string(),
        "[消息]" => "[Message]".to_string(),
        other => other.to_string(),
    }
}

fn separator_str(token: &str) -> Option<&'static str> {
    match token {
        "sep_dot" => Some(" · "),
        "sep_space" => Some("\u{00A0}\u{00A0}"),
        "sep_pipe" => Some(" | "),
        _ => None,
    }
}

fn field_value(
    token: &str,
    row: &CandidateRow,
    preview_max_chars: usize,
    now_epoch_ms: i64,
    lang: ResolvedLang,
) -> Option<String> {
    let en = lang.is_en();
    match token {
        "kind" => Some(match row.kind {
            CandidateKind::Chat => if en { "Group" } else { "群聊" }.to_string(),
            CandidateKind::Person => if en { "DM" } else { "私聊" }.to_string(),
        }),
        "name" => (!row.name.trim().is_empty()).then(|| row.name.clone()),
        "last_message" => row
            .last_message_preview
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| truncate_display_width(&localize_preview(s, lang), preview_max_chars)),
        "last_time" => row
            .last_message_at
            .and_then(|ts| format_short_time(ts, now_epoch_ms, lang)),
        "department" => row
            .department
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        "external" => row.is_external.then(|| match row.kind {
            CandidateKind::Chat => if en { "External" } else { "外部群" }.to_string(),
            CandidateKind::Person => if en { "External" } else { "外部" }.to_string(),
        }),
        "member_count" => row.member_count.map(|n| {
            if en {
                format!("{n} members")
            } else {
                format!("{n}人")
            }
        }),
        "email" => row
            .email
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string()),
        "description" => row
            .chat_description
            .as_deref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(|s| truncate_display_width(s, preview_max_chars)),
        _ => None,
    }
}

pub fn format_mention_line(
    tokens: &[String],
    row: &CandidateRow,
    preview_max_chars: usize,
    now_epoch_ms: i64,
    lang: ResolvedLang,
) -> String {
    let mut out = String::new();
    let mut pending_sep: Option<&'static str> = None;
    let mut has_any = false;

    for token in tokens {
        if let Some(sep) = separator_str(token) {
            if has_any {
                pending_sep = Some(sep);
            }
            continue;
        }
        if let Some(val) = field_value(token, row, preview_max_chars, now_epoch_ms, lang) {
            if has_any {
                out.push_str(pending_sep.unwrap_or(" "));
            }
            out.push_str(&val);
            has_any = true;
            pending_sep = None;
        }
    }
    out
}

fn candidate_to_resource_link(
    self_open_id: Option<&str>,
    row: &CandidateRow,
    display: &MentionDisplayConfig,
    now_epoch_ms: i64,
    lang: ResolvedLang,
) -> Value {
    let uri = conversation_uri(self_open_id, &row.id);
    let primary = format_mention_line(
        &display.primary,
        row,
        display.preview_max_chars,
        now_epoch_ms,
        lang,
    );
    let title = if primary.trim().is_empty() {
        row.name.clone()
    } else {
        primary
    };
    let description = format_mention_line(
        &display.secondary,
        row,
        display.preview_max_chars,
        now_epoch_ms,
        lang,
    );
    let icon_src = row
        .avatar_url
        .clone()
        .unwrap_or_else(|| avatar_monogram_data_url(row));
    let icon_mime = if icon_src.starts_with("data:image/svg+xml") {
        "image/svg+xml"
    } else {
        "image/png"
    };

    json!({
        "type": "resource_link",
        "uri": uri,
        "name": title,
        "title": title,
        "description": description,
        "mimeType": "application/vnd.feishu.conversation",
        "icons": [{
            "src": icon_src,
            "mimeType": icon_mime
        }]
    })
}

fn handle_settings_update(service: &Arc<HubService>, args: Value) -> Value {
    let src = args
        .get("set")
        .or_else(|| args.get("values"))
        .unwrap_or(&args);
    if let Some(hl) = src.get("host_locale").and_then(|v| v.as_str()) {
        service.set_host_locale(hl);
    }
    let default_limit = src
        .get("default_limit")
        .and_then(|v| v.as_u64())
        .map(|n| (n as usize).clamp(1, 200));
    let language = src
        .get("language")
        .and_then(|v| v.as_str())
        .and_then(Language::parse_loose);
    let sync_mode = src
        .get("sync_mode")
        .and_then(|v| v.as_str())
        .and_then(SyncMode::parse_loose);
    let mention_display: Option<MentionDisplayConfig> = src
        .get("mention_display")
        .and_then(|v| serde_json::from_value::<MentionDisplayConfig>(v.clone()).ok())
        .map(|mut md| {
            md.sanitize();
            md
        });

    let prev_exclude_muted = service.config().mention_display.exclude_muted;
    match service.update_config(|c| {
        if let Some(l) = default_limit {
            c.default_limit = l;
        }
        if let Some(lang) = language {
            c.language = lang;
        }
        if let Some(sm) = sync_mode {
            c.sync_mode = sm;
        }
        if let Some(md) = mention_display {
            c.mention_display = md;
        }
    }) {
        Ok(updated) => {
            if updated.mention_display.exclude_muted != prev_exclude_muted {
                let svc = Arc::clone(service);
                tokio::spawn(async move {
                    let _ = svc.sync_directory().await;
                });
            }
            let en = service.resolved_lang().is_en();
            let msg = if en {
                format!(
                    "Settings saved (default_limit={}, language={}, sync_mode={})",
                    updated.default_limit,
                    updated.language.as_str(),
                    updated.sync_mode.as_str()
                )
            } else {
                format!("设置已保存：默认读取条数={}", updated.default_limit)
            };
            json!({
                "content": [{ "type": "text", "text": msg }],
                "structuredContent": {
                    "values": {
                        "default_limit": updated.default_limit,
                        "language": updated.language.as_str(),
                        "sync_mode": updated.sync_mode.as_str(),
                        "mention_display": updated.mention_display
                    }
                }
            })
        }
        Err(e) => {
            let msg = if service.resolved_lang().is_en() {
                format!("Failed to save settings: {e}")
            } else {
                format!("保存设置失败：{e}")
            };
            text_result(msg, true)
        }
    }
}

fn build_preview_samples(service: &Arc<HubService>, lang: ResolvedLang) -> Vec<Value> {
    let now = now_ms();
    let recent = service.local_candidates("", SearchScope::All);
    let sample_chat = recent
        .iter()
        .find(|r| r.kind == CandidateKind::Chat && r.last_message_preview.is_some())
        .or_else(|| recent.iter().find(|r| r.kind == CandidateKind::Chat));
    let sample_person = recent
        .iter()
        .find(|r| r.kind == CandidateKind::Person && r.last_message_preview.is_some())
        .or_else(|| recent.iter().find(|r| r.kind == CandidateKind::Person));

    let chat_obj = if let Some(c) = sample_chat {
        json!({
            "kind": "chat",
            "name": c.name,
            "avatar_url": c.avatar_url,
            "last_message": c.last_message_preview.as_deref().unwrap_or("[图片]"),
            "last_time": c.last_message_at.and_then(|t| format_short_time(t, now, lang)).unwrap_or_else(|| "19:02".into()),
            "external": c.is_external,
            "member_count": c.member_count.unwrap_or(18),
            "description": c.chat_description.as_deref().unwrap_or(if lang.is_en() { "Product & Eng sync" } else { "研发与产品日常问题同步群" })
        })
    } else {
        json!({
            "kind": "chat",
            "name": if lang.is_en() { "Engineering Support" } else { "产品研发沟通群" },
            "avatar_url": null,
            "last_message": if lang.is_en() { "Ticket #1024 login issue needs review" } else { "工单 #1024 登录异常请协助排查一下" },
            "last_time": "19:02",
            "external": false,
            "member_count": 18,
            "description": if lang.is_en() { "Product & Eng sync" } else { "研发与产品日常问题同步群" }
        })
    };

    let person_obj = if let Some(p) = sample_person {
        json!({
            "kind": "person",
            "name": p.name,
            "avatar_url": p.avatar_url,
            "last_message": p.last_message_preview.as_deref().unwrap_or("[链接]"),
            "last_time": p.last_message_at.and_then(|t| format_short_time(t, now, lang)).unwrap_or_else(|| "18:43".into()),
            "department": p.department.as_deref().unwrap_or(if lang.is_en() { "Product R&D" } else { "产品研发部" }),
            "external": p.is_external,
            "email": p.email.as_deref().unwrap_or("alex@company.com")
        })
    } else {
        json!({
            "kind": "person",
            "name": if lang.is_en() { "Alex Chen" } else { "李明" },
            "avatar_url": null,
            "last_message": "[链接]",
            "last_time": "18:43",
            "department": if lang.is_en() { "Product R&D" } else { "产品研发部" },
            "external": false,
            "email": "alex@company.com"
        })
    };

    vec![chat_obj, person_obj]
}

async fn handle_open_settings_snapshot(service: &Arc<HubService>) -> Value {
    let auth = service.auth_status().await;
    let cfg = service.config();
    let lang = service.resolved_lang();
    let en = lang.is_en();
    let (cached_people, cached_chats) = service.store.counts();
    let preview_samples = build_preview_samples(service, lang);

    let mut summary = if en {
        format!(
            "Feishu status: {} ({}), cached {} contacts / {} groups.",
            if auth.authorized { "Authorized" } else { "Not authorized" },
            auth.user_name.as_deref().unwrap_or("signed out"),
            cached_people,
            cached_chats
        )
    } else {
        format!(
            "飞书通讯状态：{}（{}），已缓存 {} 位联系人 / {} 个群。",
            if auth.authorized { "已授权" } else { "待授权" },
            auth.user_name.as_deref().unwrap_or("未登录"),
            cached_people,
            cached_chats
        )
    };
    if !auth.missing_scopes.is_empty() {
        if en {
            summary.push_str(&format!("\nMissing scopes: {}", auth.missing_scopes.join(", ")));
        } else {
            summary.push_str(&format!("\n待补齐权限：{}", auth.missing_scopes.join(", ")));
        }
    }

    json!({
        "content": [{ "type": "text", "text": summary }],
        "structuredContent": {
            "auth": auth,
            "config": cfg,
            "resolved_lang": if en { "en" } else { "zh" },
            "cached_people": cached_people,
            "cached_chats": cached_chats,
            "preview_samples": preview_samples
        }
    })
}

async fn handle_authorize_tool(service: &Arc<HubService>, args: Value) -> Value {
    let scopes = args.get("scopes").and_then(|v| v.as_str());
    let en = service.resolved_lang().is_en();
    match service.start_login(scopes).await {
        Ok(info) => {
            let qr_data_url = info.qr_image_path.as_ref().and_then(|p| {
                let bytes = std::fs::read(p).ok()?;
                let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                Some(format!("data:image/png;base64,{encoded}"))
            });
            if let Some(dc) = info.device_code.clone() {
                let svc = Arc::clone(service);
                tokio::spawn(async move {
                    if svc.poll_device_login(&dc).await.is_ok() {
                        let _ = svc.sync_directory().await;
                    }
                });
            }
            let note = if en {
                "Opened the Feishu authorization page in your browser. You can also scan the QR code in Feishu.".to_string()
            } else {
                info.note.clone()
            };
            let mut out = if en {
                format!("{note}\n\nAuthorization URL: {}", info.verification_url)
            } else {
                format!("{note}\n\n授权链接：{}", info.verification_url)
            };
            if let Some(ref code) = info.user_code {
                if en {
                    out.push_str(&format!("\nVerification code: {code}"));
                } else {
                    out.push_str(&format!("\n确认码：{code}"));
                }
            }
            json!({
                "content": [{ "type": "text", "text": out }],
                "structuredContent": {
                    "mode": info.mode,
                    "verification_url": info.verification_url,
                    "user_code": info.user_code,
                    "qr_data_url": qr_data_url,
                    "note": note
                }
            })
        }
        Err(e) => text_result(
            if en {
                format!("Authorization failed: {e}")
            } else {
                format!("发起授权失败：{e}")
            },
            true,
        ),
    }
}

pub async fn dispatch_tool(service: &Arc<HubService>, name: &str, args: Value) -> Value {
    let lang = service.resolved_lang();
    let en = lang.is_en();
    match name {
        "feishu_mention_search" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let rows = service.mention_search(query).await;
            let self_oid = service.self_open_id();
            let display = service.config().mention_display;
            let now = now_ms();
            let items: Vec<Value> = rows
                .iter()
                .map(|r| candidate_to_resource_link(self_oid.as_deref(), r, &display, now, lang))
                .collect();
            json!({
                "content": items.clone(),
                "structuredContent": {
                    "items": items
                }
            })
        }

        "feishu_open_settings" => handle_open_settings_snapshot(service).await,

        "feishu_settings_read" => {
            let payload = settings_read_payload(service).await;
            let cfg = service.config();
            let summary = if en {
                format!("Settings: default_limit={}", cfg.default_limit)
            } else {
                format!("当前设置：默认读取条数={}", cfg.default_limit)
            };
            json!({
                "content": [{ "type": "text", "text": summary }],
                "structuredContent": payload
            })
        }

        "feishu_settings_update" | "feishu_configure" => handle_settings_update(service, args),

        "feishu_authorize" => handle_authorize_tool(service, args).await,

        "feishu_probe" => match service.sync_directory().await {
            Ok((people, chats)) => text_result(
                if en {
                    format!("Synced {people} contacts and {chats} groups ordered by recent activity.")
                } else {
                    format!("飞书连接正常，已按最近活跃顺序同步 {people} 位联系人与 {chats} 个群组。")
                },
                false,
            ),
            Err(e) => text_result(
                if en {
                    format!("Sync failed: {e}")
                } else {
                    format!("同步失败：{e}")
                },
                true,
            ),
        },

        "feishu_find_contact" => {
            let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
            let include_chats = args
                .get("include_chats")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            let scope = if include_chats {
                SearchScope::All
            } else {
                SearchScope::People
            };
            match service.search_hybrid(query, scope).await {
                Ok(rows) => {
                    if rows.is_empty() {
                        return text_result(
                            if query.trim().is_empty() {
                                if en {
                                    "Local cache is empty. Call feishu_probe to sync first.".into()
                                } else {
                                    "本地缓存还没有联系人或群组，请先调用 feishu_probe 同步。".into()
                                }
                            } else if en {
                                format!("No Feishu contacts or groups matched \"{query}\".")
                            } else {
                                format!("飞书里没有找到匹配「{query}」的联系人或群组。")
                            },
                            false,
                        );
                    }
                    let self_oid = service.self_open_id();
                    let now = now_ms();
                    let lines: Vec<String> = rows
                        .iter()
                        .map(|r| {
                            let uri = conversation_uri(self_oid.as_deref(), &r.id);
                            let desc = format_mention_line(
                                &[
                                    "kind".into(),
                                    "sep_dot".into(),
                                    "department".into(),
                                    "sep_dot".into(),
                                    "member_count".into(),
                                    "sep_dot".into(),
                                    "external".into(),
                                ],
                                r,
                                34,
                                now,
                                lang,
                            );
                            format!(
                                "- [{}] {}（{}） `{}`",
                                r.section.label(),
                                r.name,
                                desc,
                                uri
                            )
                        })
                        .collect();
                    text_result(lines.join("\n"), false)
                }
                Err(e) => text_result(format!("搜索联系人失败：{e}"), true),
            }
        }

        "feishu_read_conversation" => {
            let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("");
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize);
            match service.read_conversation(target, limit).await {
                Ok(res) => {
                    let kind_label = if res.target.kind == crate::store::RefKind::Chat {
                        format!("群「{}」", res.target.name)
                    } else {
                        res.target.name.clone()
                    };
                    let uri =
                        conversation_uri(service.self_open_id().as_deref(), &res.target.id);
                    let header = format!(
                        "{kind_label}（{uri}）最近 {} 条消息{}：",
                        res.count,
                        if res.truncated {
                            "（更早消息已截断）"
                        } else {
                            ""
                        }
                    );
                    text_result(format!("{header}\n\n{}", res.transcript), false)
                }
                Err(e) => text_result(format!("读取会话失败：{e}"), true),
            }
        }

        "feishu_send_message" => {
            let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("");
            let text = args.get("text").and_then(|v| v.as_str());
            let card = args.get("card").cloned();
            let format = args.get("format").and_then(|v| v.as_str());
            match service.send_message(target, text, card, format).await {
                Ok(sent) => {
                    let label = if sent.target.kind == crate::store::RefKind::Chat {
                        if en {
                            format!("group \"{}\"", sent.target.name)
                        } else {
                            format!("群「{}」", sent.target.name)
                        }
                    } else {
                        sent.target.name.clone()
                    };
                    let msg_id = sent.message_id.as_deref().unwrap_or("unknown");
                    let chat_id = sent.chat_id.as_deref().unwrap_or(&sent.target.id);
                    text_result(
                        if en {
                            format!(
                                "Sent as personal user to {label} (format: {}, message_id: {msg_id}, chat_id: {chat_id}).",
                                sent.format.as_str()
                            )
                        } else {
                            format!(
                                "已以本人身份发送给 {label}（形式: {}，message_id: {msg_id}，chat_id: {chat_id}）。",
                                sent.format.as_str()
                            )
                        },
                        false,
                    )
                }
                Err(e) => text_result(
                    if en {
                        format!("Send failed: {e}")
                    } else {
                        format!("发送失败：{e}")
                    },
                    true,
                ),
            }
        }

        "feishu_recall_message" => {
            let message_id = args
                .get("message_id")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            match service.recall_message(message_id).await {
                Ok(recalled) => {
                    let msg = if en {
                        format!("Recalled message (message_id: {}).", recalled.message_id)
                    } else {
                        format!("已撤回消息（message_id: {}）。", recalled.message_id)
                    };
                    json!({
                        "content": [{ "type": "text", "text": msg }],
                        "structuredContent": {
                            "message_id": recalled.message_id,
                            "recalled": true
                        }
                    })
                }
                Err(e) => text_result(
                    if en {
                        format!("Recall failed: {e}")
                    } else {
                        format!("撤回失败：{e}")
                    },
                    true,
                ),
            }
        }

        "feishu_list_chat_members" => {
            let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("");
            match service.list_chat_members(target).await {
                Ok((chat, members)) => {
                    let self_oid = service.self_open_id();
                    let lines: Vec<String> = members
                        .iter()
                        .map(|m| {
                            format!(
                                "- {} `{}`",
                                m.name,
                                conversation_uri(self_oid.as_deref(), &m.open_id)
                            )
                        })
                        .collect();
                    text_result(
                        format!(
                            "群「{}」共 {} 位成员（已写入本地缓存）：\n{}",
                            chat.name,
                            members.len(),
                            lines.join("\n")
                        ),
                        false,
                    )
                }
                Err(e) => text_result(format!("获取群成员失败：{e}"), true),
            }
        }

        "feishu_auth_status" => {
            let st = service.auth_status().await;
            let (people, chats) = service.store.counts();
            let mut lines = vec![
                "授权模式: 个人授权 (lark-cli)".to_string(),
                format!("已授权: {}", if st.authorized { "是" } else { "否" }),
                format!(
                    "当前用户: {} ({})",
                    st.user_name.as_deref().unwrap_or("未登录"),
                    st.user_open_id.as_deref().unwrap_or("-")
                ),
                format!("lark-cli: {}", st.cli_path.as_deref().unwrap_or("未安装")),
                format!("本地缓存: {people} 位联系人 / {chats} 个群"),
                "默认发送形式: 纯文本（对话中可随时指定用飞书卡片发送）".to_string(),
            ];
            if !st.missing_scopes.is_empty() {
                lines.push(format!(
                    "待补齐权限: {}（可调用 feishu_open_settings 或 feishu_authorize 补权）",
                    st.missing_scopes.join(", ")
                ));
            }
            if let Some(ref err) = st.error {
                lines.push(format!("提示: {err}"));
            }
            text_result(lines.join("\n"), false)
        }

        other => text_result(format!("未知工具：{other}"), true),
    }
}

fn settings_read_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "schema": { "type": "object" },
            "values": { "type": "object" },
            "layout": {
                "type": "array",
                "items": { "type": "object" }
            }
        },
        "required": ["schema", "values"]
    })
}

fn settings_update_output_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "values": { "type": "object" }
        },
        "required": ["values"]
    })
}

pub fn tool_definitions(lang: ResolvedLang) -> Vec<Value> {
    let en = lang.is_en();
    let mention_title = "LarkContact";
    let settings_title = if en { "Auth & Settings" } else { "授权与设置" };
    let auth_title = if en { "Authorize Feishu" } else { "一键授权飞书" };
    let sync_title = if en {
        "Sync Recent Contacts & Groups"
    } else {
        "同步最近联系人与群"
    };
    vec![
        json!({
            "name": "feishu_mention_search",
            "title": mention_title,
            "description": "Search Feishu contacts, private chats, and group chats for Codex composer @-mentions by Chinese name, pinyin, initials, email, or #group. Returns resource_link items with canonical feishu://conversation/{self_open_id}/{target_id} URIs.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search keyword (Chinese name, pinyin, initials, or #group). Empty returns recently contacted people and groups."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {
                "title": mention_title,
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "feishu_open_settings",
            "title": settings_title,
            "description": "Open the interactive Feishu settings & one-click personal authorization panel (renders inline as a Codex MCP App with QR login, scope repair, contact sync, mention row layout customizer, and conversation settings).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "annotations": {
                "title": settings_title,
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            },
            "_meta": {
                "ui": {
                    "resourceUri": SETTINGS_RESOURCE_URI
                }
            }
        }),
        json!({
            "name": "feishu_settings_read",
            "title": "Read Feishu Plugin Settings",
            "description": "Read structured plugin settings schema, values, and layout for Codex native plugin settings (`openai/settings`).",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            },
            "outputSchema": settings_read_output_schema(),
            "annotations": {
                "title": "Read Feishu Plugin Settings",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "feishu_settings_update",
            "title": "Update Feishu Plugin Settings",
            "description": "Update structured plugin settings from Codex native plugin settings (`openai/settings`).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "set": {
                        "type": "object",
                        "description": "Changed setting key-value pairs.",
                        "properties": {
                            "default_limit": { "type": "integer", "minimum": 1, "maximum": 200 },
                            "language": { "type": "string", "enum": ["auto", "zh", "en"] },
                            "sync_mode": { "type": "string", "enum": ["background", "realtime"] },
                            "host_locale": { "type": "string" },
                            "mention_display": { "type": "object" }
                        },
                        "minProperties": 1,
                        "additionalProperties": false
                    }
                },
                "required": ["set"],
                "additionalProperties": false
            },
            "outputSchema": settings_update_output_schema(),
            "annotations": {
                "title": "Update Feishu Plugin Settings",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "feishu_find_contact",
            "description": "Search Feishu contacts (internal colleagues & external contacts) and group chats by Chinese name, pinyin, initials (e.g. 'lxx', 'zs'), email, or '#group'. Empty query returns recently contacted people and groups.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Name, pinyin, initials, '#group', or '' for recent contacts & groups."
                    },
                    "include_chats": {
                        "type": "boolean",
                        "description": "Include group chats (default true)."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {
                "title": "Find Feishu Contact or Group",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "feishu_read_conversation",
            "description": "Read recent messages of a Feishu private chat or group as the authorized user. Always call this before answering or summarizing chat content.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Canonical URI (`feishu://conversation/<self>/<ou_...|oc_...>`, `feishu:user/ou_...`, `feishu:chat/oc_...`), raw open_id/chat_id, or unambiguous name/pinyin."
                    },
                    "limit": {
                        "type": "number",
                        "description": "Number of recent messages to read (default from config, max 100)."
                    }
                },
                "required": ["target"],
                "additionalProperties": false
            },
            "annotations": {
                "title": "Read Feishu Conversation",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "feishu_send_message",
            "description": "Send a Feishu message strictly as the authorized personal user (requires `im:message.send_as_user`). Defaults to plain text via `text`. When the user requests a Feishu card, freely design any valid Feishu Card JSON 2.0 object (`schema: \"2.0\"`, optional `header`, `body.elements`, etc.) and pass it via `card` (or pass `format: \"card\"` with `text` for a minimalist Markdown card). Never claim delivery without a returned message_id.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Canonical URI (`feishu://conversation/<self>/<ou_...|oc_...>`, `feishu:user/ou_...`, `feishu:chat/oc_...`), raw open_id/chat_id, or unambiguous name/pinyin."
                    },
                    "text": {
                        "type": "string",
                        "description": "Message body for plain text (or fallback Markdown card when `format: \"card\"` without `card`). Optional when `card` is provided."
                    },
                    "card": {
                        "type": "object",
                        "description": "Optional custom Feishu Card JSON 2.0 object freely designed by the agent for the content (with or without header/color template, markdown, hr, column_set, table, collapsible_panel, link button, etc.). When provided, automatically sends as an interactive card.",
                        "additionalProperties": true
                    },
                    "format": {
                        "type": "string",
                        "enum": ["text", "card"],
                        "description": "Defaults to 'text' (plain text). Pass 'card' (or provide `card` directly) only when the user asks to send as a Feishu card."
                    }
                },
                "required": ["target"],
                "additionalProperties": false
            },
            "annotations": {
                "title": "Send Feishu Message",
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "feishu_recall_message",
            "title": if en { "Recall Feishu Message" } else { "撤回飞书消息" },
            "description": "Recall (withdraw) a previously sent Feishu message as the authorized personal user (`--as user`). Obtain `message_id` (`om_...`) from `feishu_send_message` or `feishu_read_conversation`. Only call when the user explicitly requests recalling a specific message. Subject to Feishu sender/admin permissions and tenant recall time limits.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "message_id": {
                        "type": "string",
                        "description": "The Feishu message ID to recall (e.g. `om_...`), returned by `feishu_send_message` or shown in `feishu_read_conversation`."
                    }
                },
                "required": ["message_id"],
                "additionalProperties": false
            },
            "annotations": {
                "title": if en { "Recall Feishu Message" } else { "撤回飞书消息" },
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "feishu_list_chat_members",
            "description": "List members of a Feishu group chat and cache them locally.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": {
                        "type": "string",
                        "description": "Group URI (`feishu://conversation/.../oc_...`, `feishu:chat/oc_...`), raw chat_id, or group name."
                    }
                },
                "required": ["target"],
                "additionalProperties": false
            },
            "annotations": {
                "title": "List Feishu Group Members",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "feishu_auth_status",
            "description": "Check Feishu personal lark-cli authorization status, missing scopes (including `im:message.send_as_user`), and local cache counts.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": {
                "title": "Check Feishu Auth Status",
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }),
        json!({
            "name": "feishu_authorize",
            "title": auth_title,
            "description": "Start Feishu personal Device Flow authorization via lark-cli (opens browser & returns verification URL, confirmation code, and QR PNG data URL).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scopes": {
                        "type": "string",
                        "description": "Optional space-separated extra scopes (e.g. 'im:message.send_as_user')."
                    }
                },
                "additionalProperties": false
            },
            "annotations": {
                "title": auth_title,
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": true
            }
        }),
        json!({
            "name": "feishu_probe",
            "title": sync_title,
            "description": "Verify Feishu connection and sync recently active contacts & group chats into local cache.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false },
            "annotations": {
                "title": sync_title,
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": true
            }
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feishu::RecentConversation;
    use crate::store::{ChatRecord, PersonRecord};
    use tempfile::tempdir;

    #[tokio::test]
    async fn initialize_advertises_mentions_settings_and_mcp_app_resource() {
        let dir = tempdir().unwrap();
        let svc = HubService::new(dir.path().to_path_buf());
        svc.store.set_self_open_id("ou_self_001");
        svc.store.apply_recent_conversations(vec![
            RecentConversation::Chat(ChatRecord {
                chat_id: "oc_grp_1".into(),
                name: "项目对接群".into(),
                description: Some("日常沟通".into()),
                member_count: Some(12),
                is_external: false,
                avatar_url: None,
                active_rank: Some(0),
                last_used_at: None,
                last_message_preview: Some("[图片]".into()),
                last_message_at: Some(now_ms()),
            }),
            RecentConversation::Person(PersonRecord {
                open_id: "ou_zs".into(),
                name: "张三".into(),
                en_name: None,
                email: Some("zs@example.com".into()),
                department: Some("产品部".into()),
                is_external: false,
                p2p_chat_id: Some("oc_p2p_1".into()),
                avatar_url: None,
                chat_recency_hint: true,
                active_rank: Some(1),
                last_used_at: None,
                last_message_preview: Some("[链接]".into()),
                last_message_at: Some(now_ms()),
            }),
        ]);

        // 1. Verify initialize advertises openai/mentions AND openai/settings
        let init = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            init.pointer("/result/capabilities/extensions/openai~1mentions/searchTool")
                .and_then(|v| v.as_str()),
            Some("feishu_mention_search")
        );
        assert_eq!(
            init.pointer("/result/capabilities/extensions/openai~1settings/readTool")
                .and_then(|v| v.as_str()),
            Some("feishu_settings_read")
        );
        assert_eq!(
            init.pointer("/result/capabilities/extensions/openai~1settings/updateTool")
                .and_then(|v| v.as_str()),
            Some("feishu_settings_update")
        );

        // 2. Verify MCP App HTML resource
        let rsrc = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 2,
                "method": "resources/read",
                "params": { "uri": SETTINGS_RESOURCE_URI }
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            rsrc.pointer("/result/contents/0/mimeType").and_then(|v| v.as_str()),
            Some(MCP_APP_MIME)
        );
        assert!(
            rsrc.pointer("/result/contents/0/text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .contains("飞书通讯")
        );

        // 3. Verify openai/settings read & update roundtrip
        let read_res = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "feishu_settings_read", "arguments": {} }
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            read_res
                .pointer("/result/structuredContent/layout/0/kind")
                .and_then(|v| v.as_str()),
            Some("group")
        );
        assert_eq!(
            read_res
                .pointer("/result/structuredContent/layout/0/items/0/kind")
                .and_then(|v| v.as_str()),
            Some("tool")
        );
        assert_eq!(
            read_res
                .pointer("/result/structuredContent/layout/0/items/0/tool")
                .and_then(|v| v.as_str()),
            Some("feishu_open_settings")
        );
        assert_eq!(
            read_res
                .pointer("/result/structuredContent/schema/properties")
                .and_then(|v| v.as_object())
                .map(|m| m.len()),
            Some(0)
        );

        let upd_res = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "feishu_settings_update",
                    "arguments": { "set": { "default_limit": 50, "sync_mode": "realtime" } }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            upd_res
                .pointer("/result/structuredContent/values/default_limit")
                .and_then(|v| v.as_u64()),
            Some(50)
        );
        assert_eq!(
            upd_res
                .pointer("/result/structuredContent/values/sync_mode")
                .and_then(|v| v.as_str()),
            Some("realtime")
        );
        // Restore background mode for mention_search test so unit test stays offline/instant
        svc.update_config(|c| c.sync_mode = SyncMode::Background).unwrap();

        // 4. Verify mention search returns resource_links in both Zh and En
        svc.store.set_self_open_id("ou_self_001");
        svc.update_config(|c| c.language = Language::Zh).unwrap();
        let res = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": {
                    "name": "feishu_mention_search",
                    "arguments": { "query": "" }
                }
            }),
        )
        .await
        .unwrap();
        let items = res
            .pointer("/result/structuredContent/items")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["uri"], "feishu://conversation/ou_self_001/oc_grp_1");
        assert_eq!(items[0]["title"], "群聊 · 项目对接群");
        assert!(
            items[0]["description"]
                .as_str()
                .unwrap_or("")
                .starts_with("[图片]\u{00A0}\u{00A0}")
        );
        assert_eq!(items[1]["uri"], "feishu://conversation/ou_self_001/ou_zs");
        assert_eq!(items[1]["title"], "私聊 · 张三");

        // Switch to English and verify immediate localization
        let _ = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": "feishu_settings_update",
                    "arguments": { "set": { "language": "en" } }
                }
            }),
        )
        .await
        .unwrap();
        let res_en = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": "feishu_mention_search",
                    "arguments": { "query": "" }
                }
            }),
        )
        .await
        .unwrap();
        let items_en = res_en
            .pointer("/result/structuredContent/items")
            .and_then(|v| v.as_array())
            .unwrap();
        assert_eq!(items_en[0]["title"], "Group · 项目对接群");
        assert!(
            items_en[0]["description"]
                .as_str()
                .unwrap_or("")
                .starts_with("[Image]\u{00A0}\u{00A0}")
        );
        assert_eq!(items_en[1]["title"], "DM · 张三");

        // 5. Verify feishu_recall_message tool schema & empty message_id validation
        let tools_res = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 8,
                "method": "tools/list",
                "params": {}
            }),
        )
        .await
        .unwrap();
        let tools = tools_res
            .pointer("/result/tools")
            .and_then(|v| v.as_array())
            .unwrap();
        let recall_tool = tools
            .iter()
            .find(|t| t["name"] == "feishu_recall_message")
            .expect("feishu_recall_message tool registered");
        assert_eq!(
            recall_tool.pointer("/annotations/destructiveHint"),
            Some(&Value::Bool(true))
        );
        let recall_err = handle_jsonrpc(
            &svc,
            json!({
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {
                    "name": "feishu_recall_message",
                    "arguments": { "message_id": "   " }
                }
            }),
        )
        .await
        .unwrap();
        assert_eq!(recall_err.pointer("/result/isError"), Some(&Value::Bool(true)));
    }
}
