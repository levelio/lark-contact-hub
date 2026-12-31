use crate::config::{state_path, write_private_json};
use crate::feishu::RecentConversation;
use crate::pinyin::match_score;
use chrono::{DateTime, Local, TimeZone};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::SystemTime;

pub const PERSON_PREFIX: &str = "feishu:user/";
pub const CHAT_PREFIX: &str = "feishu:chat/";
pub const CONVERSATION_URI_PREFIX: &str = "feishu://conversation/";

const MAX_CACHED_PEOPLE: usize = 1000;
const MAX_CACHED_CHATS: usize = 2000;
const MAX_STORED_PREVIEW_CHARS: usize = 160;

pub fn person_ref(open_id: &str) -> String {
    format!("{PERSON_PREFIX}{open_id}")
}

pub fn chat_ref(chat_id: &str) -> String {
    format!("{CHAT_PREFIX}{chat_id}")
}

pub fn conversation_uri(self_open_id: Option<&str>, target_id: &str) -> String {
    let owner = self_open_id
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("me");
    format!("{CONVERSATION_URI_PREFIX}{owner}/{target_id}")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefKind {
    Person,
    Chat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRef {
    pub kind: RefKind,
    pub id: String,
}

/// Parse:
/// - `feishu://conversation/{self_open_id}/{ou_xxx|oc_xxx}`
/// - `feishu:user/{ou_xxx}` / `feishu:chat/{oc_xxx}`
/// - `[Name](feishu://conversation/...)` / `[Name](feishu:...)` / `@[Name](feishu:...)`
pub fn parse_ref(raw: &str) -> Option<ParsedRef> {
    let trimmed = raw.trim();
    let unwrapped = if (trimmed.starts_with('[') || trimmed.starts_with("@["))
        && trimmed.ends_with(')')
    {
        trimmed
            .find("](")
            .map(|idx| &trimmed[idx + 2..trimmed.len() - 1])
            .unwrap_or(trimmed)
    } else {
        trimmed
    };

    if let Some(rest) = unwrapped.strip_prefix(CONVERSATION_URI_PREFIX) {
        let target = rest.split('/').nth(1).unwrap_or("").trim();
        if target.starts_with("ou_") {
            return Some(ParsedRef {
                kind: RefKind::Person,
                id: target.to_string(),
            });
        }
        if target.starts_with("oc_") {
            return Some(ParsedRef {
                kind: RefKind::Chat,
                id: target.to_string(),
            });
        }
        return None;
    }

    if let Some(id) = unwrapped.strip_prefix(PERSON_PREFIX) {
        return (!id.is_empty()).then(|| ParsedRef {
            kind: RefKind::Person,
            id: id.to_string(),
        });
    }
    if let Some(id) = unwrapped.strip_prefix(CHAT_PREFIX) {
        return (!id.is_empty()).then(|| ParsedRef {
            kind: RefKind::Chat,
            id: id.to_string(),
        });
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonRecord {
    pub open_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub en_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    #[serde(default)]
    pub is_external: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p2p_chat_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub chat_recency_hint: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_rank: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRecord {
    pub chat_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member_count: Option<u32>,
    #[serde(default)]
    pub is_external: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_rank: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkspaceState {
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub self_open_id: Option<String>,
    #[serde(default)]
    pub people: Vec<PersonRecord>,
    #[serde(default)]
    pub chats: Vec<ChatRecord>,
    #[serde(default)]
    pub chats_updated_at: Option<i64>,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    All,
    People,
    Chats,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateKind {
    Person,
    Chat,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSection {
    Recent,
    People,
    Chats,
}

impl CandidateSection {
    pub fn label(self) -> &'static str {
        match self {
            Self::Recent => "最近联系",
            Self::People => "联系人",
            Self::Chats => "群组",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CandidateRow {
    pub kind: CandidateKind,
    pub id: String,
    pub name: String,
    pub ref_uri: String,
    pub section: CandidateSection,
    pub is_external: bool,
    pub department: Option<String>,
    pub email: Option<String>,
    pub chat_description: Option<String>,
    pub member_count: Option<u32>,
    pub avatar_url: Option<String>,
    pub right_meta: Option<String>,
    pub p2p_chat_id: Option<String>,
    pub last_message_preview: Option<String>,
    pub last_message_at: Option<i64>,
    pub score: i32,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn relative_age(ts_ms: Option<i64>, now: i64) -> Option<String> {
    let ts = ts_ms?;
    if ts <= 0 {
        return None;
    }
    let delta = (now - ts).max(0);
    let min = 60_000;
    let hr = 60 * min;
    let day = 24 * hr;
    if delta < min {
        return Some("刚刚".to_string());
    }
    if delta < hr {
        return Some(format!("{} 分钟前", delta / min));
    }
    if delta < day {
        return Some(format!("{} 小时前", delta / hr));
    }
    if delta < 7 * day {
        return Some(format!("{} 天前", delta / day));
    }
    let dt: DateTime<Local> = Local.timestamp_millis_opt(ts).single()?;
    Some(dt.format("%m-%d").to_string())
}

pub struct DirectoryStore {
    file: PathBuf,
    file_mtime: RwLock<Option<SystemTime>>,
    state: RwLock<WorkspaceState>,
}

impl DirectoryStore {
    pub fn open(data_dir: &Path) -> Self {
        let file = state_path(data_dir);
        let file_mtime = fs::metadata(&file).and_then(|m| m.modified()).ok();
        // Older running servers rewrite state.json from stale snapshots. Seed
        // the new cache once, without inheriting the old two-page freshness flag.
        let mut state = match fs::read_to_string(&file) {
            Ok(raw) => serde_json::from_str::<WorkspaceState>(&raw).unwrap_or_default(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let mut seed = fs::read_to_string(data_dir.join("state.json"))
                    .ok()
                    .and_then(|raw| serde_json::from_str::<WorkspaceState>(&raw).ok())
                    .unwrap_or_default();
                seed.chats_updated_at = None;
                seed
            }
            Err(_) => WorkspaceState::default(),
        };
        state.version = 2;
        Self {
            file,
            file_mtime: RwLock::new(file_mtime),
            state: RwLock::new(state),
        }
    }

    fn reload_if_changed(&self) {
        let disk_mtime = fs::metadata(&self.file).and_then(|m| m.modified()).ok();
        if disk_mtime.is_some() && disk_mtime != *self.file_mtime.read().unwrap() {
            let mut state = self.state.write().unwrap();
            self.reload_locked(&mut state);
        }
    }

    fn reload_locked(&self, state: &mut WorkspaceState) {
        let disk_mtime = fs::metadata(&self.file).and_then(|m| m.modified()).ok();
        if disk_mtime.is_some() && disk_mtime != *self.file_mtime.read().unwrap()
            && let Ok(raw) = fs::read_to_string(&self.file)
            && let Ok(fresh) = serde_json::from_str::<WorkspaceState>(&raw)
        {
            *state = fresh;
            *self.file_mtime.write().unwrap() = disk_mtime;
        }
    }

    // Hold the file lock only for read-modify-write, never across a CLI call.
    // Keep the in-memory cache usable even if the data directory is read-only.
    fn begin_update(&self) -> (Option<fs::File>, std::sync::RwLockWriteGuard<'_, WorkspaceState>) {
        let mut state = self.state.write().unwrap();
        let lock = fs::File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.file.with_extension("lock"))
            .and_then(|file| file.lock().map(|()| file))
            .ok();
        self.reload_locked(&mut state);
        (lock, state)
    }

    fn persist_locked(&self, state: &mut WorkspaceState) {
        Self::prune_locked(state);
        state.version = 2;
        state.updated_at = now_ms();
        let _ = write_private_json(&self.file, state);
        let new_mtime = fs::metadata(&self.file).and_then(|m| m.modified()).ok();
        *self.file_mtime.write().unwrap() = new_mtime;
    }

    fn clamp_chars(opt: &mut Option<String>, max_chars: usize) {
        if let Some(s) = opt
            && s.chars().count() > max_chars
        {
            let mut truncated: String = s.chars().take(max_chars).collect();
            truncated.push('…');
            *s = truncated;
        }
    }

    /// Enforce hard upper bounds on cached people, chats, and stored preview lengths
    /// using recency-based eviction so the cache can never grow unbounded.
    fn prune_locked(state: &mut WorkspaceState) {
        for p in &mut state.people {
            Self::clamp_chars(&mut p.last_message_preview, MAX_STORED_PREVIEW_CHARS);
        }
        for c in &mut state.chats {
            Self::clamp_chars(&mut c.last_message_preview, MAX_STORED_PREVIEW_CHARS);
            Self::clamp_chars(&mut c.description, MAX_STORED_PREVIEW_CHARS);
        }

        if state.people.len() > MAX_CACHED_PEOPLE {
            state.people.sort_by_key(|p| {
                let ts = match (p.last_message_at, p.last_used_at) {
                    (Some(a), Some(b)) => a.max(b),
                    (a, b) => a.or(b).unwrap_or(0),
                };
                (
                    std::cmp::Reverse(ts),
                    p.active_rank.unwrap_or(usize::MAX),
                    std::cmp::Reverse(p.chat_recency_hint),
                )
            });
            state.people.truncate(MAX_CACHED_PEOPLE);
        }

        if state.chats.len() > MAX_CACHED_CHATS {
            state.chats.sort_by_key(|c| {
                let ts = match (c.last_message_at, c.last_used_at) {
                    (Some(a), Some(b)) => a.max(b),
                    (a, b) => a.or(b).unwrap_or(0),
                };
                (std::cmp::Reverse(ts), c.active_rank.unwrap_or(usize::MAX))
            });
            state.chats.truncate(MAX_CACHED_CHATS);
        }
    }

    pub fn self_open_id(&self) -> Option<String> {
        self.state.read().unwrap().self_open_id.clone()
    }

    pub fn set_self_open_id(&self, open_id: &str) {
        let trimmed = open_id.trim();
        if trimmed.is_empty() {
            return;
        }
        let (_lock, mut g) = self.begin_update();
        if g.self_open_id.as_deref() != Some(trimmed) {
            g.self_open_id = Some(trimmed.to_string());
            self.persist_locked(&mut g);
        }
    }

    pub fn counts(&self) -> (usize, usize) {
        self.reload_if_changed();
        let g = self.state.read().unwrap();
        (g.people.len(), g.chats.len())
    }

    pub fn person(&self, open_id: &str) -> Option<PersonRecord> {
        let g = self.state.read().unwrap();
        g.people.iter().find(|p| p.open_id == open_id).cloned()
    }

    pub fn chat(&self, chat_id: &str) -> Option<ChatRecord> {
        let g = self.state.read().unwrap();
        g.chats.iter().find(|c| c.chat_id == chat_id).cloned()
    }

    pub fn all_people(&self) -> Vec<PersonRecord> {
        self.state.read().unwrap().people.clone()
    }

    pub fn chats_fresh(&self, ttl_ms: i64) -> bool {
        self.reload_if_changed();
        let g = self.state.read().unwrap();
        g.chats_updated_at
            .map(|t| now_ms() - t < ttl_ms)
            .unwrap_or(false)
    }

    pub fn apply_recent_conversations(&self, incoming: Vec<RecentConversation>) {
        let (_lock, mut g) = self.begin_update();

        for p in &mut g.people {
            p.active_rank = None;
        }
        for c in &mut g.chats {
            c.active_rank = None;
        }

        let mut incoming_chats: Vec<ChatRecord> = Vec::new();
        type PrevChatMeta = (
            Option<i64>,
            Option<u32>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
        );
        let existing_chat_meta: HashMap<String, PrevChatMeta> = g
            .chats
            .iter()
            .map(|c| {
                (
                    c.chat_id.clone(),
                    (
                        c.last_used_at,
                        c.member_count,
                        c.avatar_url.clone(),
                        c.description.clone(),
                        c.last_message_preview.clone(),
                        c.last_message_at,
                    ),
                )
            })
            .collect();

        for item in incoming {
            match item {
                RecentConversation::Person(p) => {
                    if p.open_id.is_empty() {
                        continue;
                    }
                    if let Some(existing) = g.people.iter_mut().find(|x| x.open_id == p.open_id) {
                        if !p.name.is_empty() {
                            existing.name = p.name;
                        }
                        if p.is_external {
                            existing.is_external = true;
                        }
                        if p.p2p_chat_id.is_some() {
                            existing.p2p_chat_id = p.p2p_chat_id;
                        }
                        if p.avatar_url.is_some() {
                            existing.avatar_url = p.avatar_url;
                        }
                        existing.chat_recency_hint = true;
                        existing.active_rank = p.active_rank;
                    } else {
                        g.people.push(p);
                    }
                }
                RecentConversation::Chat(mut c) => {
                    if c.chat_id.is_empty() || c.name.is_empty() {
                        continue;
                    }
                    if let Some((
                        prev_used,
                        prev_members,
                        prev_avatar,
                        prev_desc,
                        prev_msg,
                        prev_msg_at,
                    )) = existing_chat_meta.get(&c.chat_id)
                    {
                        if c.last_used_at.is_none() {
                            c.last_used_at = *prev_used;
                        }
                        if c.member_count.is_none() {
                            c.member_count = *prev_members;
                        }
                        if c.avatar_url.is_none() {
                            c.avatar_url = prev_avatar.clone();
                        }
                        if c.description.is_none() {
                            c.description = prev_desc.clone();
                        }
                        if c.last_message_preview.is_none() {
                            c.last_message_preview = prev_msg.clone();
                        }
                        if c.last_message_at.is_none() {
                            c.last_message_at = *prev_msg_at;
                        }
                    }
                    incoming_chats.push(c);
                }
            }
        }

        if !incoming_chats.is_empty() {
            let seen_ids: HashSet<String> =
                incoming_chats.iter().map(|c| c.chat_id.clone()).collect();
            for old in g.chats.drain(..) {
                if !seen_ids.contains(&old.chat_id) {
                    incoming_chats.push(old);
                }
            }
            g.chats = incoming_chats;
        }

        g.chats_updated_at = Some(now_ms());
        self.persist_locked(&mut g);
    }

    /// Lightweight incremental update for the top N most recently active conversations:
    /// updates their `active_rank` to `0..N` while shifting older items behind them
    /// without clearing the rest of the local cache.
    pub fn apply_live_top_conversations(&self, incoming: Vec<RecentConversation>) {
        if incoming.is_empty() {
            return;
        }
        let (_lock, mut g) = self.begin_update();
        let shift = incoming.len();
        for p in &mut g.people {
            if let Some(r) = p.active_rank {
                p.active_rank = Some(r.saturating_add(shift));
            }
        }
        for c in &mut g.chats {
            if let Some(r) = c.active_rank {
                c.active_rank = Some(r.saturating_add(shift));
            }
        }

        for item in incoming {
            match item {
                RecentConversation::Person(p) => {
                    if p.open_id.is_empty() {
                        continue;
                    }
                    if let Some(existing) = g.people.iter_mut().find(|x| x.open_id == p.open_id) {
                        if !p.name.is_empty() {
                            existing.name = p.name;
                        }
                        if p.is_external {
                            existing.is_external = true;
                        }
                        if p.p2p_chat_id.is_some() {
                            existing.p2p_chat_id = p.p2p_chat_id;
                        }
                        if p.avatar_url.is_some() {
                            existing.avatar_url = p.avatar_url;
                        }
                        existing.chat_recency_hint = true;
                        existing.active_rank = p.active_rank;
                    } else {
                        g.people.push(p);
                    }
                }
                RecentConversation::Chat(c) => {
                    if c.chat_id.is_empty() || c.name.is_empty() {
                        continue;
                    }
                    if let Some(existing) = g.chats.iter_mut().find(|x| x.chat_id == c.chat_id) {
                        existing.name = c.name;
                        if c.description.is_some() {
                            existing.description = c.description;
                        }
                        if c.member_count.is_some() {
                            existing.member_count = c.member_count;
                        }
                        if c.avatar_url.is_some() {
                            existing.avatar_url = c.avatar_url;
                        }
                        if c.is_external {
                            existing.is_external = true;
                        }
                        existing.active_rank = c.active_rank;
                    } else {
                        g.chats.push(c);
                    }
                }
            }
        }

        self.persist_locked(&mut g);
    }

    pub fn merge_people(&self, incoming: Vec<PersonRecord>) -> usize {
        if incoming.is_empty() {
            return 0;
        }
        let (_lock, mut g) = self.begin_update();
        let mut changed = 0;
        for item in incoming {
            if item.open_id.is_empty() {
                continue;
            }
            if let Some(existing) = g.people.iter_mut().find(|p| p.open_id == item.open_id) {
                if !item.name.is_empty() && existing.name != item.name {
                    existing.name = item.name;
                    changed += 1;
                }
                if item.en_name.is_some() && existing.en_name.is_none() {
                    existing.en_name = item.en_name;
                    changed += 1;
                }
                if item.email.is_some() && existing.email.is_none() {
                    existing.email = item.email;
                    changed += 1;
                }
                if item.department.is_some() && existing.department != item.department {
                    existing.department = item.department;
                    changed += 1;
                }
                if item.is_external && !existing.is_external {
                    existing.is_external = true;
                    changed += 1;
                }
                if item.p2p_chat_id.is_some() && existing.p2p_chat_id != item.p2p_chat_id {
                    existing.p2p_chat_id = item.p2p_chat_id;
                    changed += 1;
                }
                if item.avatar_url.is_some() && existing.avatar_url != item.avatar_url {
                    existing.avatar_url = item.avatar_url;
                    changed += 1;
                }
                if item.chat_recency_hint && !existing.chat_recency_hint {
                    existing.chat_recency_hint = true;
                    changed += 1;
                }
            } else {
                g.people.push(item);
                changed += 1;
            }
        }
        if changed > 0 {
            self.persist_locked(&mut g);
        }
        changed
    }

    pub fn merge_chats(&self, incoming: Vec<ChatRecord>) {
        if incoming.is_empty() {
            return;
        }
        let (_lock, mut g) = self.begin_update();
        let mut changed = false;
        for chat in incoming {
            if chat.chat_id.is_empty() || chat.name.is_empty() {
                continue;
            }
            if let Some(existing) = g.chats.iter_mut().find(|c| c.chat_id == chat.chat_id) {
                if existing.name != chat.name {
                    existing.name = chat.name;
                    changed = true;
                }
                if chat.description.is_some() && existing.description != chat.description {
                    existing.description = chat.description;
                    changed = true;
                }
                if chat.member_count.is_some() && existing.member_count != chat.member_count {
                    existing.member_count = chat.member_count;
                    changed = true;
                }
                if chat.avatar_url.is_some() && existing.avatar_url != chat.avatar_url {
                    existing.avatar_url = chat.avatar_url;
                    changed = true;
                }
                if chat.is_external && !existing.is_external {
                    existing.is_external = true;
                    changed = true;
                }
            } else {
                g.chats.push(chat);
                changed = true;
            }
        }
        if changed {
            self.persist_locked(&mut g);
        }
    }

    /// Return up to `limit` most recently active chat IDs (both p2p and group chats),
    /// matching the exact display priority of `query_candidates` (`last_used_at` then `active_rank`).
    pub fn top_recent_chat_ids(&self, limit: usize) -> Vec<String> {
        let g = self.state.read().unwrap();
        type Key = (u8, std::cmp::Reverse<i64>, usize);
        let mut ranked: Vec<(Key, String)> = Vec::new();
        for c in &g.chats {
            if let Some(ts) = c.last_used_at {
                ranked.push((
                    (0, std::cmp::Reverse(ts), c.active_rank.unwrap_or(usize::MAX)),
                    c.chat_id.clone(),
                ));
            } else if let Some(r) = c.active_rank {
                ranked.push(((1, std::cmp::Reverse(0), r), c.chat_id.clone()));
            }
        }
        for p in &g.people {
            let Some(cid) = p.p2p_chat_id.as_ref().filter(|s| !s.is_empty()) else {
                continue;
            };
            if let Some(ts) = p.last_used_at {
                ranked.push((
                    (0, std::cmp::Reverse(ts), p.active_rank.unwrap_or(usize::MAX)),
                    cid.clone(),
                ));
            } else if let Some(r) = p.active_rank {
                ranked.push(((1, std::cmp::Reverse(0), r), cid.clone()));
            }
        }
        ranked.sort_by_key(|(k, _)| *k);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (_, cid) in ranked {
            if seen.insert(cid.clone()) {
                out.push(cid);
                if out.len() >= limit {
                    break;
                }
            }
        }
        out
    }

    /// Batch-update cached latest message preview & timestamp by `chat_id`
    /// (matches both group `chat_id` and person `p2p_chat_id`).
    pub fn update_last_messages(&self, updates: Vec<(String, String, i64)>) {
        if updates.is_empty() {
            return;
        }
        let (_lock, mut g) = self.begin_update();
        let mut changed = false;
        for (chat_id, preview, ts_ms) in updates {
            let clean = preview.trim().to_string();
            let ts_opt = (ts_ms > 0).then_some(ts_ms);
            if let Some(c) = g.chats.iter_mut().find(|c| c.chat_id == chat_id) {
                if c.last_message_preview.as_deref() != Some(clean.as_str())
                    || c.last_message_at != ts_opt
                {
                    c.last_message_preview = (!clean.is_empty()).then_some(clean.clone());
                    c.last_message_at = ts_opt;
                    changed = true;
                }
            }
            if let Some(p) = g
                .people
                .iter_mut()
                .find(|p| p.p2p_chat_id.as_deref() == Some(chat_id.as_str()))
            {
                if p.last_message_preview.as_deref() != Some(clean.as_str())
                    || p.last_message_at != ts_opt
                {
                    p.last_message_preview = (!clean.is_empty()).then_some(clean);
                    p.last_message_at = ts_opt;
                    changed = true;
                }
            }
        }
        if changed {
            self.persist_locked(&mut g);
        }
    }

    pub fn touch_person(&self, open_id: &str, name: Option<&str>, p2p_chat_id: Option<&str>) {
        let (_lock, mut g) = self.begin_update();
        let now = now_ms();
        if let Some(existing) = g.people.iter_mut().find(|p| p.open_id == open_id) {
            if let Some(n) = name
                && !n.is_empty()
            {
                existing.name = n.to_string();
            }
            if let Some(cid) = p2p_chat_id
                && !cid.is_empty()
            {
                existing.p2p_chat_id = Some(cid.to_string());
            }
            existing.last_used_at = Some(now);
        } else {
            g.people.push(PersonRecord {
                open_id: open_id.to_string(),
                name: name.unwrap_or(open_id).to_string(),
                en_name: None,
                email: None,
                department: None,
                is_external: false,
                p2p_chat_id: p2p_chat_id.map(|s| s.to_string()),
                avatar_url: None,
                chat_recency_hint: true,
                active_rank: None,
                last_used_at: Some(now),
                last_message_preview: None,
                last_message_at: None,
            });
        }
        self.persist_locked(&mut g);
    }

    pub fn touch_chat(&self, chat_id: &str, name: Option<&str>) {
        let (_lock, mut g) = self.begin_update();
        let now = now_ms();
        if let Some(existing) = g.chats.iter_mut().find(|c| c.chat_id == chat_id) {
            if let Some(n) = name
                && !n.is_empty()
            {
                existing.name = n.to_string();
            }
            existing.last_used_at = Some(now);
        } else {
            g.chats.insert(
                0,
                ChatRecord {
                    chat_id: chat_id.to_string(),
                    name: name.unwrap_or(chat_id).to_string(),
                    description: None,
                    member_count: None,
                    is_external: false,
                    avatar_url: None,
                    active_rank: None,
                    last_used_at: Some(now),
                    last_message_preview: None,
                    last_message_at: None,
                },
            );
        }
        self.persist_locked(&mut g);
    }

    pub fn query_candidates(
        &self,
        raw_query: &str,
        scope: SearchScope,
        limit: usize,
    ) -> Vec<CandidateRow> {
        self.reload_if_changed();
        let g = self.state.read().unwrap();
        let now = now_ms();
        let trimmed = raw_query.trim();
        let (effective_scope, text) = if let Some(rest) = trimmed.strip_prefix('#') {
            (SearchScope::Chats, rest.trim().to_lowercase())
        } else {
            (scope, trimmed.to_lowercase())
        };

        let person_to_row =
            |p: &PersonRecord, section: CandidateSection, score: i32| -> CandidateRow {
                let age = relative_age(p.last_used_at, now);
                let right_meta = match (
                    age,
                    p.chat_recency_hint || p.active_rank.is_some(),
                    p.is_external,
                ) {
                    (Some(a), _, true) => Some(format!("外部 · {a}")),
                    (Some(a), _, false) => Some(a),
                    (None, true, true) => Some("外部 · 近期联系".to_string()),
                    (None, true, false) => Some("近期联系".to_string()),
                    (None, false, true) => Some("外部".to_string()),
                    (None, false, false) => None,
                };
                CandidateRow {
                    kind: CandidateKind::Person,
                    id: p.open_id.clone(),
                    name: p.name.clone(),
                    ref_uri: person_ref(&p.open_id),
                    section,
                    is_external: p.is_external,
                    department: p.department.clone(),
                    email: p.email.clone(),
                    chat_description: None,
                    member_count: None,
                    avatar_url: p.avatar_url.clone(),
                    right_meta,
                    p2p_chat_id: p.p2p_chat_id.clone(),
                    last_message_preview: p.last_message_preview.clone(),
                    last_message_at: p.last_message_at,
                    score,
                }
            };

        let chat_to_row = |c: &ChatRecord, section: CandidateSection, score: i32| -> CandidateRow {
            let mut parts = Vec::new();
            if c.is_external {
                parts.push("外部群".to_string());
            }
            if let Some(n) = c.member_count {
                parts.push(format!("{n} 人"));
            }
            if let Some(a) = relative_age(c.last_used_at, now) {
                parts.push(a);
            } else if c.active_rank.is_some() && parts.is_empty() {
                parts.push("近期活跃".to_string());
            }
            CandidateRow {
                kind: CandidateKind::Chat,
                id: c.chat_id.clone(),
                name: c.name.clone(),
                ref_uri: chat_ref(&c.chat_id),
                section,
                is_external: c.is_external,
                department: None,
                email: None,
                chat_description: c.description.clone(),
                member_count: c.member_count,
                avatar_url: c.avatar_url.clone(),
                right_meta: if parts.is_empty() {
                    None
                } else {
                    Some(parts.join(" · "))
                },
                p2p_chat_id: None,
                last_message_preview: c.last_message_preview.clone(),
                last_message_at: c.last_message_at,
                score,
            }
        };

        if text.is_empty() {
            type SortKey = (u8, std::cmp::Reverse<i64>, usize, usize);
            let mut recent_items: Vec<(SortKey, CandidateRow)> = Vec::new();
            let mut other_people: Vec<CandidateRow> = Vec::new();
            let mut other_chats: Vec<CandidateRow> = Vec::new();

            if effective_scope != SearchScope::Chats {
                for (idx, p) in g.people.iter().enumerate() {
                    let eff_ts = match (p.last_message_at, p.last_used_at) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(rank) = p.active_rank {
                        let key = (0, std::cmp::Reverse(eff_ts.unwrap_or(0)), rank, idx);
                        recent_items.push((key, person_to_row(p, CandidateSection::Recent, 120)));
                    } else if let Some(ts) = eff_ts {
                        let key = (1, std::cmp::Reverse(ts), usize::MAX, idx);
                        recent_items.push((key, person_to_row(p, CandidateSection::Recent, 100)));
                    } else if p.chat_recency_hint {
                        let key = (2, std::cmp::Reverse(0), idx, idx);
                        recent_items.push((key, person_to_row(p, CandidateSection::Recent, 80)));
                    } else {
                        other_people.push(person_to_row(p, CandidateSection::People, 50));
                    }
                }
            }

            if effective_scope != SearchScope::People {
                for (idx, c) in g.chats.iter().enumerate() {
                    let eff_ts = match (c.last_message_at, c.last_used_at) {
                        (Some(a), Some(b)) => Some(a.max(b)),
                        (a, b) => a.or(b),
                    };
                    if let Some(rank) = c.active_rank {
                        let key = (0, std::cmp::Reverse(eff_ts.unwrap_or(0)), rank, idx);
                        recent_items.push((key, chat_to_row(c, CandidateSection::Recent, 120)));
                    } else if let Some(ts) = eff_ts {
                        let key = (1, std::cmp::Reverse(ts), usize::MAX, idx);
                        recent_items.push((key, chat_to_row(c, CandidateSection::Recent, 100)));
                    } else {
                        other_chats.push(chat_to_row(c, CandidateSection::Chats, 50));
                    }
                }
            }

            recent_items.sort_by_key(|(k, _)| *k);

            let mut rows: Vec<CandidateRow> = recent_items
                .into_iter()
                .map(|(_, row)| row)
                .take(limit)
                .collect();

            if rows.len() < limit {
                for p in other_people {
                    if rows.len() >= limit {
                        break;
                    }
                    rows.push(p);
                }
            }
            if rows.len() < limit {
                for c in other_chats {
                    if rows.len() >= limit {
                        break;
                    }
                    rows.push(c);
                }
            }

            return rows;
        }

        let mut rows = Vec::new();
        if effective_scope != SearchScope::Chats {
            let mut hits: Vec<(&PersonRecord, i32)> = g
                .people
                .iter()
                .filter_map(|p| {
                    let s = match_score(
                        &text,
                        &p.name,
                        p.en_name.as_deref(),
                        p.email.as_deref(),
                        p.department.as_deref(),
                    )?;
                    let boost = if p.last_used_at.is_some() {
                        6
                    } else if p.active_rank.is_some() {
                        4
                    } else if p.chat_recency_hint {
                        3
                    } else {
                        0
                    };
                    Some((p, s + boost))
                })
                .collect();
            hits.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| {
                        b.0.last_used_at
                            .unwrap_or(0)
                            .cmp(&a.0.last_used_at.unwrap_or(0))
                    })
                    .then_with(|| {
                        a.0.active_rank
                            .unwrap_or(usize::MAX)
                            .cmp(&b.0.active_rank.unwrap_or(usize::MAX))
                    })
            });
            for (p, s) in hits.into_iter().take(18) {
                rows.push(person_to_row(p, CandidateSection::People, s));
            }
        }

        if effective_scope != SearchScope::People {
            let mut hits: Vec<(&ChatRecord, i32)> = g
                .chats
                .iter()
                .filter_map(|c| {
                    let s = match_score(&text, &c.name, None, None, None)?;
                    let boost = if c.last_used_at.is_some() {
                        6
                    } else if c.active_rank.is_some() {
                        4
                    } else {
                        0
                    };
                    Some((c, s + boost))
                })
                .collect();
            hits.sort_by(|a, b| {
                b.1.cmp(&a.1)
                    .then_with(|| {
                        b.0.last_used_at
                            .unwrap_or(0)
                            .cmp(&a.0.last_used_at.unwrap_or(0))
                    })
                    .then_with(|| {
                        a.0.active_rank
                            .unwrap_or(usize::MAX)
                            .cmp(&b.0.active_rank.unwrap_or(usize::MAX))
                    })
            });
            for (c, s) in hits.into_iter().take(12) {
                rows.push(chat_to_row(c, CandidateSection::Chats, s));
            }
        }

        rows.truncate(limit);
        rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn parses_conversation_uri_and_legacy_refs() {
        assert_eq!(
            conversation_uri(Some("ou_me"), "ou_123"),
            "feishu://conversation/ou_me/ou_123"
        );
        assert_eq!(
            parse_ref("feishu://conversation/ou_me/ou_123"),
            Some(ParsedRef {
                kind: RefKind::Person,
                id: "ou_123".into()
            })
        );
        assert_eq!(
            parse_ref("feishu://conversation/ou_me/oc_456"),
            Some(ParsedRef {
                kind: RefKind::Chat,
                id: "oc_456".into()
            })
        );
        assert_eq!(
            parse_ref("[李小明](feishu://conversation/ou_me/ou_123)"),
            Some(ParsedRef {
                kind: RefKind::Person,
                id: "ou_123".into()
            })
        );
        assert_eq!(
            parse_ref("feishu:user/ou_123"),
            Some(ParsedRef {
                kind: RefKind::Person,
                id: "ou_123".into()
            })
        );
        assert_eq!(
            parse_ref("@[项目群](feishu:chat/oc_456)"),
            Some(ParsedRef {
                kind: RefKind::Chat,
                id: "oc_456".into()
            })
        );
        assert!(parse_ref("feishu:user/").is_none());
    }

    #[test]
    fn store_ranks_pinyin_and_unified_recent_people_and_groups() {
        let dir = tempdir().unwrap();
        let store = DirectoryStore::open(dir.path());
        store.apply_recent_conversations(vec![
            RecentConversation::Chat(ChatRecord {
                chat_id: "oc_g1".into(),
                name: "项目对接群".into(),
                description: Some("研发与产品日常沟通".into()),
                member_count: Some(12),
                is_external: false,
                avatar_url: None,
                active_rank: Some(0),
                last_used_at: None,
                last_message_preview: None,
                last_message_at: None,
            }),
            RecentConversation::Person(PersonRecord {
                open_id: "ou_1".into(),
                name: "李小明".into(),
                en_name: None,
                email: None,
                department: Some("产品部".into()),
                is_external: false,
                p2p_chat_id: Some("oc_p1".into()),
                avatar_url: None,
                chat_recency_hint: true,
                active_rank: Some(1),
                last_used_at: None,
                last_message_preview: None,
                last_message_at: None,
            }),
            RecentConversation::Chat(ChatRecord {
                chat_id: "oc_g2".into(),
                name: "产品评审群".into(),
                description: None,
                member_count: Some(6),
                is_external: false,
                avatar_url: None,
                active_rank: Some(2),
                last_used_at: None,
                last_message_preview: None,
                last_message_at: None,
            }),
        ]);
        store.merge_people(vec![PersonRecord {
            open_id: "ou_2".into(),
            name: "王小明".into(),
            en_name: None,
            email: None,
            department: None,
            is_external: true,
            p2p_chat_id: None,
            avatar_url: None,
            chat_recency_hint: false,
            active_rank: None,
            last_used_at: None,
            last_message_preview: None,
            last_message_at: None,
        }]);

        let recent = store.query_candidates("", SearchScope::All, 20);
        assert_eq!(recent[0].name, "项目对接群");
        assert_eq!(recent[0].section, CandidateSection::Recent);
        assert_eq!(recent[1].name, "李小明");
        assert_eq!(recent[1].section, CandidateSection::Recent);
        assert_eq!(recent[2].name, "产品评审群");
        assert_eq!(recent[2].section, CandidateSection::Recent);
        assert_eq!(recent[3].name, "王小明");
        assert_eq!(recent[3].section, CandidateSection::People);

        store.touch_chat("oc_g2", None);
        let after_touch = store.query_candidates("", SearchScope::All, 20);
        assert_eq!(after_touch[0].name, "产品评审群");

        let hits = store.query_candidates("lxm", SearchScope::All, 20);
        assert_eq!(hits[0].name, "李小明");
        assert_eq!(hits[0].department.as_deref(), Some("产品部"));

        let chats = store.query_candidates("#xmdj", SearchScope::All, 20);
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].name, "项目对接群");
    }

    #[test]
    fn store_prunes_oversized_cache_and_long_previews() {
        let dir = tempdir().unwrap();
        let store = DirectoryStore::open(dir.path());
        let many_people: Vec<PersonRecord> = (0..(MAX_CACHED_PEOPLE + 50))
            .map(|i| PersonRecord {
                open_id: format!("ou_{i}"),
                name: format!("用户{i}"),
                en_name: None,
                email: None,
                department: None,
                is_external: false,
                p2p_chat_id: Some(format!("oc_p_{i}")),
                avatar_url: None,
                chat_recency_hint: i < 10,
                active_rank: (i < 10).then_some(i),
                last_used_at: None,
                last_message_preview: Some("很长的日志".repeat(100)),
                last_message_at: (i < 10).then_some(1_700_000_000_000 + i as i64),
            })
            .collect();
        store.merge_people(many_people);

        let (p_cnt, _) = store.counts();
        assert_eq!(p_cnt, MAX_CACHED_PEOPLE);
        let top = store.person("ou_9").expect("recent user kept");
        assert!(top.last_message_preview.unwrap().chars().count() <= MAX_STORED_PREVIEW_CHARS + 1);
    }

    #[test]
    fn a_preview_writer_keeps_other_servers_directory_updates() {
        let dir = tempdir().unwrap();
        let first = DirectoryStore::open(dir.path());
        let second = DirectoryStore::open(dir.path());
        first.touch_person("ou_one", Some("Alex"), Some("oc_one"));
        second.touch_chat("oc_team", Some("Team"));
        first.update_last_messages(vec![("oc_one".into(), "Hello".into(), 1234)]);
        let reopened = DirectoryStore::open(dir.path());
        assert_eq!(reopened.counts(), (1, 1));
        assert_eq!(reopened.person("ou_one").unwrap().last_message_at, Some(1234));
    }

    #[test]
    fn legacy_writes_cannot_undo_a_warmed_directory() {
        let dir = tempdir().unwrap();
        let legacy = dir.path().join("state.json");
        let seed = serde_json::json!({
            "version": 1, "chats_updated_at": now_ms(),
            "chats": [{"chat_id": "oc_old", "name": "Old", "last_message_preview": "Hello"}]
        });
        write_private_json(&legacy, &seed).unwrap();
        let store = DirectoryStore::open(dir.path());
        assert!(!store.chats_fresh(60_000));
        store.touch_person("ou_new", Some("Alex"), None);
        write_private_json(&legacy, &WorkspaceState::default()).unwrap();
        let reopened = DirectoryStore::open(dir.path());
        assert_eq!(reopened.counts(), (1, 1));
        assert_eq!(reopened.chat("oc_old").unwrap().last_message_preview.as_deref(), Some("Hello"));
    }
}
