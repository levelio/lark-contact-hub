# Lark Contact Hub (`@LarkContact`)

> **简体中文** | [English](./README.en.md)

专为 **Codex** 打造的飞书（Feishu / Lark）联系人与会话插件：**纯 Rust 单二进制 Stdio MCP Server**（约 1.9 MB，无 GUI、无常驻 HTTP 端口、零 Python / Node 运行时依赖），原生集成 **OpenAI Composer `@-Mentions` (`openai/mentions`)**、**结构化设置 (`openai/settings`)** 与 **MCP App 内联交互面板**。

---

## 核心特性

### 1. 输入框原生 `@LarkContact` 毫秒级选人与选群
- **全维度拼音混合搜索**：支持中文姓名、全拼、拼音首字母（如 `lxx`、`zs`）、邮箱与 `#群名` 筛选；同时覆盖内部同事、外部联系人与群聊。
- **人 + 群统一按真实活跃时间倒序**：默认列表将私聊联系人与群聊按最新消息活跃时间混排，一眼定位当前活跃对话。
- **唯一身份 URI 绑定**：选中后直接附带规范 URI（`feishu://conversation/<你的open_id>/<ou_xxx|oc_xxx>`）与真实头像（缺失时自动生成首字徽章），AI 无需二次搜人，彻底避免重名误发。
- **近实时消息预览 + 缓存上限保护**：
  - 后台每 **45 秒** 静默增量刷新近期活跃会话与最新 1 条消息预览（识别文本、`[图片]`、`[卡片]`、`[链接]`、`[系统消息]`、`[文件]` 等）与时间；
  - 后台模式启动时检查缓存，过期后按活跃顺序分页预取私聊和群聊，每 15 分钟更新一次。首批会话先写入，最多读取 50 页，每页 100 条。预取范围限于可见会话，不包含整个企业通讯录。
  - 输入关键词后，本地命中立即返回。未命中时最多等 2.5 秒，普通搜索优先等联系人，`#群名` 只查群。超过时限继续补查，候选发生变化时发送资源列表变更通知。当前下拉列表能否自动更新取决于客户端，必要时需重新输入关键词。
  - 本地缓存内置硬上限（最多 **1,000 位联系人 / 2,000 个群 / 单条预览 160 字符**），按活跃度自动淘汰，不缓存历史聊天记录与图片文件，长期使用不膨胀。

### 2. 以个人身份读取与发送飞书消息
- **严格复用本机 `lark-cli` 个人登录态**（`--as user`），无需自建企业机器人或管理 AppSecret。
- **默认纯文本发送，卡片自由编排**：
  - 日常消息默认使用纯文本，简洁自然；
  - 当你在对话中说「用飞书卡片发送」时，Agent 可根据信息内容自由设计完整的 **飞书卡片 JSON 2.0**（标题栏、配色头、Markdown、分割线、多列布局、表格、折叠面板、跳转链接按钮等均不设限）。

### 3. 一站式「授权与设置」内联面板（中 / 英双语）
- 插件详情页收口为单一入口 **`授权与设置`**，副标题实时展示当前授权账号、权限完整度与本地缓存数量。
- 点击即可在 Codex 内直接弹出交互面板，一站式完成：
  - **一键授权 / 扫码登录 / 一键补齐权限**（自动包含个人发消息权限 `im:message.send_as_user`）；
  - **拖拽自定义 `@LarkContact` 候选行显示**（类似 T3 Code 的实时让位动画 + 顶部高仿 Codex 暗色预览，可在「主文案 / 副文案 / 已隐藏」间自由编排 `类型`、`名称`、`消息`、`时间`、`部门`、`外部`、`人数`、`邮箱`、`简介` 及 `·` / `间距` / `|` 分隔符）；
  - **过滤免打扰群**、**消息预览字数**、**默认读取消息条数**；
  - **中 / 英双语支持**：默认自动跟随 Codex / 系统语言（`hostContext.locale`），也可在面板中随时切换 `自动 / 中文 / English`。

---

## 快速开始

### 1. 前置依赖

- **Node.js 18+** 与飞书官方 CLI（`@larksuite/cli`）：

```bash
npm install -g @larksuite/cli
lark-cli config init --new
```

> 个人授权与 `im:message.send_as_user` 权限既可在终端运行 `lark-cli auth login --domain im,contact --scope im:message.send_as_user`，也可以装好插件后直接点 Codex 插件页的 **`授权与设置` → 一键授权** 完成。

### 2. 一行命令安装 / 升级（推荐：无需 Rust，不依赖 `codex` 命令）

支持 **macOS（Apple Silicon / Intel）** 与 **Windows（x64 / ARM64）**，无论本机是只装了 ChatGPT / Codex 桌面端，还是已装 `codex` CLI，均可直接执行（安装与升级都是同一条命令；首次启动自动从 GitHub Releases 下载对应平台单二进制）：

**macOS / Linux：**
```bash
curl -fsSL https://raw.githubusercontent.com/levelio/lark-contact-hub/main/scripts/install.sh | sh
```

**Windows (PowerShell)：**
```powershell
irm https://raw.githubusercontent.com/levelio/lark-contact-hub/main/scripts/install.ps1 | iex
```

> 如果本机已安装 `codex` CLI，也可以直接用原生命令：
> ```bash
> codex plugin marketplace add levelio/lark-contact-hub --ref main
> codex plugin add lark-contact-hub@lark-contact-hub
> ```
> 团队管理员亦可在 OpenAI Admin Console（`Workspace > Plugins > Import marketplace`）直接导入 `levelio/lark-contact-hub`。

安装完成后 **重启 Codex / ChatGPT 桌面端**：
- 在输入框输入 **`@LarkContact`** 搜索并选中飞书联系人或群聊；
- 在插件详情页点击 **`授权与设置`** 管理个人授权、同步方式（后台更新 / 实时更新）与候选行显示样式。

### 3. 本地源码编译安装（开发者）

如果你修改了 Rust 源码想在本地测试：

```bash
# macOS / Linux
sh scripts/install-codex-plugin.sh
```

```powershell
# Windows (PowerShell)
.\scripts\install-codex-plugin.ps1
```

卸载本地插件：

```bash
sh scripts/uninstall-codex-plugin.sh
```

### 4. 发版流程（维护者）

GitHub Actions 已配置好 **macOS（arm64 / x64）+ Windows（x64）+ Linux（x64）** 自动构建与发版：

- **自动发版（默认）**：PR 合并到 `main` 后会自动递增版本号（默认 patch `+0.0.1`；PR 带 `release:minor` / `release:major` 标签可按需升位；带 `skip-release` 标签或标题含 `[skip release]` 可跳过发版），同步更新 `Cargo.toml`、`Cargo.lock` 与 `plugin.json`，打 Tag 并发布 GitHub Release。
- **手动发版**：如需手动发版，同步更新 `Cargo.toml` 与 `plugins/lark-contact-hub/.codex-plugin/plugin.json` 中的版本号后打 Tag 并推送：

```bash
git tag v0.1.0
git push origin v0.1.0
```

---

## 使用示例

在 Codex 输入框中敲 `@LarkContact` 选中目标后，直接自然语言交互：

- `@LarkContact[张三] 看看他最近发了什么，帮我总结一下要点`
- `@LarkContact[项目对接群] 帮我整理今天的发布进展，用飞书卡片发到群里`
- `@LarkContact[张三] 把我刚才发给他的那条消息撤回`
- `@LarkContact[产品评审群] 列出群里的成员`
- `打开飞书设置面板检查一下授权状态`

---

## MCP 工具一览

| 工具名 | 用途 |
| :--- | :--- |
| `feishu_mention_search` | OpenAI Composer `@LarkContact` 候选搜索，返回带规范 URI 与头像的 `resource_link` |
| `feishu_open_settings` | 打开内联「授权与设置」MCP App 交互面板 |
| `feishu_settings_read` / `feishu_settings_update` | Codex 原生 `openai/settings` 读取与配置持久化 |
| `feishu_find_contact` | 按姓名、拼音、首字母、邮箱或 `#群名` 混合搜索联系人与群聊 |
| `feishu_read_conversation` | 以个人身份读取私聊或群聊最近历史消息 |
| `feishu_send_message` | 以个人身份发送纯文本或 Agent 自主设计的飞书卡片 JSON 2.0 |
| `feishu_recall_message` | 以个人身份按 `message_id` 撤回已发送的消息（支持刚发消息与会话历史消息） |
| `feishu_list_chat_members` | 列出群成员并写入本地缓存 |
| `feishu_auth_status` / `feishu_authorize` / `feishu_probe` | 检查授权与缺失权限、发起扫码/浏览器个人授权、同步最近联系人与消息预览 |

---

## 隐私与本地数据

- 本仓库**不包含任何个人令牌或聊天数据**，可安全分享或推送到团队 Git 仓库。
- 登录令牌完全由本机 `lark-cli` 托管；
- 插件仅在用户私有目录保存配置与轻量索引缓存（Unix 权限 `0600`）：
  - macOS：`~/Library/Application Support/lark-contact-hub/{settings.json,state-v2.json}`
  - Linux：`~/.config/lark-contact-hub/{settings.json,state-v2.json}`
  - 可通过环境变量 `LARK_HUB_DATA_DIR` 自定义目录。
  - 新版在没有 `state-v2.json` 时读取旧的 `state.json` 作为初始缓存，之后单独写入新版文件，避免仍在运行的旧进程覆盖预热结果。清空缓存时请在退出插件后一起移除这两个文件。

---

## 项目结构

```text
lark-contact-hub/
├── .agents/plugins/marketplace.json  # Codex Marketplace 索引（支持 GitHub 直接分发）
├── .github/workflows/
│   ├── ci.yml                        # macOS + Windows 持续集成检查与测试
│   └── release.yml                   # Tag 触发全平台（macOS arm64/x64、Windows x64、Linux）发版
├── plugins/lark-contact-hub/         # 轻量 Codex 插件包（< 15 KB，跨平台运行）
│   ├── .codex-plugin/plugin.json     # 插件清单（@LarkContact 入口、图标、Skill、MCP）
│   ├── .mcp.json                     # Stdio MCP 入口（调用 ./bin/launcher.mjs）
│   ├── bin/launcher.mjs              # 跨平台启动器（自动识别系统并按需拉取 Release 二进制）
│   ├── assets/feishu.svg             # 插件与输入框图标
│   └── skills/lark-contact/SKILL.md  # Codex Agent 操作与卡片设计规范
├── scripts/
│   ├── install.sh                    # macOS / Linux 一行安装与升级（免 Rust、免 codex CLI）
│   ├── install.ps1                   # Windows PowerShell 一行安装与升级（免 Rust、免 codex CLI）
│   ├── install-codex-plugin.sh       # macOS / Linux 本地源码编译安装
│   ├── install-codex-plugin.ps1      # Windows 本地源码编译安装
│   └── uninstall-codex-plugin.sh     # 卸载本地插件与配置注册
└── src/
    ├── main.rs                       # 纯 Stdio MCP 入口与后台近实时同步循环
    ├── mcp.rs                        # MCP JSON-RPC、openai/mentions、openai/settings 与双语文案
    ├── service.rs                    # 混合搜索、并发消息预览拉取、会话读写与卡片发送
    ├── feishu.rs                     # lark-cli 封装（跨 macOS / Windows 兼容）
    ├── store.rs                      # 统一活跃排序、拼音检索与硬上限自动裁剪缓存
    ├── pinyin.rs                     # 中文全拼与首字母匹配引擎
    ├── config.rs                     # 设置持久化、候选行布局与语言自动检测
    └── ui/settings_app.html          # 内嵌零依赖 MCP App 面板（扫码授权 + FLIP 拖拽编排）
```

---

## 开发与测试

```bash
cargo check --all-targets
cargo test
cargo build --release
```
