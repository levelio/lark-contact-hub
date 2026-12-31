use crate::config::{AppConfig, MessageFormat};
use crate::store::{ChatRecord, PersonRecord, RefKind};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;

const REQUIRED_CLI_SCOPES: &[&str] = &[
    "contact:user:search",
    "im:message",
    "im:message:readonly",
    "im:message.send_as_user",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuthStatus {
    pub cli_installed: bool,
    pub cli_path: Option<String>,
    pub configured: bool,
    pub authorized: bool,
    pub user_name: Option<String>,
    pub user_open_id: Option<String>,
    pub missing_scopes: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceLoginStart {
    pub mode: String,
    pub verification_url: String,
    pub user_code: Option<String>,
    pub device_code: Option<String>,
    pub qr_image_path: Option<PathBuf>,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationTarget {
    pub kind: RefKind,
    pub id: String,
    pub name: String,
    pub department: Option<String>,
    pub member_count: Option<u32>,
    pub is_external: bool,
    pub p2p_chat_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadConversationResult {
    pub target: ConversationTarget,
    pub transcript: String,
    pub count: usize,
    pub truncated: bool,
    pub resolved_chat_id: Option<String>,
    pub last_message_preview: Option<String>,
    pub last_message_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendMessageResult {
    pub target: ConversationTarget,
    pub message_id: Option<String>,
    pub chat_id: Option<String>,
    pub format: MessageFormat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallMessageResult {
    pub message_id: String,
}

#[derive(Debug, Clone)]
pub enum RecentConversation {
    Person(PersonRecord),
    Chat(ChatRecord),
}

pub struct LarkBackend;

impl LarkBackend {
    pub fn new(_data_dir: PathBuf) -> Self {
        Self
    }

    pub fn find_lark_cli(custom: Option<&str>) -> Option<PathBuf> {
        if let Some(c) = custom {
            let p = PathBuf::from(c.trim());
            if p.is_file() {
                return Some(p);
            }
        }
        let binary_name = if cfg!(windows) {
            "lark-cli.exe"
        } else {
            "lark-cli"
        };
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let candidate = dir.join(binary_name);
                if candidate.is_file() {
                    return Some(candidate);
                }
                #[cfg(windows)]
                {
                    let cmd = dir.join("lark-cli.cmd");
                    if cmd.is_file() {
                        return Some(cmd);
                    }
                }
            }
        }
        let mut extras: Vec<PathBuf> = vec![
            PathBuf::from("/opt/homebrew/bin/lark-cli"),
            PathBuf::from("/usr/local/bin/lark-cli"),
            PathBuf::from("/usr/bin/lark-cli"),
        ];
        if let Some(home) = dirs::home_dir() {
            extras.push(home.join(".local/bin/lark-cli"));
            extras.push(home.join(".npm-global/bin/lark-cli"));
            #[cfg(windows)]
            {
                extras.push(home.join("AppData/Roaming/npm/lark-cli.exe"));
                extras.push(home.join("AppData/Roaming/npm/lark-cli.cmd"));
            }
        }
        #[cfg(windows)]
        if let Ok(appdata) = std::env::var("APPDATA") {
            let npm_dir = PathBuf::from(appdata).join("npm");
            extras.push(npm_dir.join("lark-cli.exe"));
            extras.push(npm_dir.join("lark-cli.cmd"));
        }
        extras.into_iter().find(|p| p.is_file())
    }

    /// Run `lark-cli` and return raw parsed JSON even on non-zero exit (used by `auth check`).
    async fn run_cli_raw(&self, cfg: &AppConfig, args: &[&str]) -> Result<(bool, Value, String)> {
        let bin = Self::find_lark_cli(cfg.lark_cli_path.as_deref())
            .ok_or_else(|| anyhow!("未找到 lark-cli，请先安装：npm install -g @larksuite/cli"))?;

        #[cfg(windows)]
        let mut cmd = {
            let is_batch = bin
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
                .unwrap_or(false);
            if is_batch {
                let mut c = Command::new("cmd");
                c.arg("/C").arg(&bin);
                c
            } else {
                Command::new(&bin)
            }
        };
        #[cfg(not(windows))]
        let mut cmd = Command::new(&bin);
        if let Some(profile) = cfg.lark_profile.as_deref().filter(|s| !s.trim().is_empty()) {
            cmd.arg("--profile").arg(profile.trim());
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let output = cmd
            .output()
            .await
            .with_context(|| format!("failed to execute {}", bin.display()))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let parsed =
            serde_json::from_str::<Value>(&stdout).unwrap_or_else(|_| json!({ "raw": stdout }));
        Ok((output.status.success(), parsed, stderr))
    }

    async fn run_cli(&self, cfg: &AppConfig, args: &[&str]) -> Result<Value> {
        let (ok_status, parsed, stderr) = self.run_cli_raw(cfg, args).await?;
        if parsed.get("ok") == Some(&Value::Bool(false)) {
            let msg = parsed
                .pointer("/error/message")
                .and_then(|v| v.as_str())
                .or_else(|| parsed.pointer("/error/hint").and_then(|v| v.as_str()))
                .unwrap_or("lark-cli command failed");
            bail!("{msg}");
        }
        if !ok_status && parsed.get("raw").is_some() {
            let raw = parsed.get("raw").and_then(|v| v.as_str()).unwrap_or("");
            let detail = if !stderr.is_empty() {
                stderr
            } else {
                raw.to_string()
            };
            bail!(
                "lark-cli 失败: {}",
                detail.chars().take(280).collect::<String>()
            );
        }
        Ok(parsed)
    }

    pub async fn auth_status(&self, cfg: &AppConfig) -> AuthStatus {
        let cli_path = Self::find_lark_cli(cfg.lark_cli_path.as_deref());
        let Some(ref path) = cli_path else {
            return AuthStatus {
                cli_installed: false,
                cli_path: None,
                configured: false,
                authorized: false,
                user_name: None,
                user_open_id: None,
                missing_scopes: REQUIRED_CLI_SCOPES.iter().map(|s| (*s).to_string()).collect(),
                error: Some("未检测到 lark-cli，请运行 npm install -g @larksuite/cli".into()),
            };
        };

        match self.run_cli(cfg, &["whoami"]).await {
            Ok(v) => {
                let ready = v.get("tokenStatus").and_then(|x| x.as_str()) == Some("ready")
                    || v.get("available") == Some(&Value::Bool(true));
                let user_name = v
                    .pointer("/onBehalfOf/userName")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
                let user_open_id = v
                    .pointer("/onBehalfOf/openId")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string());
                let configured = v.get("appId").and_then(|x| x.as_str()).is_some() || ready;
                let missing_scopes = if ready {
                    self.detect_missing_cli_scopes(cfg).await
                } else {
                    REQUIRED_CLI_SCOPES.iter().map(|s| (*s).to_string()).collect()
                };
                AuthStatus {
                    cli_installed: true,
                    cli_path: Some(path.display().to_string()),
                    configured,
                    authorized: ready,
                    user_name,
                    user_open_id,
                    missing_scopes,
                    error: None,
                }
            }
            Err(err) => AuthStatus {
                cli_installed: true,
                cli_path: Some(path.display().to_string()),
                configured: false,
                authorized: false,
                user_name: None,
                user_open_id: None,
                missing_scopes: REQUIRED_CLI_SCOPES.iter().map(|s| (*s).to_string()).collect(),
                error: Some(err.to_string()),
            },
        }
    }

    async fn detect_missing_cli_scopes(&self, cfg: &AppConfig) -> Vec<String> {
        let scopes = REQUIRED_CLI_SCOPES.join(" ");
        if let Ok((_, v, _)) = self
            .run_cli_raw(cfg, &["auth", "check", "--scope", &scopes, "--json"])
            .await
            && let Some(arr) = v.get("missing").and_then(|x| x.as_array())
        {
            return arr
                .iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect();
        }
        vec![]
    }

    /// Initiate personal authorization via `lark-cli` Device Flow.
    pub async fn start_login(
        &self,
        cfg: &AppConfig,
        extra_scopes: Option<&str>,
    ) -> Result<DeviceLoginStart> {
        let v = if let Some(s) = extra_scopes.map(|s| s.trim()).filter(|s| !s.is_empty()) {
            self.run_cli(cfg, &["auth", "login", "--scope", s, "--no-wait", "--json"])
                .await?
        } else {
            self.run_cli(
                cfg,
                &[
                    "auth",
                    "login",
                    "--domain",
                    "im,contact",
                    "--scope",
                    "im:message.send_as_user",
                    "--no-wait",
                    "--json",
                ],
            )
            .await?
        };
        let url = v
            .get("verification_uri_complete")
            .or_else(|| v.get("verification_url"))
            .or_else(|| v.pointer("/data/verification_uri_complete"))
            .or_else(|| v.pointer("/data/verification_url"))
            .and_then(|x| x.as_str())
            .ok_or_else(|| anyhow!("lark-cli 未返回授权链接: {v}"))?
            .to_string();
        let user_code = v
            .get("user_code")
            .or_else(|| v.pointer("/data/user_code"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                url.split("user_code=")
                    .nth(1)
                    .map(|s| s.split('&').next().unwrap_or(s).to_string())
            });
        let device_code = v
            .get("device_code")
            .or_else(|| v.pointer("/data/device_code"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());

        #[cfg(unix)]
        let qr_path = PathBuf::from("/tmp/lark-contact-hub-login-qr.png");
        #[cfg(not(unix))]
        let qr_path = std::env::temp_dir().join("lark-contact-hub-login-qr.png");
        let qr_out = qr_path.to_string_lossy().to_string();
        let qr_image_path = match self
            .run_cli_raw(
                cfg,
                &["auth", "qrcode", &url, "--output", &qr_out, "--size", "256"],
            )
            .await
        {
            Ok((true, _, _)) if qr_path.is_file() => Some(qr_path),
            _ => None,
        };

        let _ = open::that(&url);
        Ok(DeviceLoginStart {
            mode: "lark_cli_device_flow".into(),
            verification_url: url,
            user_code,
            device_code,
            qr_image_path,
            note: "已打开飞书授权页面，也可以直接用飞书 App 扫描下方二维码确认授权。".into(),
        })
    }

    pub async fn poll_device_login(&self, cfg: &AppConfig, device_code: &str) -> Result<Value> {
        self.run_cli(
            cfg,
            &["auth", "login", "--device-code", device_code, "--json"],
        )
        .await
    }

    /// Unified list of recent Feishu conversations (BOTH p2p people and group chats)
    /// ordered by real Feishu `active_time` descending.
    pub async fn list_recent_conversations(
        &self,
        cfg: &AppConfig,
        first_page: impl Fn(Vec<RecentConversation>),
    ) -> Result<Vec<RecentConversation>> {
        // Bound work even if a server keeps returning new tokens indefinitely.
        self.list_recent_conversations_paged(cfg, 50, 100, first_page).await
    }

    pub async fn list_recent_conversations_paged(
        &self,
        cfg: &AppConfig,
        max_pages: usize,
        page_size: usize,
        first_page: impl Fn(Vec<RecentConversation>),
    ) -> Result<Vec<RecentConversation>> {
        let mut tokens = HashSet::new();
        let mut seen = HashSet::new();
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        let mut rank: usize = 0;
        let page_size_str = page_size.clamp(1, 100).to_string();

        for page in 0..max_pages {
            let mut args = vec![
                "im",
                "+chat-list",
                "--types=p2p,group",
                "--sort",
                "active_time",
                "--as",
                "user",
                "--page-size",
                &page_size_str,
                "--format",
                "json",
            ];
            if cfg.mention_display.exclude_muted {
                args.push("--exclude-muted");
            }
            let pt_owned: String;
            if let Some(ref pt) = page_token {
                pt_owned = pt.clone();
                args.push("--page-token");
                args.push(&pt_owned);
            }

            let v = self.run_cli(cfg, &args).await?;
            let items = v
                .pointer("/data/chats")
                .or_else(|| v.pointer("/data/items"))
                .or_else(|| v.get("chats"))
                .and_then(|x| x.as_array());

            if let Some(arr) = items {
                for item in arr {
                    let chat_mode = item
                        .get("chat_mode")
                        .and_then(|x| x.as_str())
                        .unwrap_or("group");
                    let chat_id = match item.get("chat_id").and_then(|x| x.as_str()) {
                        Some(id) if !id.is_empty() => id.to_string(),
                        _ => continue,
                    };
                    let name = match item.get("name").and_then(|x| x.as_str()) {
                        Some(n) if !n.is_empty() => n.to_string(),
                        _ => continue,
                    };
                    if !seen.insert(chat_id.clone()) {
                        continue;
                    }
                    let is_external = item
                        .get("external")
                        .or_else(|| item.get("is_external"))
                        .and_then(|x| x.as_bool())
                        .unwrap_or(false);

                    let avatar_url = extract_avatar_url(item);

                    if chat_mode == "p2p" {
                        let target_type = item
                            .get("p2p_target_type")
                            .and_then(|x| x.as_str())
                            .unwrap_or("");
                        if target_type != "user" {
                            continue;
                        }
                        let Some(open_id) = item
                            .get("p2p_target_id")
                            .and_then(|x| x.as_str())
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        all.push(RecentConversation::Person(PersonRecord {
                            open_id: open_id.to_string(),
                            name,
                            en_name: None,
                            email: None,
                            department: None,
                            is_external,
                            p2p_chat_id: Some(chat_id),
                            avatar_url,
                            chat_recency_hint: true,
                            active_rank: Some(rank),
                            last_used_at: None,
                            last_message_preview: None,
                            last_message_at: None,
                        }));
                        rank += 1;
                    } else {
                        let description = item
                            .get("description")
                            .and_then(|x| x.as_str())
                            .map(|s| s.trim())
                            .filter(|s| !s.is_empty())
                            .map(|s| s.to_string());
                        let member_count = item
                            .get("member_count")
                            .and_then(|x| x.as_u64())
                            .map(|n| n as u32);
                        all.push(RecentConversation::Chat(ChatRecord {
                            chat_id,
                            name,
                            description,
                            member_count,
                            is_external,
                            avatar_url,
                            active_rank: Some(rank),
                            last_used_at: None,
                            last_message_preview: None,
                            last_message_at: None,
                        }));
                        rank += 1;
                    }
                }
            }

            let has_more = v
                .pointer("/data/has_more")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            page_token = v
                .pointer("/data/page_token")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            if !has_more || page + 1 == max_pages {
                break;
            }
            if page == 0 {
                first_page(all.clone());
            }
            let token = page_token.as_ref().context("missing conversation page token")?;
            if !tokens.insert(token.clone()) {
                bail!("repeated conversation page token");
            }
        }

        Ok(all)
    }

    /// Search ALL Feishu users (internal + external via `contact +search-user`,
    /// falling back to `/search/v1/user`).
    pub async fn search_users_online(
        &self,
        cfg: &AppConfig,
        query: &str,
    ) -> Result<Vec<PersonRecord>> {
        let q = query.trim();
        if q.is_empty() {
            return Ok(vec![]);
        }
        if let Ok(v) = self
            .run_cli(
                cfg,
                &[
                    "contact",
                    "+search-user",
                    "--query",
                    q,
                    "--as",
                    "user",
                    "--page-size",
                    "30",
                    "--format",
                    "json",
                ],
            )
            .await
        {
            let people = parse_cli_users(&v);
            if !people.is_empty() {
                return Ok(people);
            }
        }
        let params = json!({ "query": q, "page_size": 30 }).to_string();
        let v = self
            .run_cli(
                cfg,
                &["api", "GET", "/open-apis/search/v1/user", "--params", &params],
            )
            .await?;
        Ok(parse_search_v1_users(&v))
    }

    /// Enumerate people the user has previously chatted with (internal + external),
    /// enriching department / email / p2p_chat_id metadata.
    pub async fn list_chatted_users(&self, cfg: &AppConfig) -> Result<Vec<PersonRecord>> {
        let v = self
            .run_cli(
                cfg,
                &[
                    "contact",
                    "+search-user",
                    "--has-chatted",
                    "--as",
                    "user",
                    "--page-size",
                    "30",
                    "--format",
                    "json",
                ],
            )
            .await?;
        Ok(parse_cli_users(&v))
    }

    /// Search visible group chats (or list recent active chats when query is empty).
    pub async fn search_chats_online(
        &self,
        cfg: &AppConfig,
        query: &str,
    ) -> Result<Vec<ChatRecord>> {
        let q = query.trim();
        if !q.is_empty()
            && let Ok(v) = self
                .run_cli(
                    cfg,
                    &[
                        "im",
                        "+chat-search",
                        "--query",
                        q,
                        "--as",
                        "user",
                        "--page-size",
                        "30",
                        "--format",
                        "json",
                    ],
                )
                .await
        {
            let chats = parse_chats(&v);
            if !chats.is_empty() {
                return Ok(chats);
            }
        }
        let mut all = Vec::new();
        let mut page_token: Option<String> = None;
        for _ in 0..5 {
            let mut params = json!({ "page_size": 100, "sort_type": "ByActiveTimeDesc" });
            if let Some(ref pt) = page_token {
                params["page_token"] = Value::String(pt.clone());
            }
            let pstr = params.to_string();
            let v = self
                .run_cli(
                    cfg,
                    &["api", "GET", "/open-apis/im/v1/chats", "--params", &pstr],
                )
                .await?;
            all.extend(parse_chats(&v));
            let has_more = v
                .pointer("/data/has_more")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            page_token = v
                .pointer("/data/page_token")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            if !has_more || page_token.is_none() {
                break;
            }
        }
        Ok(all)
    }

    pub async fn list_chat_members(
        &self,
        cfg: &AppConfig,
        chat_id: &str,
    ) -> Result<Vec<PersonRecord>> {
        let v = self
            .run_cli(
                cfg,
                &[
                    "im",
                    "+chat-members-list",
                    "--chat-id",
                    chat_id,
                    "--as",
                    "user",
                    "--member-id-type",
                    "open_id",
                    "--page-all",
                    "--format",
                    "json",
                ],
            )
            .await?;
        let mut out = Vec::new();
        let buckets = [
            v.pointer("/data/users"),
            v.pointer("/users"),
            v.pointer("/data/items"),
        ];
        for bucket in buckets.into_iter().flatten() {
            if let Some(arr) = bucket.as_array() {
                for item in arr {
                    let open_id = item
                        .get("open_id")
                        .or_else(|| item.get("member_id"))
                        .and_then(|x| x.as_str());
                    let name = item.get("name").and_then(|x| x.as_str());
                    if let (Some(id), Some(name)) = (open_id, name) {
                        out.push(PersonRecord {
                            open_id: id.to_string(),
                            name: name.to_string(),
                            en_name: None,
                            email: None,
                            department: None,
                            is_external: item
                                .get("is_external")
                                .or_else(|| item.get("is_cross_tenant"))
                                .and_then(|x| x.as_bool())
                                .unwrap_or(false),
                            p2p_chat_id: None,
                            avatar_url: extract_avatar_url(item),
                            chat_recency_hint: false,
                            active_rank: None,
                            last_used_at: None,
                            last_message_preview: None,
                            last_message_at: None,
                        });
                    }
                }
            }
        }
        Ok(out)
    }

    pub async fn read_conversation(
        &self,
        cfg: &AppConfig,
        target: ConversationTarget,
        limit: usize,
        known_names: &HashMap<String, String>,
        self_open_id: Option<&str>,
    ) -> Result<ReadConversationResult> {
        let capped = limit.clamp(1, 100);
        let page_size = capped.min(50).to_string();
        let mut args = vec![
            "im",
            "+chat-messages-list",
            "--as",
            "user",
            "--order",
            "desc",
            "--page-size",
            &page_size,
            "--no-reactions",
            "--format",
            "json",
        ];
        let chat_id_owned: String;
        let user_id_owned: String;
        if target.kind == RefKind::Chat {
            chat_id_owned = target.id.clone();
            args.push("--chat-id");
            args.push(&chat_id_owned);
        } else if let Some(ref cid) = target.p2p_chat_id {
            chat_id_owned = cid.clone();
            args.push("--chat-id");
            args.push(&chat_id_owned);
        } else {
            user_id_owned = target.id.clone();
            args.push("--user-id");
            args.push(&user_id_owned);
        }

        let v = self.run_cli(cfg, &args).await?;
        let resolved_chat_id = v
            .pointer("/data/chat_id")
            .or_else(|| v.get("chat_id"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string())
            .or_else(|| target.p2p_chat_id.clone());

        let mut raw_items = v
            .pointer("/data/messages")
            .or_else(|| v.pointer("/data/items"))
            .or_else(|| v.get("messages"))
            .and_then(|x| x.as_array())
            .cloned()
            .unwrap_or_default();

        raw_items.sort_by_key(message_sort_ts);
        let truncated = raw_items.len() >= capped;
        if raw_items.len() > capped {
            raw_items = raw_items.split_off(raw_items.len() - capped);
        }
        let (last_message_preview, last_message_at) = raw_items
            .last()
            .map(|m| (Some(format_message_preview(m)), Some(message_sort_ts(m))))
            .unwrap_or((None, None));
        let transcript = render_messages(&raw_items, known_names, self_open_id);
        Ok(ReadConversationResult {
            target,
            count: raw_items.len(),
            transcript: if transcript.is_empty() {
                "（这个会话还没有消息）".into()
            } else {
                transcript
            },
            truncated,
            resolved_chat_id,
            last_message_preview,
            last_message_at,
        })
    }

    /// Fetch only the single most recent message of a chat for mention preview caching.
    pub async fn fetch_latest_message(
        &self,
        cfg: &AppConfig,
        chat_id: &str,
    ) -> Result<Option<(String, i64)>> {
        let v = self
            .run_cli(
                cfg,
                &[
                    "im",
                    "+chat-messages-list",
                    "--chat-id",
                    chat_id,
                    "--as",
                    "user",
                    "--order",
                    "desc",
                    "--page-size",
                    "1",
                    "--no-reactions",
                    "--format",
                    "json",
                ],
            )
            .await?;
        let msg = v
            .pointer("/data/messages/0")
            .or_else(|| v.pointer("/data/items/0"))
            .or_else(|| v.pointer("/messages/0"));
        let Some(msg) = msg else {
            return Ok(None);
        };
        let preview = format_message_preview(msg);
        let ts = message_sort_ts(msg);
        Ok(Some((preview, ts)))
    }

    /// Send a message strictly as the authorized personal user (`--as user`, requires `im:message.send_as_user`).
    pub async fn send_message(
        &self,
        cfg: &AppConfig,
        target: ConversationTarget,
        text: Option<&str>,
        card_json: Option<&str>,
        format: MessageFormat,
    ) -> Result<SendMessageResult> {
        let mut args = vec!["im", "+messages-send", "--as", "user", "--format", "json"];
        let id_arg = target.id.clone();
        if target.kind == RefKind::Chat {
            args.push("--chat-id");
            args.push(&id_arg);
        } else {
            args.push("--user-id");
            args.push(&id_arg);
        }
        let card_owned: String;
        let text_owned: String;
        if let Some(raw_card) = card_json {
            card_owned = raw_card.to_string();
            args.push("--msg-type");
            args.push("interactive");
            args.push("--content");
            args.push(&card_owned);
        } else if format == MessageFormat::Card {
            let body_text = text.map(|s| s.trim()).unwrap_or("");
            if body_text.is_empty() {
                bail!("卡片内容不能为空（请提供 card JSON 或 text）");
            }
            card_owned = build_card_content(body_text);
            args.push("--msg-type");
            args.push("interactive");
            args.push("--content");
            args.push(&card_owned);
        } else {
            let body_text = text.map(|s| s.trim()).unwrap_or("");
            if body_text.is_empty() {
                bail!("消息内容不能为空");
            }
            text_owned = body_text.to_string();
            args.push("--text");
            args.push(&text_owned);
        }
        let v = self.run_cli(cfg, &args).await?;
        let message_id = v
            .pointer("/data/message_id")
            .or_else(|| v.get("message_id"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        let chat_id = v
            .pointer("/data/chat_id")
            .or_else(|| v.get("chat_id"))
            .and_then(|x| x.as_str())
            .map(|s| s.to_string());
        Ok(SendMessageResult {
            target,
            message_id,
            chat_id,
            format,
        })
    }

    /// Recall (withdraw) a sent message strictly as the authorized personal user
    /// (`lark-cli im messages delete --message-id <id> --as user --yes`).
    /// Requires `im:message` or `im:message:recall` and is subject to Feishu's recall window.
    pub async fn recall_message(
        &self,
        cfg: &AppConfig,
        message_id: &str,
    ) -> Result<RecallMessageResult> {
        let id = message_id.trim();
        if id.is_empty() {
            bail!("message_id 不能为空");
        }
        let args = [
            "im",
            "messages",
            "delete",
            "--message-id",
            id,
            "--as",
            "user",
            "--yes",
            "--format",
            "json",
        ];
        let _ = self.run_cli(cfg, &args).await?;
        Ok(RecallMessageResult {
            message_id: id.to_string(),
        })
    }
}

pub fn build_card_content(text: &str) -> String {
    json!({
        "schema": "2.0",
        "body": { "elements": [{ "tag": "markdown", "content": text }] }
    })
    .to_string()
}

fn parse_cli_users(v: &Value) -> Vec<PersonRecord> {
    let arr = v
        .pointer("/data/users")
        .or_else(|| v.get("users"))
        .and_then(|x| x.as_array());
    let Some(arr) = arr else {
        return vec![];
    };
    arr.iter()
        .filter_map(|u| {
            let open_id = u.get("open_id").and_then(|x| x.as_str())?.to_string();
            let name = u
                .get("localized_name")
                .or_else(|| u.get("name"))
                .or_else(|| u.get("en_name"))
                .and_then(|x| x.as_str())
                .unwrap_or(&open_id)
                .to_string();
            let en_name = u
                .get("en_name")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string());
            let email = u
                .get("enterprise_email")
                .or_else(|| u.get("email"))
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let department = u
                .get("department")
                .or_else(|| u.get("department_name"))
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let is_external = u
                .get("is_external")
                .or_else(|| u.get("is_cross_tenant"))
                .or_else(|| u.get("external"))
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let p2p_chat_id = u
                .get("p2p_chat_id")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let has_chatted = u
                .get("has_chatted")
                .and_then(|x| x.as_bool())
                .unwrap_or(false);
            let chat_recency_hint = has_chatted
                || u.get("chat_recency_hint")
                    .map(|x| {
                        !x.is_null()
                            && x != &Value::Bool(false)
                            && x != &Value::String(String::new())
                    })
                    .unwrap_or(false);
            Some(PersonRecord {
                open_id,
                name,
                en_name,
                email,
                department,
                is_external,
                p2p_chat_id,
                avatar_url: extract_avatar_url(u),
                chat_recency_hint,
                active_rank: None,
                last_used_at: None,
                last_message_preview: None,
                last_message_at: None,
            })
        })
        .collect()
}

fn parse_search_v1_users(v: &Value) -> Vec<PersonRecord> {
    let arr = v
        .pointer("/data/users")
        .or_else(|| v.get("users"))
        .and_then(|x| x.as_array());
    let Some(arr) = arr else {
        return vec![];
    };
    arr.iter()
        .filter_map(|u| {
            let open_id = u.get("open_id").and_then(|x| x.as_str())?.to_string();
            let name = u
                .get("name")
                .or_else(|| u.get("en_name"))
                .and_then(|x| x.as_str())
                .unwrap_or(&open_id)
                .to_string();
            Some(PersonRecord {
                open_id,
                name,
                en_name: u
                    .get("en_name")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_string()),
                email: None,
                department: None,
                is_external: false,
                p2p_chat_id: None,
                avatar_url: extract_avatar_url(u),
                chat_recency_hint: false,
                active_rank: None,
                last_used_at: None,
                last_message_preview: None,
                last_message_at: None,
            })
        })
        .collect()
}

fn parse_chats(v: &Value) -> Vec<ChatRecord> {
    let arr = v
        .pointer("/data/chats")
        .or_else(|| v.pointer("/data/items"))
        .or_else(|| v.get("chats"))
        .and_then(|x| x.as_array());
    let Some(arr) = arr else {
        return vec![];
    };
    arr.iter()
        .filter_map(|c| {
            let chat_id = c.get("chat_id").and_then(|x| x.as_str())?.to_string();
            let name = c.get("name").and_then(|x| x.as_str())?.to_string();
            if name.is_empty() {
                return None;
            }
            let description = c
                .get("description")
                .and_then(|x| x.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            let member_count = c
                .get("member_count")
                .and_then(|x| x.as_u64())
                .map(|n| n as u32);
            let is_external = c.get("external").and_then(|x| x.as_bool()).unwrap_or(false);
            Some(ChatRecord {
                chat_id,
                name,
                description,
                member_count,
                is_external,
                avatar_url: extract_avatar_url(c),
                active_rank: None,
                last_used_at: None,
                last_message_preview: None,
                last_message_at: None,
            })
        })
        .collect()
}

fn extract_avatar_url(v: &Value) -> Option<String> {
    v.get("avatar")
        .and_then(|a| {
            a.as_str()
                .or_else(|| a.get("avatar_72").and_then(|x| x.as_str()))
                .or_else(|| a.get("avatar_240").and_then(|x| x.as_str()))
                .or_else(|| a.get("avatar_origin").and_then(|x| x.as_str()))
        })
        .or_else(|| v.get("avatar_url").and_then(|x| x.as_str()))
        .map(|s| s.trim())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
        .map(|s| s.to_string())
}

fn message_sort_ts(msg: &Value) -> i64 {
    if let Some(s) = msg.get("create_time").and_then(|x| x.as_str()) {
        let trimmed = s.trim();
        if let Ok(n) = trimmed.parse::<i64>() {
            return if n > 1_000_000_000_000 { n } else { n * 1000 };
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return dt.timestamp_millis();
        }
        for fmt in ["%Y-%m-%d %H:%M:%S", "%Y-%m-%d %H:%M"] {
            if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt)
                && let Some(local_dt) = Local.from_local_datetime(&naive).earliest()
            {
                return local_dt.timestamp_millis();
            }
        }
    }
    if let Some(n) = msg.get("create_time").and_then(|x| x.as_i64()) {
        return if n > 1_000_000_000_000 { n } else { n * 1000 };
    }
    0
}

fn format_message_preview(msg: &Value) -> String {
    if msg.get("deleted").and_then(|x| x.as_bool()) == Some(true) {
        return "[已撤回]".to_string();
    }
    let msg_type = msg
        .get("msg_type")
        .or_else(|| msg.get("type"))
        .and_then(|x| x.as_str())
        .unwrap_or("unknown");

    if msg_type == "system" {
        return "[系统消息]".to_string();
    }
    let raw = extract_message_text(msg);
    let collapsed = raw
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim()
        .to_string();
    if collapsed.is_empty() {
        return match msg_type {
            "image" => "[图片]".into(),
            "interactive" => "[卡片]".into(),
            "file" => "[文件]".into(),
            "audio" => "[语音]".into(),
            "media" => "[视频]".into(),
            "sticker" => "[表情]".into(),
            "merge_forward" => "[合并转发]".into(),
            _ => "[消息]".into(),
        };
    }
    if collapsed.starts_with("![Image](") && collapsed.ends_with(')') {
        return "[图片]".into();
    }
    if (collapsed.starts_with("http://") || collapsed.starts_with("https://"))
        && !collapsed.contains(' ')
    {
        return "[链接]".into();
    }
    collapsed
}

fn format_ts(ms: i64) -> String {
    if ms <= 0 {
        return "--".into();
    }
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => dt.format("%m-%d %H:%M").to_string(),
        None => "--".into(),
    }
}

fn render_messages(
    items: &[Value],
    names: &HashMap<String, String>,
    self_open_id: Option<&str>,
) -> String {
    let mut lines = Vec::with_capacity(items.len());
    for msg in items {
        let sender_id = msg
            .pointer("/sender/id")
            .or_else(|| msg.pointer("/sender/open_id"))
            .and_then(|x| x.as_str());
        let sender_type = msg.pointer("/sender/sender_type").and_then(|x| x.as_str());
        let sender_name = msg.pointer("/sender/name").and_then(|x| x.as_str());
        let from = if sender_id.is_some() && sender_id == self_open_id {
            "我".to_string()
        } else if sender_type == Some("app") {
            sender_name.unwrap_or("机器人").to_string()
        } else if let Some(n) = sender_name {
            n.to_string()
        } else if let Some(id) = sender_id {
            names
                .get(id)
                .cloned()
                .unwrap_or_else(|| id.chars().take(10).collect())
        } else {
            "未知".to_string()
        };

        let ts = format_ts(message_sort_ts(msg));
        let msg_id = msg
            .get("message_id")
            .and_then(|x| x.as_str())
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let deleted = msg
            .get("deleted")
            .and_then(|x| x.as_bool())
            .unwrap_or(false);
        let raw_text = extract_message_text(msg);
        let text = if deleted {
            "[已撤回]".to_string()
        } else {
            raw_text.replace('\n', "\n    ")
        };
        if let Some(mid) = msg_id {
            lines.push(format!("[{ts}] [{mid}] {from}: {text}"));
        } else {
            lines.push(format!("[{ts}] {from}: {text}"));
        }
    }
    lines.join("\n")
}

fn extract_message_text(msg: &Value) -> String {
    let msg_type = msg
        .get("msg_type")
        .or_else(|| msg.get("type"))
        .and_then(|x| x.as_str())
        .unwrap_or("unknown");

    let raw_content = msg
        .pointer("/body/content")
        .or_else(|| msg.get("content"))
        .and_then(|x| x.as_str())
        .unwrap_or("");

    let parsed: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let mut text = match msg_type {
        "text" => parsed
            .get("text")
            .and_then(|x| x.as_str())
            .unwrap_or(raw_content)
            .to_string(),
        "post" => {
            if let Some(obj) = parsed.as_object() {
                let title = obj.get("title").and_then(|x| x.as_str()).unwrap_or("");
                let mut rows = Vec::new();
                if !title.is_empty() {
                    rows.push(title.to_string());
                }
                if let Some(blocks) = obj.get("content").and_then(|x| x.as_array()) {
                    for b in blocks {
                        if let Some(els) = b.as_array() {
                            let line: String = els
                                .iter()
                                .filter_map(|e| {
                                    e.get("text")
                                        .and_then(|x| x.as_str())
                                        .map(|s| s.to_string())
                                        .or_else(|| {
                                            e.get("href")
                                                .and_then(|x| x.as_str())
                                                .map(|s| s.to_string())
                                        })
                                        .or_else(|| {
                                            e.get("user_name")
                                                .and_then(|x| x.as_str())
                                                .map(|s| format!("@{s}"))
                                        })
                                })
                                .collect();
                            if !line.is_empty() {
                                rows.push(line);
                            }
                        }
                    }
                }
                format!("[富文本] {}", rows.join("\n"))
            } else {
                format!("[富文本] {raw_content}")
            }
        }
        "image" => "[图片]".into(),
        "file" => {
            let fname = parsed
                .get("file_name")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            format!("[文件] {fname}").trim().to_string()
        }
        "audio" => "[语音]".into(),
        "media" => "[视频]".into(),
        "sticker" => "[表情]".into(),
        "interactive" => "[卡片]".into(),
        "merge_forward" => "[合并转发]".into(),
        other => {
            if !raw_content.is_empty() && !raw_content.starts_with('{') {
                raw_content.to_string()
            } else {
                format!("[{other}]")
            }
        }
    };

    if let Some(mentions) = msg.get("mentions").and_then(|x| x.as_array()) {
        for m in mentions {
            if let Some(key) = m.get("key").and_then(|x| x.as_str())
                && !key.is_empty()
            {
                let label = m
                    .get("name")
                    .or_else(|| m.get("id"))
                    .and_then(|x| x.as_str())
                    .unwrap_or("某人");
                text = text.replace(key, &format!("@{label}"));
            }
        }
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn directory_follows_tokens_past_page_two_and_deduplicates() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let cli = dir.path().join("lark-cli");
        std::fs::write(&cli, r#"#!/bin/sh
case "$*" in
  *"--page-token second") echo '{"data":{"chats":[{"chat_id":"oc_a","name":"A"}],"has_more":true,"page_token":"third"}}' ;;
  *"--page-token third") echo '{"data":{"chats":[{"chat_id":"oc_b","name":"B","chat_mode":"p2p","p2p_target_type":"user","p2p_target_id":"ou_b"}]}}' ;;
  *) echo '{"data":{"chats":[{"chat_id":"oc_a","name":"A"}],"has_more":true,"page_token":"second"}}' ;;
esac
"#).unwrap();
        std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
        let cfg = AppConfig {
            lark_cli_path: Some(cli.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let backend = LarkBackend::new(dir.path().to_owned());
        let rows = backend.list_recent_conversations(&cfg, |page| assert_eq!(page.len(), 1))
            .await.unwrap();
        assert_eq!(rows.len(), 2);
        assert!(matches!(&rows[1], RecentConversation::Person(p) if p.active_rank == Some(1)));
    }

    #[test]
    fn render_messages_includes_message_id_and_handles_recalled() {
        let items = vec![
            json!({
                "message_id": "om_test_001",
                "msg_type": "text",
                "content": "{\"text\":\"hello world\"}",
                "create_time": "1735540000000",
                "sender": { "id": "ou_me", "sender_type": "user" },
                "deleted": false
            }),
            json!({
                "message_id": "om_test_002",
                "msg_type": "text",
                "content": "{\"text\":\"old\"}",
                "create_time": "1735540060000",
                "sender": { "id": "ou_me", "sender_type": "user" },
                "deleted": true
            }),
        ];
        let names = HashMap::new();
        let rendered = render_messages(&items, &names, Some("ou_me"));
        assert!(rendered.contains("[om_test_001] 我: hello world"));
        assert!(rendered.contains("[om_test_002] 我: [已撤回]"));
        assert_eq!(format_message_preview(&items[1]), "[已撤回]");
    }
}
