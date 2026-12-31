use crate::config::{
    AppConfig, MessageFormat, ResolvedLang, SyncMode, load_config, save_config, settings_path,
};
use crate::feishu::{
    AuthStatus, ConversationTarget, DeviceLoginStart, LarkBackend, ReadConversationResult,
    RecallMessageResult, SendMessageResult,
};
use crate::store::{
    CandidateKind, CandidateRow, DirectoryStore, PersonRecord, RefKind, SearchScope, now_ms,
    parse_ref,
};
use anyhow::{Result, bail};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, SystemTime};

const LIVE_SYNC_MIN_GAP_MS: i64 = 20_000;
const REALTIME_SYNC_MIN_GAP_MS: i64 = 3_000;
const REALTIME_EMPTY_BUDGET_MS: u64 = 4_500;
const REALTIME_SEARCH_BUDGET_MS: u64 = 3_200;
const BACKGROUND_MISS_BUDGET_MS: u64 = 2_500;
const FULL_SYNC_TTL_MS: i64 = 15 * 60 * 1000;

pub struct HubService {
    pub data_dir: PathBuf,
    config: RwLock<AppConfig>,
    config_mtime: RwLock<Option<SystemTime>>,
    host_locale: RwLock<Option<String>>,
    pub store: DirectoryStore,
    pub backend: LarkBackend,
    live_sync_in_flight: AtomicBool,
    live_sync_done: tokio::sync::Notify,
    last_live_sync_ms: AtomicI64,
    resources_changed_tx: tokio::sync::broadcast::Sender<()>,
}

impl HubService {
    pub fn new(data_dir: PathBuf) -> Arc<Self> {
        let cfg = load_config(&data_dir);
        let cfg_mtime = std::fs::metadata(settings_path(&data_dir))
            .and_then(|m| m.modified())
            .ok();
        let store = DirectoryStore::open(&data_dir);
        let backend = LarkBackend::new(data_dir.clone());
        let (resources_changed_tx, _) = tokio::sync::broadcast::channel(16);
        Arc::new(Self {
            data_dir,
            config: RwLock::new(cfg),
            config_mtime: RwLock::new(cfg_mtime),
            host_locale: RwLock::new(None),
            store,
            backend,
            live_sync_in_flight: AtomicBool::new(false),
            live_sync_done: tokio::sync::Notify::new(),
            last_live_sync_ms: AtomicI64::new(0),
            resources_changed_tx,
        })
    }

    pub fn notify_resources_changed(&self) {
        let _ = self.resources_changed_tx.send(());
    }

    pub fn subscribe_resources_changed(&self) -> tokio::sync::broadcast::Receiver<()> {
        self.resources_changed_tx.subscribe()
    }

    pub fn set_host_locale(&self, locale: &str) {
        let trimmed = locale.trim();
        if !trimmed.is_empty() {
            *self.host_locale.write().unwrap() = Some(trimmed.to_string());
        }
    }

    pub fn resolved_lang(&self) -> ResolvedLang {
        let lang = self.config().language;
        let host = self.host_locale.read().unwrap().clone();
        lang.resolve(host.as_deref())
    }

    /// Return current config, automatically hot-reloading `settings.json` if modified
    /// by another concurrent Codex MCP process.
    pub fn config(&self) -> AppConfig {
        let disk_mtime = std::fs::metadata(settings_path(&self.data_dir))
            .and_then(|m| m.modified())
            .ok();
        if disk_mtime.is_some() && disk_mtime != *self.config_mtime.read().unwrap() {
            let fresh = load_config(&self.data_dir);
            *self.config.write().unwrap() = fresh.clone();
            *self.config_mtime.write().unwrap() = disk_mtime;
            return fresh;
        }
        self.config.read().unwrap().clone()
    }

    pub fn update_config<F: FnOnce(&mut AppConfig)>(&self, f: F) -> Result<AppConfig> {
        let updated = {
            let mut g = self.config.write().unwrap();
            f(&mut g);
            g.clone()
        };
        save_config(&self.data_dir, &updated)?;
        let new_mtime = std::fs::metadata(settings_path(&self.data_dir))
            .and_then(|m| m.modified())
            .ok();
        *self.config_mtime.write().unwrap() = new_mtime;
        Ok(updated)
    }

    pub fn self_open_id(&self) -> Option<String> {
        self.store.self_open_id()
    }

    /// Background startup warmup + near-real-time periodic sync loop:
    /// - In `SyncMode::Background`: refreshes top active chats every 45s and full directory every 15m.
    /// - In `SyncMode::Realtime`: skips periodic polling (only warms up once if local cache is empty);
    ///   switching mode in Settings takes effect dynamically on the next tick.
    pub async fn run_background_sync_loop(self: Arc<Self>) {
        let st = self.auth_status().await;
        if let Some(ref oid) = st.user_open_id {
            self.store.set_self_open_id(oid);
        }
        if st.authorized {
            let mode = self.config().sync_mode;
            let (p, c) = self.store.counts();
            if mode == SyncMode::Background {
                if !self.store.chats_fresh(FULL_SYNC_TTL_MS) {
                    let _ = self.warm_directory().await;
                } else {
                    self.refresh_live_recent(18).await;
                }
            } else if p == 0 && c == 0 {
                let _ = self.warm_directory().await;
            }
        }

        let mut tick = tokio::time::interval(Duration::from_secs(45));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await; // skip immediate first tick (already warmed up above)

        loop {
            tick.tick().await;
            if self.config().sync_mode != SyncMode::Background {
                continue;
            }
            if self.self_open_id().is_none() {
                let st = self.auth_status().await;
                if !st.authorized {
                    continue;
                }
            }
            if !self.store.chats_fresh(FULL_SYNC_TTL_MS) {
                let _ = self.warm_directory().await;
            } else {
                self.refresh_live_recent(18).await;
            }
        }
    }

    /// Lightweight near-real-time sync (deduplicated via `live_sync_in_flight`):
    /// fetches only page 1 (top active chats) + latest 1 message for the top `preview_count`
    /// chats in a single high-concurrency wave, prioritizing the exact fresh chat IDs returned
    /// by Feishu so newly active chats immediately appear at the top.
    pub async fn refresh_live_recent(&self, preview_count: usize) {
        if self
            .live_sync_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let cfg = self.config();
        let page_size = preview_count.max(15).min(30);
        let mut fresh_chat_ids: Vec<String> = Vec::new();
        if let Ok(top) = self
            .backend
            .list_recent_conversations_paged(&cfg, 1, page_size, |_| {})
            .await
        {
            for item in &top {
                match item {
                    crate::feishu::RecentConversation::Chat(c) => {
                        if !c.chat_id.is_empty() {
                            fresh_chat_ids.push(c.chat_id.clone());
                        }
                    }
                    crate::feishu::RecentConversation::Person(p) => {
                        if let Some(ref cid) = p.p2p_chat_id
                            && !cid.is_empty()
                        {
                            fresh_chat_ids.push(cid.clone());
                        }
                    }
                }
                if fresh_chat_ids.len() >= preview_count {
                    break;
                }
            }
            self.store.apply_live_top_conversations(top);
        }
        if fresh_chat_ids.is_empty() {
            self.refresh_recent_previews(preview_count).await;
        } else {
            self.refresh_previews_for_ids(fresh_chat_ids, 10).await;
        }
        self.last_live_sync_ms.store(now_ms(), Ordering::Release);
        self.live_sync_in_flight.store(false, Ordering::Release);
        self.live_sync_done.notify_waiters();
        self.notify_resources_changed();
    }

    /// Wait for an active or newly started live refresh within `budget_ms` (used by `SyncMode::Realtime`).
    async fn refresh_live_recent_with_budget(self: &Arc<Self>, preview_count: usize, budget_ms: u64) {
        if self.live_sync_in_flight.load(Ordering::Acquire) {
            let notified = self.live_sync_done.notified();
            let _ = tokio::time::timeout(Duration::from_millis(budget_ms), notified).await;
            return;
        }
        let svc = Arc::clone(self);
        let handle = tokio::spawn(async move {
            svc.refresh_live_recent(preview_count).await;
        });
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = handle.await;
            let _ = tx.send(());
        });
        let _ = tokio::time::timeout(Duration::from_millis(budget_ms), rx).await;
    }

    fn live_sync_stale(&self, min_gap_ms: i64) -> bool {
        let last = self.last_live_sync_ms.load(Ordering::Acquire);
        now_ms() - last >= min_gap_ms
    }

    pub async fn auth_status(&self) -> AuthStatus {
        let cfg = self.config();
        let st = self.backend.auth_status(&cfg).await;
        if let Some(ref oid) = st.user_open_id {
            self.store.set_self_open_id(oid);
        }
        st
    }

    pub async fn start_login(&self, extra_scopes: Option<&str>) -> Result<DeviceLoginStart> {
        let cfg = self.config();
        self.backend.start_login(&cfg, extra_scopes).await
    }

    pub async fn poll_device_login(&self, device_code: &str) -> Result<Value> {
        let cfg = self.config();
        let res = self.backend.poll_device_login(&cfg, device_code).await?;
        let _ = self.auth_status().await;
        Ok(res)
    }

    /// Instant local candidate search (zero network latency).
    pub fn local_candidates(&self, query: &str, scope: SearchScope) -> Vec<CandidateRow> {
        self.store.query_candidates(query, scope, 30)
    }

    /// Fast Codex composer `@-mention` search:
    /// - Background mode returns cached keyword hits immediately and waits up to
    ///   2.5 seconds on a miss, prioritizing people unless searching with #.
    /// - Realtime mode waits for live results within its existing time budgets.
    pub async fn mention_search(self: &Arc<Self>, query: &str) -> Vec<CandidateRow> {
        let trimmed = query.trim();
        let mode = self.config().sync_mode;

        if trimmed.is_empty() || trimmed == "#" {
            if mode == SyncMode::Realtime {
                if self.live_sync_stale(REALTIME_SYNC_MIN_GAP_MS) {
                    self.refresh_live_recent_with_budget(10, REALTIME_EMPTY_BUDGET_MS)
                        .await;
                }
                return self.store.query_candidates(trimmed, SearchScope::All, 20);
            }

            let local = self.store.query_candidates(trimmed, SearchScope::All, 20);
            if !self.store.chats_fresh(FULL_SYNC_TTL_MS) {
                let svc = Arc::clone(self);
                tokio::spawn(async move {
                    let _ = svc.warm_directory().await;
                });
            } else if self.live_sync_stale(LIVE_SYNC_MIN_GAP_MS) {
                let svc = Arc::clone(self);
                tokio::spawn(async move {
                    svc.refresh_live_recent(18).await;
                });
            }
            return local;
        }

        let local = self.store.query_candidates(trimmed, SearchScope::All, 20);
        if mode == SyncMode::Background {
            let (tx, rx) = tokio::sync::mpsc::channel(2);
            let svc = Arc::clone(self);
            let term = trimmed.to_owned();
            tokio::spawn(async move {
                // Each source signals at most once, after its results are searchable.
                let _ = svc.refresh_matches(&term, SearchScope::All, || {
                    let _ = tx.try_send(());
                }).await;
            });
            return self.background_candidates(trimmed, local, rx).await;
        }

        let svc = Arc::clone(self);
        let q_owned = trimmed.to_string();
        let handle: tokio::task::JoinHandle<Result<Vec<CandidateRow>>> = tokio::spawn(async move {
            let merged = svc.search_hybrid(&q_owned, SearchScope::All).await?;
            if !merged.is_empty() {
                let preview_ids: Vec<String> = merged
                    .iter()
                    .filter_map(|r| match r.kind {
                        CandidateKind::Chat => Some(r.id.clone()),
                        CandidateKind::Person => r.p2p_chat_id.clone(),
                    })
                    .filter(|s| !s.is_empty())
                    .take(5)
                    .collect();
                if !preview_ids.is_empty() {
                    svc.refresh_previews_for_ids(preview_ids, 5).await;
                    return Ok(svc.store.query_candidates(&q_owned, SearchScope::All, 20));
                }
            }
            Ok(merged)
        });

        let budget = Duration::from_millis(REALTIME_SEARCH_BUDGET_MS);
        match tokio::time::timeout(budget, handle).await {
            Ok(Ok(Ok(merged))) if !merged.is_empty() => merged.into_iter().take(20).collect(),
            _ => {
                // Re-read store in case incremental previews already arrived before timeout
                let updated = self.store.query_candidates(trimmed, SearchScope::All, 20);
                if !updated.is_empty() { updated } else { local }
            }
        }
    }

    async fn background_candidates(
        self: &Arc<Self>,
        query: &str,
        mut rows: Vec<CandidateRow>,
        mut updates: tokio::sync::mpsc::Receiver<()>,
    ) -> Vec<CandidateRow> {
        if rows.is_empty() {
            let budget = Duration::from_millis(BACKGROUND_MISS_BUDGET_MS);
            let _ = tokio::time::timeout(budget, async {
                while updates.recv().await.is_some() {
                    let current = self.store.query_candidates(query, SearchScope::All, 20);
                    // A group can match a person's name and finish first. Give the
                    // contact lookup the rest of the budget unless this is a # query.
                    if query.starts_with('#') || current.iter().any(|r| r.kind == CandidateKind::Person) {
                        break;
                    }
                }
            }).await;
            // A concurrent directory warmup may have filled this miss.
            rows = self.store.query_candidates(query, SearchScope::All, 20);
        }

        // A resource notification is a hint. The host decides whether to rerun the query.
        let svc = Arc::clone(self);
        let term = query.to_owned();
        let mut visible: Vec<_> = rows.iter().map(|r| r.id.clone()).collect();
        tokio::spawn(async move {
            while updates.recv().await.is_some() {
                let current = svc.store.query_candidates(&term, SearchScope::All, 20);
                let ids: Vec<_> = current.into_iter().map(|r| r.id).collect();
                if ids != visible {
                    visible = ids;
                    svc.notify_resources_changed();
                }
            }
        });
        rows
    }

    /// Full-coverage hybrid search: runs online user search (internal + external)
    /// AND group search in parallel for non-empty queries, merges into local cache, and
    /// returns the combined ranked list.
    pub async fn search_hybrid(
        &self,
        query: &str,
        scope: SearchScope,
    ) -> Result<Vec<CandidateRow>> {
        let result = self.refresh_matches(query, scope, || {}).await;
        let merged = self.store.query_candidates(query, scope, 30);
        if merged.is_empty() {
            result?;
        }
        Ok(merged)
    }

    async fn refresh_matches(
        &self,
        query: &str,
        scope: SearchScope,
        updated: impl Fn(),
    ) -> Result<()> {
        let cfg = self.config();
        let trimmed = query.trim();
        let (effective_scope, text) = if let Some(rest) = trimmed.strip_prefix('#') {
            (SearchScope::Chats, rest.trim())
        } else {
            (scope, trimmed)
        };

        if text.is_empty() {
            if !self.store.chats_fresh(FULL_SYNC_TTL_MS) {
                let _ = self.warm_directory().await;
            }
            return Ok(());
        }

        let (people, chats) = tokio::join!(
            async {
                if effective_scope != SearchScope::Chats {
                    let users = self.backend.search_users_online(&cfg, text).await?;
                    if !users.is_empty() {
                        self.store.merge_people(users);
                        updated();
                    }
                }
                Ok(())
            },
            async {
                if effective_scope != SearchScope::People {
                    let chats = self.backend.search_chats_online(&cfg, text).await?;
                    if !chats.is_empty() {
                        self.store.merge_chats(chats);
                        updated();
                    }
                }
                Ok(())
            }
        );
        people.and(chats)
    }

    // Several Codex threads can launch separate servers sharing one directory.
    async fn warm_directory(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        let lock = std::fs::File::options()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.data_dir.join("directory.lock"))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Ok(()),
            Err(std::fs::TryLockError::Error(err)) => return Err(err.into()),
        }
        if !self.store.chats_fresh(FULL_SYNC_TTL_MS) {
            self.sync_directory().await?;
        }
        Ok(())
    }

    /// Sync recent Feishu conversations (unified active-time order across BOTH people and groups)
    /// plus chatted-user profile metadata (department, email, external flag).
    pub async fn sync_directory(&self) -> Result<(usize, usize)> {
        let cfg = self.config();
        let (recent_res, chatted_res) = tokio::join!(
            self.backend.list_recent_conversations(&cfg, |first| {
                self.store.apply_live_top_conversations(first);
            }),
            self.backend.list_chatted_users(&cfg)
        );
        match recent_res {
            Ok(recent) if !recent.is_empty() => {
                self.store.apply_recent_conversations(recent);
            }
            Ok(_) | Err(_) => {
                if let Ok(chats) = self.backend.search_chats_online(&cfg, "").await {
                    self.store.merge_chats(chats);
                } else if let Err(e) = recent_res {
                    let (p, c) = self.store.counts();
                    if p == 0 && c == 0 {
                        return Err(e);
                    }
                }
            }
        }
        if let Ok(people) = chatted_res {
            self.store.merge_people(people);
        }
        self.refresh_recent_previews(28).await;
        self.last_live_sync_ms.store(now_ms(), Ordering::Release);
        self.notify_resources_changed();
        Ok(self.store.counts())
    }

    /// Concurrently fetch the single latest message (preview + timestamp) for the top
    /// `max_chats` recently active conversations.
    pub async fn refresh_recent_previews(&self, max_chats: usize) {
        let chat_ids = self.store.top_recent_chat_ids(max_chats);
        self.refresh_previews_for_ids(chat_ids, 8).await;
    }

    /// Concurrently fetch the single latest message for a specific list of `chat_ids`
    /// with bounded `concurrency`, updating the store incrementally as responses return
    /// so even partial results are immediately visible if a caller hits its soft budget.
    pub async fn refresh_previews_for_ids(&self, chat_ids: Vec<String>, concurrency: usize) {
        if chat_ids.is_empty() {
            return;
        }
        let cfg = self.config();
        let sem = Arc::new(tokio::sync::Semaphore::new(concurrency.max(1)));
        let mut set = tokio::task::JoinSet::new();
        for cid in chat_ids {
            let permit_sem = Arc::clone(&sem);
            let cfg_clone = cfg.clone();
            let backend_dir = self.data_dir.clone();
            set.spawn(async move {
                let _permit = permit_sem.acquire().await.ok()?;
                let backend = LarkBackend::new(backend_dir);
                match tokio::time::timeout(
                    Duration::from_secs(4),
                    backend.fetch_latest_message(&cfg_clone, &cid),
                )
                .await
                {
                    Ok(Ok(Some((preview, ts)))) => Some((cid, preview, ts)),
                    _ => None,
                }
            });
        }
        while let Some(res) = set.join_next().await {
            if let Ok(Some(item)) = res {
                self.store.update_last_messages(vec![item]);
            }
        }
    }

    pub async fn resolve_target(&self, raw: &str) -> Result<ConversationTarget> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            bail!("目标不能为空");
        }
        if let Some(parsed) = parse_ref(trimmed) {
            return Ok(self.target_from_id(parsed.kind, &parsed.id));
        }
        if trimmed.starts_with("ou_") {
            return Ok(self.target_from_id(RefKind::Person, trimmed));
        }
        if trimmed.starts_with("oc_") {
            return Ok(self.target_from_id(RefKind::Chat, trimmed));
        }

        let candidates = self.search_hybrid(trimmed, SearchScope::All).await?;
        let exact: Vec<&CandidateRow> = candidates.iter().filter(|r| r.name == trimmed).collect();
        let pool: Vec<&CandidateRow> = if !exact.is_empty() {
            exact
        } else {
            candidates.iter().collect()
        };
        if pool.is_empty() {
            bail!("找不到飞书里的「{trimmed}」");
        }
        if pool.len() > 1 {
            let list = pool
                .iter()
                .take(8)
                .map(|r| {
                    let dept = r
                        .department
                        .as_deref()
                        .map(|d| format!("·{d}"))
                        .unwrap_or_default();
                    format!("{}{}（{}）", r.name, dept, r.ref_uri)
                })
                .collect::<Vec<_>>()
                .join("、");
            bail!("「{trimmed}」匹配到多个对象：{list}。请明确指定其中一个引用。");
        }
        let chosen = pool[0];
        let kind = match chosen.kind {
            CandidateKind::Person => RefKind::Person,
            CandidateKind::Chat => RefKind::Chat,
        };
        Ok(self.target_from_id(kind, &chosen.id))
    }

    fn target_from_id(&self, kind: RefKind, id: &str) -> ConversationTarget {
        match kind {
            RefKind::Person => {
                let p = self.store.person(id);
                ConversationTarget {
                    kind: RefKind::Person,
                    id: id.to_string(),
                    name: p
                        .as_ref()
                        .map(|x| x.name.clone())
                        .unwrap_or_else(|| id.to_string()),
                    department: p.as_ref().and_then(|x| x.department.clone()),
                    member_count: None,
                    is_external: p.as_ref().map(|x| x.is_external).unwrap_or(false),
                    p2p_chat_id: p.as_ref().and_then(|x| x.p2p_chat_id.clone()),
                }
            }
            RefKind::Chat => {
                let c = self.store.chat(id);
                ConversationTarget {
                    kind: RefKind::Chat,
                    id: id.to_string(),
                    name: c
                        .as_ref()
                        .map(|x| x.name.clone())
                        .unwrap_or_else(|| id.to_string()),
                    department: None,
                    member_count: c.as_ref().and_then(|x| x.member_count),
                    is_external: c.as_ref().map(|x| x.is_external).unwrap_or(false),
                    p2p_chat_id: None,
                }
            }
        }
    }

    pub async fn read_conversation(
        &self,
        target_raw: &str,
        limit: Option<usize>,
    ) -> Result<ReadConversationResult> {
        let cfg = self.config();
        let target = self.resolve_target(target_raw).await?;
        let self_oid = match self.self_open_id() {
            Some(oid) => Some(oid),
            None => self.auth_status().await.user_open_id,
        };
        let mut names: HashMap<String, String> = self
            .store
            .all_people()
            .into_iter()
            .map(|p| (p.open_id, p.name))
            .collect();

        if target.kind == RefKind::Chat
            && let Ok(members) = self.backend.list_chat_members(&cfg, &target.id).await
        {
            for m in &members {
                names.insert(m.open_id.clone(), m.name.clone());
            }
            self.store.merge_people(members);
        }

        let eff_limit = limit.unwrap_or(cfg.default_limit).clamp(1, 100);
        let res = self
            .backend
            .read_conversation(
                &cfg,
                target.clone(),
                eff_limit,
                &names,
                self_oid.as_deref(),
            )
            .await?;

        if target.kind == RefKind::Chat {
            self.store.touch_chat(&target.id, Some(&target.name));
            if let (Some(preview), Some(ts)) =
                (res.last_message_preview.clone(), res.last_message_at)
            {
                self.store
                    .update_last_messages(vec![(target.id.clone(), preview, ts)]);
            }
        } else {
            self.store.touch_person(
                &target.id,
                Some(&target.name),
                res.resolved_chat_id.as_deref(),
            );
            if let (Some(cid), Some(preview), Some(ts)) = (
                res.resolved_chat_id.clone(),
                res.last_message_preview.clone(),
                res.last_message_at,
            ) {
                self.store.update_last_messages(vec![(cid, preview, ts)]);
            }
        }
        Ok(res)
    }

    pub async fn send_message(
        &self,
        target_raw: &str,
        text: Option<&str>,
        card: Option<Value>,
        requested_format: Option<&str>,
    ) -> Result<SendMessageResult> {
        let cfg = self.config();
        let trimmed_text = text.map(|s| s.trim()).filter(|s| !s.is_empty());

        let normalized_card: Option<Value> = match card {
            Some(Value::String(s)) => {
                let s = s.trim();
                if s.is_empty() {
                    None
                } else {
                    let parsed: Value = serde_json::from_str(s)
                        .map_err(|e| anyhow::anyhow!("card 不是合法的 JSON：{e}"))?;
                    Some(parsed)
                }
            }
            Some(Value::Null) => None,
            Some(v) => Some(v),
            None => None,
        };

        let (card_json_str, card_preview) = if let Some(mut val) = normalized_card {
            let Some(obj) = val.as_object_mut() else {
                bail!("card 必须是飞书卡片 JSON 对象");
            };
            if !obj.contains_key("body")
                && !obj.contains_key("elements")
                && !obj.contains_key("header")
            {
                bail!("card 缺少 body / elements / header 字段，请传入合法的飞书卡片 JSON");
            }
            if obj.contains_key("body") && !obj.contains_key("schema") {
                obj.insert("schema".into(), Value::String("2.0".into()));
            }
            let title = obj
                .get("header")
                .and_then(|h| h.pointer("/title/content"))
                .and_then(|t| t.as_str())
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .map(|t| format!("[卡片] {t}"));
            let serialized = serde_json::to_string(&val)?;
            (Some(serialized), title)
        } else {
            (None, None)
        };

        let format = if card_json_str.is_some() {
            MessageFormat::Card
        } else {
            requested_format
                .and_then(MessageFormat::parse_loose)
                .unwrap_or(MessageFormat::Text)
        };

        if card_json_str.is_none() && trimmed_text.is_none() {
            bail!("消息内容是空的（请提供 text 或 card）");
        }

        let target = self.resolve_target(target_raw).await?;
        let sent = self
            .backend
            .send_message(
                &cfg,
                target.clone(),
                trimmed_text,
                card_json_str.as_deref(),
                format,
            )
            .await?;

        let sent_now = now_ms();
        let preview = card_preview
            .or_else(|| {
                trimmed_text.map(|t| t.split_whitespace().collect::<Vec<_>>().join(" "))
            })
            .unwrap_or_else(|| "[卡片]".to_string());
        if target.kind == RefKind::Chat {
            self.store.touch_chat(&target.id, Some(&target.name));
            self.store
                .update_last_messages(vec![(target.id.clone(), preview, sent_now)]);
        } else {
            self.store
                .touch_person(&target.id, Some(&target.name), sent.chat_id.as_deref());
            if let Some(ref cid) = sent.chat_id.as_ref().or(target.p2p_chat_id.as_ref()) {
                self.store
                    .update_last_messages(vec![((*cid).clone(), preview, sent_now)]);
            }
        }
        self.notify_resources_changed();
        Ok(sent)
    }

    pub async fn recall_message(
        self: &Arc<Self>,
        message_id: &str,
    ) -> Result<RecallMessageResult> {
        let trimmed = message_id.trim();
        if trimmed.is_empty() {
            bail!("message_id 不能为空");
        }
        let cfg = self.config();
        let res = self.backend.recall_message(&cfg, trimmed).await?;
        self.notify_resources_changed();
        let svc = Arc::clone(self);
        tokio::spawn(async move {
            svc.refresh_live_recent(5).await;
        });
        Ok(res)
    }

    pub async fn list_chat_members(
        &self,
        target_raw: &str,
    ) -> Result<(ConversationTarget, Vec<PersonRecord>)> {
        let cfg = self.config();
        let target = self.resolve_target(target_raw).await?;
        if target.kind != RefKind::Chat {
            bail!("「{}」不是群聊，无法列出群成员", target.name);
        }
        let members = self.backend.list_chat_members(&cfg, &target.id).await?;
        self.store.merge_people(members.clone());
        Ok((target, members))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Poll, Waker};

    #[tokio::test(flavor = "current_thread")]
    async fn only_background_keyword_hits_return_before_online_search_runs() {
        let dir = tempfile::tempdir().unwrap();
        let svc = HubService::new(dir.path().to_owned());
        svc.store.touch_person("ou_1", Some("张三"), Some("oc_1"));
        svc.store.touch_chat("oc_2", Some("研发组"));
        svc.store
            .update_last_messages(vec![("oc_1".into(), "收到".into(), 1234)]);

        // Poll once without yielding to the spawned CLI task. No network or timing assumptions.
        let first_poll = |query: &str| {
            std::pin::pin!(svc.mention_search(query)).poll(&mut Context::from_waker(Waker::noop()))
        };
        let Poll::Ready(people) = first_poll("zs") else {
            panic!("cached pinyin hit waited for the network");
        };
        assert_eq!(people[0].id, "ou_1");
        assert_eq!(people[0].last_message_preview.as_deref(), Some("收到"));
        assert_eq!(people[0].last_message_at, Some(1234));
        let Poll::Ready(groups) = first_poll("#研发") else {
            panic!("cached group hit waited for the network");
        };
        assert_eq!(groups[0].id, "oc_2");
        assert!(first_poll("unknown").is_pending());

        svc.update_config(|cfg| cfg.sync_mode = SyncMode::Realtime)
            .unwrap();
        assert!(first_poll("zs").is_pending());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn group_result_does_not_hide_a_pending_person_on_a_miss() {
        let dir = tempfile::tempdir().unwrap();
        let svc = HubService::new(dir.path().to_owned());
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        let mut search = std::pin::pin!(svc.background_candidates("Alex", vec![], rx));
        svc.store.touch_chat("oc_team", Some("Alex team"));
        tx.try_send(()).unwrap();
        assert!(search.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_pending());
        svc.store.touch_person("ou_alex", Some("Alex"), None);
        tx.try_send(()).unwrap();
        let rows = search.await;
        assert!(rows.iter().any(|r| r.id == "ou_alex"));
        assert!(rows.iter().any(|r| r.id == "oc_team"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn only_changes_to_visible_candidates_signal_a_refresh() {
        let dir = tempfile::tempdir().unwrap();
        let svc = HubService::new(dir.path().to_owned());
        let mut changes = svc.subscribe_resources_changed();
        let (tx, rx) = tokio::sync::mpsc::channel(2);
        svc.store.touch_person("ou_one", Some("Alex One"), None);
        let local = svc.local_candidates("Alex", SearchScope::All);
        let rows = svc.background_candidates("Alex", local, rx).await;
        assert_eq!(rows.len(), 1);
        tx.try_send(()).unwrap();
        tokio::task::yield_now().await;
        assert!(changes.try_recv().is_err());
        svc.store.touch_person("ou_two", Some("Alex Two"), None);
        tx.try_send(()).unwrap();
        drop(tx);
        tokio::time::timeout(Duration::from_secs(1), changes.recv()).await.unwrap().unwrap();
        assert!(changes.try_recv().is_err());
    }
}
