use serde_json::{json, Value};

/// 模型显示名 → (canonical config_name, 内部 model_name) 映射
/// 大小写不敏感：客户端可传入 "doubao-seed-2.1-turbo" 或 "Doubao-Seed-2.1-Turbo"
/// 与上游 batch_get_detail_param（solo_work_lite，2026-09 实测）同步。
/// 未收录模型返回 None（官方新上架等，调用侧原样透传）
fn model_config(model: &str) -> Option<(&'static str, &'static str)> {
    let pair = match model.to_lowercase().as_str() {
        "doubao-seed-evolving" => ("Doubao-Seed-Evolving", "Doubao-Seed-Evolving__dev"),
        "doubao-seed-2.1-pro" | "seed-code-pro-0430" => {
            ("Doubao-Seed-2.1-Pro", "Doubao-Seed-2.1-Pro__dev")
        }
        "doubao-seed-2.1-turbo" => ("Doubao-Seed-2.1-Turbo", "Doubao-Seed-2.1-Turbo__dev"),
        "doubao-seed-code" => ("Doubao-Seed-Code", "Doubao-Seed-Code__dev"),
        "glm-5.3-flash" => ("glm-5.3-flash", "glm-5.3-flash__dev"),
        "qwen3.8-flash" => ("qwen3.8-flash", "qwen3.8-flash__dev"),
        "glm-5.2" => ("glm-5.2", "glm-5.2__dev"),
        "glm-5.3" => ("glm-5.3", "glm-5.3__dev"),
        "glm-5" => ("glm-5", "glm-5__dev"),
        "glm-5-turbo" => ("glm-5-turbo", "glm-5-turbo__dev"),
        // deepseek-v4.1-flash 仅在 solo_agent 视图可用（solo_work_lite 下报 4001），
        // 且 solo_agent 位内部名为点号风格（下划线变体报 4023 model unknown，2026-09-22 实测）
        "deepseek-v4.1-flash" => ("deepseek-v4.1-flash", "deepseek-v4.1-flash__dev"),
        "deepseek-v4-flash" => ("DeepSeek-V4-Flash", "deepseek_v4_flash__dev"),
        "deepseek-v4-flash-official" => (
            "DeepSeek-V4-Flash-Official",
            "DeepSeek-V4-Flash-Official__dev",
        ),
        "deepseek-v4-pro" => ("DeepSeek-V4-Pro", "deepseek_v4_pro__dev"),
        "deepseek-v4-pro-official" => ("DeepSeek-V4-Pro-Official", "DeepSeek-V4-Pro-Official__dev"),
        "kimi-k2.6" => ("kimi-k2.6", "kimi-k2.6__dev"),
        "kimi-k2.7-code" => ("kimi-k2.7-code", "kimi-k2.7-code__dev"),
        "kimi-k2.8-preview" => ("kimi-k2.8-preview", "kimi-k2.8-preview__dev"),
        "kimi-k3" => ("kimi-k3", "kimi-k3__dev"),
        "minimax-m3" => ("minimax-m3", "minimax-m3__dev"),
        "qwen3.8-max" => ("qwen3.8-max", "qwen3.8-max__dev"),
        "qwen-3.7-plus" => ("qwen-3.7-plus", "qwen-3.7-plus__dev"),
        // 未收录模型返回 None → 调用侧按实证规律原样透传（见 prepare_llm_chat_body）；
        // 旧兜底 DeepSeek-V4-Flash 会把官方新上架模型静默路由到错误模型，比报 4023 更糟
        _ => return None,
    };
    Some(pair)
}

/// content 取文本：裸字符串或文本块数组拼接（忽略图片块等非文本块）
fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join(""),
        _ => String::new(),
    }
}

/// 客户端注入的包裹标签剥离（预览专用）：agent 客户端会把自己的元信息拼进 user
/// 消息正文，这些标签对官网「会话概述」毫无意义，且**占据预览开头**把真实提问挤掉。
/// 实测样本（2026-11-28）：`<user_query>你是谁</use` / `<session> 你好 </sessi`
/// ——上游预览只取前 20 个字符，标签一占满就只剩标签本身。
///
/// 处理顺序：先删整块（成对标签连内容一起删，这些容器装的是上下文/元信息），
/// 再删残余标签本身（`<user_query>` / `<session>` 这类只包住用户原话的标签，
/// **内容必须保留**）。
///
/// 注意 `<session>` 属后者：探针实证标题请求的 user 正文就是
/// `<session>你好啊</session>`——它是用户原话的容器，若整块删掉预览就变空串，
/// 上游随即回填占位文案 `Prompt`。
fn strip_client_tags(text: &str) -> String {
    // 整块删除：这些容器里装的是客户端注入的上下文/元信息，不是用户原话。
    // 与「用户原话」同类的 harness 元信息块（实测样本见 11-24 / 11-29 账单）：
    // - `task-notification`：后台任务完成/中断通知，轮次中途追加成一条 user 消息；
    // - `turn_aborted`：上一轮被用户打断的声明，常见于用户紧接着发新问题的那次请求；
    // - `model_switch`：用户切换模型的声明。
    // 三者都是元信息，整条只剩它们时不能当作「用户新问题」。
    static BLOCK_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let block_re = BLOCK_RE.get_or_init(|| {
        regex::Regex::new(
            r"(?s)\s*<(system-reminder|task-notification|turn_aborted|model_switch|session_context|environment_context|workspace_context|user_info|additional_context|context|system_info)\b[^>]*>.*?</(?:system-reminder|task-notification|turn_aborted|model_switch|session_context|environment_context|workspace_context|user_info|additional_context|context|system_info)>\s*",
        )
        .expect("client block tag regex")
    });
    let no_blocks = block_re.replace_all(text, " ");
    // 仅删标签本身：这类标签只负责包裹用户原话，内容必须保留
    static WRAPPER_RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let wrapper_re = WRAPPER_RE.get_or_init(|| {
        regex::Regex::new(
            r"</?(user_query|user_input|user_message|session|query|prompt|human|user_request|task)\b[^>]*>",
        )
        .expect("client wrapper tag regex")
    });
    let stripped = wrapper_re.replace_all(&no_blocks, " ");
    // 连续空白压成单个空格（多块剥离后常残留空行/缩进）
    let mut out = String::with_capacity(stripped.len());
    let mut pending_ws = false;
    for ch in stripped.chars() {
        if ch.is_whitespace() {
            pending_ws = !out.is_empty();
        } else {
            if pending_ws {
                out.push(' ');
                pending_ws = false;
            }
            out.push(ch);
        }
    }
    out.trim_end().to_string()
}

/// 消息种子：从 `core_user_text`（提取 `<user_query>`/`<session>` 内的用户原话）
/// 派生，标题请求与真实提问使用不同种子域——两者是两次独立模型调用，各自应有
/// 独立的 `X-Conversation-Message-ID` / `X-Request-ID`。
pub(crate) fn last_turn_seed(obj: &Value) -> Option<String> {
    let text = canonical_user_text(obj)?;
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    // 与 stable_conversation_seed 同口径：标题请求用独立种子域，避免与真实提问
    // 派生出同一上游会话 id（并发重复会被上游丢弃其一）
    h.update(if is_title_generation_request(obj) {
        b"trae-title-seed".as_slice()
    } else {
        b"trae-turn-seed".as_slice()
    });
    h.update([0u8]);
    h.update(text.as_bytes());
    Some(format!("{:x}", h.finalize()).chars().take(32).collect())
}

/// 种子/预览统一的用户原话：剥离客户端标签，并去掉跨池 fallback 可能已注入的
/// 标题前缀，保证同一请求重复 prepare 时种子不漂移、前缀不叠加。
fn canonical_user_text(obj: &Value) -> Option<String> {
    let text = core_user_text(obj)?;
    Some(
        text.strip_prefix(TITLE_PREVIEW_PREFIX)
            .unwrap_or(&text)
            .to_string(),
    )
}

/// 提取「用户本轮真正问的那句话」——会话种子的唯一依据。
///
/// 客户端把同一句提问用不同标签包在不同请求里（实测 `dup_probe.jsonl`）：
/// - 真实提问：`<system-reminder>…一堆上下文…</system-reminder>` 里嵌
///   `<user_query>你好啊</user_query>`
/// - 标题生成：user 正文就是 `<session>\n你好啊\n</session>`
///
/// 提取顺序（取到即止）：`<user_query>` → `<session>` → 剥离全部标签后的全文。
/// 这样两个请求都得到「你好啊」，派生同一会话种子 → 上游只记一条。
///
/// 从最后一条 user 消息往前扫，**跳过剥完什么都不剩的消息**（整条都是
/// `<task-notification>` / `<system-reminder>` 这类客户端注入块）。harness 会在
/// 一轮中途把后台任务通知作为新的 user 消息追加进来再发起一次模型调用；若照旧取
/// 「最后一条 user」，这次续跑会拿到通知原文当种子 → 上游多记一条、会话说明还变成
/// 通知内容（2026-11-29 实测：一次提问被拆成「提问」+「task-notification」两行）。
/// 回退到最近一条真实用户提问，续跑与本轮合并成同一条记录。
fn core_user_text(obj: &Value) -> Option<String> {
    let messages = obj.get("messages")?.as_array()?;
    for msg in messages.iter().rev() {
        if msg.get("role").and_then(Value::as_str) != Some("user") {
            continue;
        }
        let Some(content) = msg.get("content") else {
            continue;
        };
        let raw = content_text(content);
        if raw.trim().is_empty() {
            continue;
        }
        if let Some(inner) = extract_tag_body(&raw, "user_query") {
            return Some(inner);
        }
        if let Some(inner) = extract_tag_body(&raw, "session") {
            return Some(inner);
        }
        let stripped = strip_client_tags(&raw);
        // 整条都是注入块 → 不是用户原话，继续向前找
        if !stripped.trim().is_empty() {
            return Some(stripped);
        }
    }
    None
}

/// 取 `<tag>…</tag>` 内文（靠前第一段，允许属性）；无该标签返回 None。
fn extract_tag_body(text: &str, tag: &str) -> Option<String> {
    let open_prefix = format!("<{}", tag);
    let start = text.find(&open_prefix)?;
    // 跳过开始标签本身（可能带属性）
    let after_open = text[start..].find('>')? + start + 1;
    let close = format!("</{}>", tag);
    let end_rel = text[after_open..].find(&close)?;
    let body = text[after_open..after_open + end_rel].trim().to_string();
    (!body.is_empty()).then_some(body)
}

/// 会话稳定种子（决定上游「一条会话记录」的粒度）。
///
/// 粒度 = **一个问题一条记录**：官方客户端同一窗口连问三次，官网用量页就是三条。
/// 种子取**本轮 user 消息里的用户原话**（`core_user_text` → `trae-turn-seed` 指纹）：
/// 用户提出新问题 → 新种子 → 新记录；同一次任务的重试/换号重发/工具轮续写，
/// 本轮输入不变 → 同种子 → 仍只一条。
///
/// **重要（2026-11-28 实测教训）**：不要试图让「真实提问」与「标题生成请求」共用
/// 同一个上游 session_id。两个请求几乎并发到达，上游拿到同一 session_id 后会当成
/// 重复请求丢弃一个——表现为首条消息在官网**完全没有记录**（真实提问那条消失），
/// 直到第二条消息才恢复正常。会话标识只表达「同一轮对话」，并发去重不该在这里做。
///
/// 客户端显式给了 `conversation_id` 时优先用它——那是客户端自己划定的记录边界。
/// 必须在清洗前从原始请求体取值：清洗种子含 attempt/换号分量，清洗后取会逐轮漂移。
pub(crate) fn stable_conversation_seed(obj: &Value) -> Option<String> {
    if let Some(cid) = obj
        .get("conversation_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(cid.chars().take(128).collect());
    }
    let basis = canonical_user_text(obj)?;
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    // 标题生成请求与真实提问用**不同种子域**：两者几乎并发到达，若派生同一个
    // 上游 session_id，上游会把它当重复请求丢弃其一——表现为首条消息在官网
    // 完全没有记录（真实提问那条消失）。标题请求是独立的一次模型调用，本就该
    // 有自己的会话记录（官方客户端也是这样），所以种子必须区分开。
    h.update(if is_title_generation_request(obj) {
        b"trae-title-seed".as_slice()
    } else {
        b"trae-turn-seed".as_slice()
    });
    h.update([0u8]);
    h.update(basis.as_bytes());
    Some(format!("{:x}", h.finalize()).chars().take(32).collect())
}

/// WB/Buddy 轮次种子：只取本轮 user 原话。
///
/// 不能复用 `conversation_id`：客户端显式给的会话 id 跨多轮不变，拿它当轮次种子
/// 会让同一会话的每一轮都落到同一个 `X-Conversation-Request-ID` / message id，
/// 多轮被上游合并成一条。轮次必须按“本轮输入”派生。
///
/// 标题请求使用独立种子域：实测标题与主消息共用同一个 request id 时，上游只保留
/// 一条记录（主消息被丢弃）。标题单独一条是官方行为，不需要合并。
pub(crate) fn stable_wb_turn_seed(obj: &Value) -> Option<String> {
    let basis = canonical_user_text(obj)?;
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(if is_title_generation_request(obj) {
        b"wb-title-seed".as_slice()
    } else {
        b"wb-turn-seed".as_slice()
    });
    h.update([0u8]);
    h.update(basis.as_bytes());
    Some(format!("{:x}", h.finalize()).chars().take(32).collect())
}

/// WB/Buddy 会话种子：主消息按会话/轮次稳定；标题请求独立成一条。
///
/// 标题请求即使携带了上一池注入的 `conversation_id`，也不能沿用它——否则标题与
/// 主消息共用会话 id/request id，上游会去重成一条。标题记录本就可以单独存在。
pub(crate) fn stable_wb_conversation_seed(obj: &Value) -> Option<String> {
    if !is_title_generation_request(obj) {
        if let Some(cid) = obj
            .get("conversation_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(cid.chars().take(128).collect());
        }
    }
    stable_wb_turn_seed(obj)
}

/// 标题生成请求在官网用量侧显示的前缀（对齐官方客户端的展示：
/// 「生成会话标题 · 你好啊」）。上游的 `user_input_preview` 只回显我们发去的
/// user_input 原文，所以前缀由网关注入，客户端与上游两侧看到的口径一致。
pub(crate) const TITLE_PREVIEW_PREFIX: &str = "生成会话标题 · ";

/// 子 agent 调用在官网用量侧显示的前缀（对齐官方客户端的展示：
/// 「子Agent代码搜索：<提示词>」）。
///
/// 与标题不同，Trae 池的 `user_input_preview` 完全由网关注入（上游只是原样回显
/// `user_input` 字段），上游不会替我们按 `X-Agent-Purpose` 生成本地化前缀，
/// 所以这一段必须由网关自己拼。Buddy 池则相反：前缀由上游按请求头生成
/// （见 wb_route 的 agent_purpose 透传），网关不得重复拼。
pub(crate) const SUBAGENT_PREVIEW_PREFIX: &str = "子Agent代码搜索：";

/// 从客户端 `X-Agent-Purpose`（形如 `subagent:Explore`）判断是否子 agent 调用，
/// 并取出子 agent 名。主对话（`conversation`）/ 标题（`conversation_topic`）/
/// 其余辅助用途（`summary`、`web_fetch` 等）均返回 None——它们不是子 agent。
pub(crate) fn subagent_name_of(purpose: Option<&str>) -> Option<&str> {
    let p = purpose?.trim();
    let name = p.strip_prefix("subagent:")?.trim();
    // `subagent:` 后为空（客户端只标了类别没给名字）仍算子 agent，用统一文案
    Some(if name.is_empty() { "" } else { name })
}

/// 标题生成请求识别（用于给预览加前缀，**不拦截**）。
///
/// 这是 CodeBuddy IDE 自带功能：新建会话/首条消息后会补发一次标题生成请求，
/// 官方客户端同样会产生这条会话记录（所以不必也不该合并掉）。网关只需要让它的
/// 预览带上「生成会话标题 · 」前缀，与官方展示一致。
///
/// 判据要求**两个特征同时命中**，避免把真实提问误标成标题请求：
/// 1. system 提示词包含 `Generate a concise title`（实测原文开头：
///    "Generate a concise title that captures the main topic or goal of this
///    coding session…"，官方模板固定句）；
/// 2. 不带任何 tools（真实编码任务必带工具集）。
///
/// 实测样本（2026-11-28 探针）：标题请求 `msgs=2 tools=0`，user 正文仅
/// `<session>你好啊</session>`；真实提问 `msgs=2 tools=22`。
pub(crate) fn is_title_generation_request(obj: &Value) -> bool {
    if obj
        .get("tools")
        .and_then(Value::as_array)
        .is_some_and(|a| !a.is_empty())
    {
        return false;
    }
    let Some(messages) = obj.get("messages").and_then(Value::as_array) else {
        return false;
    };
    // 跨池 fallback / 重试时，请求体可能已经被上一池 prepare 过一次：system 提示
    // 可能被清洗改写，但 user 正文/ user_input 已带标题前缀。此时仍必须识别为
    // 标题请求，否则它会被当成主消息，派生同一套 id 并再次加前缀。
    if let Some(text) = obj.get("user_input").and_then(Value::as_str) {
        if text.trim_start().starts_with(TITLE_PREVIEW_PREFIX) {
            return true;
        }
    }
    if core_user_text(obj).is_some_and(|text| text.trim_start().starts_with(TITLE_PREVIEW_PREFIX)) {
        return true;
    }
    messages.iter().any(|m| {
        if m.get("role").and_then(Value::as_str) != Some("system") {
            return false;
        }
        let text = content_text(m.get("content").unwrap_or(&Value::Null));
        text.to_ascii_lowercase()
            .contains("generate a concise title")
    })
}

/// 本轮 user 输入原文（注入官网 `user_input_preview` 的值）：取**最后一条 user
/// 消息**（多轮追问时才是本次任务真实输入），剥离客户端注入标签后截断 200 字符。
///
/// 为什么必须剥离：客户端会把元信息拼进 user 正文（`<user_query>你是谁</user_query>`
/// `<session>…</session>` 等），而上游预览只取开头约 20 个字符——标签一占满，
/// 官网就只剩标签本身（实测：`<user_query>你是谁</use`、`<session> 你好 </sessi`）。
///
/// 必须在指纹清洗前取值——否则预览会展示成模板改写后的文本。
pub(crate) fn last_user_input(obj: &Value) -> Option<String> {
    last_user_input_with_purpose(obj, None)
}

/// 同上，附加客户端 `X-Agent-Purpose`：子 agent 调用（`subagent:<名>`）在预览前
/// 拼「子Agent代码搜索：」，与官方客户端在官网的展示一致。
///
/// 仅 Trae 池需要（它的预览 100% 来自网关注入的 `user_input`）；Buddy 池的前缀由
/// 上游按 `X-Agent-Purpose` 请求头自行渲染，调用方不得再传 purpose，否则重复两遍。
pub(crate) fn last_user_input_with_purpose(
    obj: &Value,
    agent_purpose: Option<&str>,
) -> Option<String> {
    // 与会话种子同源：取 <user_query>/<session> 包裹内的用户原话（core_user_text
    // 内部已做标签剥离）。若改用「整条 user 正文再剥离」，标题请求的正文只有
    // `<session>你好啊</session>`，整块剥掉后成空串 → 不注入 → 上游回填 `Prompt`。
    let text = core_user_text(obj)?;
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    // 标题生成请求加官方同款前缀「生成会话标题 · 」。跨池 fallback / 重试可能
    // 让同一请求经过两次 prepare，这里先剥掉已有前缀再补，保证幂等。
    let is_title = is_title_generation_request(obj);
    // 子 agent 前缀同理由网关注入（Trae 上游原样回显 user_input，不会自己加），
    // 同样按「先剥后补」保持幂等
    let is_subagent = !is_title && subagent_name_of(agent_purpose).is_some();
    let text = if is_title {
        text.strip_prefix(TITLE_PREVIEW_PREFIX).unwrap_or(text)
    } else if is_subagent {
        text.strip_prefix(SUBAGENT_PREVIEW_PREFIX).unwrap_or(text)
    } else {
        text
    };
    let prefix = if is_title {
        TITLE_PREVIEW_PREFIX
    } else if is_subagent {
        SUBAGENT_PREVIEW_PREFIX
    } else {
        ""
    };
    // 预留前缀宽度，避免长提问把正文挤出上游约 20 字符的预览窗
    let keep = USER_INPUT_PREVIEW_CHARS.saturating_sub(prefix.chars().count());
    let body: String = text.chars().take(keep).collect();
    Some(format!("{prefix}{body}"))
}

/// 官网预览字段的截断长度（字符）：展示量级，避免请求体膨胀
const USER_INPUT_PREVIEW_CHARS: usize = 200;

/// 本轮 user 输入全文（不截断）：仅用于派生会话种子。
fn last_user_input_full(obj: &Value) -> Option<String> {
    let messages = obj.get("messages")?.as_array()?;
    let last = messages
        .iter()
        .rev()
        .find(|m| m.get("role").and_then(Value::as_str) == Some("user"))?;
    let text = content_text(last.get("content")?);
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// 由（种类 + 账号 + 会话种子）确定性派生 UUID 形态 id：
/// 同账号同任务的每轮请求拿到同一 id，上游会话归属连续；种子缺失（无 messages
/// 且无 conversation_id）时退化为一次性随机 id，行为与改造前一致。
pub(crate) fn stable_uuid(kind: &str, uid: &str, seed: Option<&str>) -> String {
    let Some(seed) = seed else {
        return gen_uuid_like();
    };
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(kind.as_bytes());
    h.update([0u8]);
    h.update(uid.as_bytes());
    h.update([0u8]);
    h.update(seed.as_bytes());
    let hex: String = h.finalize().iter().map(|b| format!("{:02x}", b)).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// 上游 `X-Conversation-Request-ID` / `X-Conversation-Message-ID` 形态：
/// 官方客户端使用 32 位小写十六进制（无连字符），由 `stable_uuid` 去连字符得到。
pub(crate) fn stable_hex_id(kind: &str, uid: &str, seed: Option<&str>) -> String {
    stable_uuid(kind, uid, seed).replace('-', "")
}

/// 生成类似 UUID 的十六进制字符串
fn gen_uuid_like() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let nanos = now.as_nanos();
    let seed = (nanos as u64).wrapping_mul(0x517cc1b727220a95);
    let mut buf = [0u8; 16];
    buf[0..8].copy_from_slice(&seed.to_le_bytes());
    buf[8..16].copy_from_slice(&(seed.wrapping_add(0x9e3779b97f4a7c15)).to_le_bytes());
    let hex: String = buf.iter().map(|b| format!("{:02x}", b)).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// 文本指纹清洗（issue #57）：strip_cc + 模板映射（与 WB 管线同一套规则表）；
/// seed 透传多候选改写选择（issue #122 方案 C1）
fn sanitize_text(s: &str, templates: &[(String, String)], seed: u64) -> String {
    let washed = super::wb_payload::strip_cc_fingerprints(s);
    super::wb_payload::apply_template_map_seeded(&washed, templates, seed)
}

/// content 块数组/裸字符串的文本清洗
fn sanitize_content(content: &mut Value, templates: &[(String, String)], seed: u64) {
    match content {
        Value::Array(blocks) => {
            for b in blocks.iter_mut() {
                if let Some(Value::String(t)) = b.get_mut("text") {
                    *t = sanitize_text(t, templates, seed);
                }
            }
        }
        Value::String(s) => {
            *s = sanitize_text(s, templates, seed);
        }
        _ => {}
    }
}

/// OpenAI 形态请求体的纯清洗（issue #158 P1-1：Qoder 池专用入口）——与
/// prepare_llm_chat_body 共用同一套规则表与文本清洗（strip_cc + 模板映射），
/// 但**不做 Trae 专有形态转换**（function→function_call 改名、content 字符串→
/// 数组均不适用：Qoder 信封构造 normalize_messages 自行处理形态）。
/// 覆盖清洗点：messages[].content（字符串/文本块数组）+ assistant
/// tool_calls[].function.arguments + tools[].function.description（JSON 字符串/
/// 工具描述仅模板映射，与 Trae 同口径——审查修复：此前 Qoder 池工具描述漏洗，
/// 残指纹自检只扫首条 system，该通道残留不可见）。
/// `aggressive`：生效表追加激进短前缀规则（空完成换号重试/池级指纹拦截 TTL
/// 内），与 prepare_llm_chat_body 同款门控。返回改写副本——调用方保留原始
/// peek 供粘性键/session_ctx 取值（清洗不得漂移会话键与记账语义）。
pub fn sanitize_openai_body(
    src: &Value,
    templates: &[(String, String)],
    seed: u64,
    aggressive: bool,
) -> Value {
    let aggressive_rules: Vec<(String, String)>;
    let effective: &[(String, String)] = if aggressive {
        let mut v = templates.to_vec();
        v.extend(super::wb_payload::aggressive_template_rules());
        aggressive_rules = v;
        &aggressive_rules
    } else {
        templates
    };
    let mut obj = src.clone();
    if let Some(msgs) = obj.get_mut("messages").and_then(|m| m.as_array_mut()) {
        for msg in msgs.iter_mut() {
            let Some(m) = msg.as_object_mut() else {
                continue;
            };
            // assistant 历史 tool_calls：function.arguments 为 JSON 字符串，
            // 仅模板映射（OpenAI 形态，不改名不移形态）
            if let Some(tcs) = m.get_mut("tool_calls").and_then(|t| t.as_array_mut()) {
                for tc in tcs.iter_mut() {
                    if let Some(Value::String(args)) = tc.pointer_mut("/function/arguments") {
                        *args = super::wb_payload::apply_template_map_seeded(args, effective, seed);
                    }
                }
            }
            if let Some(content) = m.get_mut("content") {
                sanitize_content(content, effective, seed);
            }
        }
    }
    // 指纹清洗：工具描述仅模板映射（客户端 harness 常在工具描述注入身份痕迹，
    // 与 prepare_llm_chat_body 同口径）
    if let Some(tools) = obj.get_mut("tools").and_then(|t| t.as_array_mut()) {
        for tool in tools.iter_mut() {
            if let Some(Value::String(desc)) = tool.pointer_mut("/function/description") {
                *desc = super::wb_payload::apply_template_map_seeded(desc, effective, seed);
            }
        }
    }
    obj
}

/// OpenAI 请求体 → llm_utils_chat 请求体改写
/// llm_utils_chat 消耗通用积分(product_id 208)
/// `models` 为同步落库的模型目录（查表定 function，热路径有缓存）
/// `sanitize`：指纹清洗开关（沿用全局 wb_sanitize，issue #57——Trae 池此前
/// 从不清洗，客户端 harness 身份句原样透传上游，进入风控名单即全量 11128）
/// `templates`：热更新的指纹改写规则表（load_templates）
/// `variant_seed`：多候选改写种子（issue #122 方案 C1，wb_payload::variant_seed
/// 生成——会话键+请求时间戳绑定请求、attempt 随换号轮换递增）；`aggressive`：
/// 激进清洗开关（issue #122 方案 C2，空完成换号重试/池级指纹拦截 TTL 内为
/// true，追加短前缀规则兜未知身份句变体；sanitize 关闭时不生效）
pub fn prepare_llm_chat_body(
    src: &[u8],
    default_model: &str,
    uid: &str,
    device_id: &str,
    machine_id: &str,
    models: &[super::models_sync::ModelOption],
    sanitize: bool,
    templates: &[(String, String)],
    variant_seed: u64,
    aggressive: bool,
) -> Vec<u8> {
    prepare_llm_chat_body_with_purpose(
        src,
        default_model,
        uid,
        device_id,
        machine_id,
        models,
        sanitize,
        templates,
        variant_seed,
        aggressive,
        None,
    )
}

/// 同上，附加客户端 `X-Agent-Purpose`：子 agent 调用在官网预览里带上
/// 「子Agent代码搜索：」前缀（Trae 上游原样回显 user_input，不自己加前缀）。
/// 非子 agent（None / `conversation` / `conversation_topic` / 辅助用途）行为不变。
#[allow(clippy::too_many_arguments)]
pub fn prepare_llm_chat_body_with_purpose(
    src: &[u8],
    default_model: &str,
    uid: &str,
    device_id: &str,
    machine_id: &str,
    models: &[super::models_sync::ModelOption],
    sanitize: bool,
    templates: &[(String, String)],
    variant_seed: u64,
    aggressive: bool,
    agent_purpose: Option<&str>,
) -> Vec<u8> {
    // 激进清洗（issue #122 方案 C2，与 prepare_wb_chat_body 同款）：生效表后
    // 追加激进短前缀规则（仅重试路径，分配代价可忽略）；sanitize 关闭时无清洗即无升级
    let aggressive_rules: Vec<(String, String)>;
    let templates: &[(String, String)] = if aggressive && sanitize {
        let mut v = templates.to_vec();
        v.extend(super::wb_payload::aggressive_template_rules());
        aggressive_rules = v;
        &aggressive_rules
    } else {
        templates
    };
    let mut obj: Value = match serde_json::from_slice(src) {
        Ok(v) => v,
        Err(_) => return src.to_vec(),
    };
    // 会话种子必须在清洗前取：清洗种子含 attempt/换号分量，从清洗后的 entry
    // 取值会逐轮漂移，导致同一任务每轮派生出不同的上游会话 id
    let conv_seed = stable_conversation_seed(&obj);
    // 用户输入同上：清洗会改写正文（模板映射），必须从原始 body 取，
    // 否则官网预览展示的是洗过的文本。子 agent 调用在此拼官方同款前缀
    // （Trae 上游原样回显 user_input，不会自己加前缀）
    let user_input = last_user_input_with_purpose(&obj, agent_purpose);
    let obj_mut = match obj.as_object_mut() {
        Some(m) => m,
        None => return src.to_vec(),
    };

    // messages content string → [{type:text, text:...}]
    if let Some(msgs) = obj_mut.get_mut("messages").and_then(|m| m.as_array_mut()) {
        for mi in msgs.iter_mut() {
            if let Some(m) = mi.as_object_mut() {
                let role = m
                    .get("role")
                    .and_then(|r| r.as_str())
                    .unwrap_or("")
                    .to_string();

                // assistant tool_calls: function → function_call
                if role == "assistant" {
                    if let Some(tcs) = m.get_mut("tool_calls").and_then(|t| t.as_array_mut()) {
                        // 指纹清洗：function arguments 为 JSON 字符串，仅模板映射
                        //（此时尚未改名 function → function_call，先清洗再改名）
                        if sanitize {
                            for tc in tcs.iter_mut() {
                                if let Some(Value::String(args)) =
                                    tc.pointer_mut("/function/arguments")
                                {
                                    *args = super::wb_payload::apply_template_map_seeded(
                                        args,
                                        templates,
                                        variant_seed,
                                    );
                                }
                            }
                        }
                        let kept: Vec<Value> = tcs
                            .iter_mut()
                            .filter_map(|tc| {
                                let tcm = tc.as_object_mut()?;
                                if let Some(fn_val) = tcm.remove("function") {
                                    tcm.insert("function_call".into(), fn_val);
                                }
                                let has_name = tcm
                                    .get("function_call")
                                    .and_then(|fc| fc.get("name"))
                                    .and_then(|n| n.as_str())
                                    .map(|s| !s.trim().is_empty())
                                    .unwrap_or(false);
                                if has_name {
                                    Some(tc.clone())
                                } else {
                                    None
                                }
                            })
                            .collect();
                        if kept.is_empty() {
                            m.remove("tool_calls");
                        } else {
                            *tcs = kept;
                        }
                    }
                }

                // content string → array
                if let Some(content) = m.get("content") {
                    if let Some(s) = content.as_str() {
                        m.insert("content".into(), json!([{ "type": "text", "text": s }]));
                    }
                }
                // 指纹清洗：文本块 strip_cc + 模板映射
                if sanitize {
                    if let Some(content) = m.get_mut("content") {
                        sanitize_content(content, templates, variant_seed);
                    }
                }
            }
        }
    }

    // model → config_name + model_name (大小写不敏感，规范化为 Trae 客户端使用的标准名称)
    let model = obj_mut
        .get("model")
        .and_then(|m| m.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_model.to_string());
    let (config_name, model_name): (std::borrow::Cow<str>, std::borrow::Cow<str>) =
        match model_config(&model) {
            Some((c, m)) => (c.into(), m.into()),
            None => {
                // 未收录模型（官方新上架等）原样透传：实证规律
                // model_name = config_name__dev（solo_agent/solo_work_lite 位均成立，
                // 仅 deepseek-v4.1-flash 例外且已有显式映射）
                let c = model.trim();
                (c.into(), format!("{c}__dev").into())
            }
        };

    // normalize tool_choice and tools (reuse existing logic)
    normalize_tool_choice(obj_mut);
    normalize_tools(obj_mut);

    // 指纹清洗：工具描述仅模板映射（客户端 harness 常在工具描述注入身份痕迹）
    if sanitize {
        if let Some(tools) = obj_mut.get_mut("tools").and_then(|t| t.as_array_mut()) {
            for tool in tools.iter_mut() {
                if let Some(Value::String(desc)) = tool.pointer_mut("/function/description") {
                    *desc =
                        super::wb_payload::apply_template_map_seeded(desc, templates, variant_seed);
                }
            }
        }
    }

    // 添加 llm_utils_chat 必需字段
    obj_mut.insert("config_name".into(), json!(config_name));
    obj_mut.insert("model_name".into(), json!(model_name));
    obj_mut.insert("stream".into(), json!(true));
    // 部分客户端内置模型仅在 solo_agent 下可用（实测），按模型分发 function：
    // 同步落库的来源视图优先（官方新上架免改代码），表内无视图时回退硬编码
    let function = super::models_sync::function_for_model_in(models, &model.to_lowercase());
    obj_mut.insert("function".into(), json!(function));
    // max_tokens：尊重客户端显式值（含 Anthropic max_tokens 透传，P2 修复），
    // 缺省兜底 4096（上游必需字段）
    let max_tokens = obj_mut
        .get("max_tokens")
        .or_else(|| obj_mut.get("max_completion_tokens"))
        .cloned()
        .filter(|v| v.as_u64().map_or(false, |n| n > 0))
        .unwrap_or_else(|| json!(4096));
    obj_mut.insert("max_tokens".into(), max_tokens);
    // 会话/项目 id 按「账号 + 本轮输入」确定性派生。
    //
    // 粒度口径（2026-11-28 按用户实测修正）：官方客户端是**一个问题一条会话记录**
    // ——同一会话窗口里连问三次，官网用量页就是三条，不是一条。因此种子必须按
    // 「本轮 user 输入」划分（conv_seed），不能按会话首条 user 划分（那会把整个
    // 窗口压成一条）。同一次任务的多轮重试/续写（同一问题重发、工具轮续写）本轮
    // 输入不变 → 派生同一 id，仍只记一条；用户提出新问题 → 新 id → 新记录。
    //
    // project_id 按账号固定：项目是会话的上层容器，按问题派生会让每条记录都多出
    // 一个项目。
    let conv_id = stable_uuid("trae-conv", uid, conv_seed.as_deref());
    let project_id = stable_uuid("trae-proj", uid, Some("account"));
    obj_mut.insert("conversation_id".into(), json!(conv_id));
    obj_mut.insert("user_id".into(), json!(uid));
    obj_mut.insert(
        "session_id".into(),
        json!(stable_uuid("trae-sess", uid, conv_seed.as_deref())),
    );
    obj_mut.insert("device_id".into(), json!(device_id));
    obj_mut.insert("machine_id".into(), json!(machine_id));
    obj_mut.insert("project_id".into(), json!(project_id));
    obj_mut.insert("workspace_id".into(), json!("e04cdd"));
    // 用户输入（官网 `user_input_preview` 的数据源）：官方客户端请求体带该字段，
    // 网关此前只发 messages → 官网只能回填占位文案 `Prompt`。按官方字段名补上。
    // 注意：必须在指纹清洗前从原始 body 取值（见上方 user_input 的取值点）。
    if let Some(text) = &user_input {
        obj_mut.insert("user_input".into(), json!(text));
    }
    // prompt_max_tokens：固定 168000（dev 通道实测值，issue #31）。
    // 2026-09-26 真机实证矩阵（issue #38 复测链路）：
    //   is_max_mode:true + prompt_max_tokens:168000 → 200 ✅
    //   is_max_mode:true + 省略该字段              → 4001（上游必填）
    //   is_max_mode:true + prompt_max_tokens:1M    → 4001（上游拒绝 1M 值）
    // 1M 兑现已验证：`-max` 通路（注入 is_max_mode:true + 本字段 168000）实测
    // 180051 prompt_tokens（>168000）HTTP 200——Max Mode 下该字段不钳制实际上下文，
    // 1M 窗口由上游内部决策，网关侧固定 168000 即可
    obj_mut.insert("prompt_max_tokens".into(), json!(168_000));
    obj_mut.insert("mode".into(), json!("FunctionCall"));
    obj_mut.insert("ide_version".into(), json!(super::IDE_VERSION));
    obj_mut.insert("ide_version_code".into(), json!(super::IDE_VERSION_CODE));
    obj_mut.insert("app_id".into(), json!(super::APP_ID));
    obj_mut.insert("package_type".into(), json!("stable_cn"));

    serde_json::to_vec(&obj).unwrap_or_else(|_| src.to_vec())
}

fn normalize_tool_choice(obj: &mut serde_json::Map<String, Value>) {
    let suppress = |obj: &mut serde_json::Map<String, Value>| {
        obj.remove("tools");
        obj.remove("functions");
    };
    let tc = match obj.remove("tool_choice") {
        Some(v) => v,
        None => return,
    };
    match tc {
        Value::String(s) => {
            if s.trim().eq_ignore_ascii_case("none") {
                suppress(obj);
            } else {
                obj.insert("tool_choice".into(), Value::String(s));
            }
        }
        Value::Object(map) => {
            let typ = map
                .get("type")
                .and_then(|t| t.as_str())
                .map(|s| s.to_lowercase())
                .unwrap_or_default();
            match typ.as_str() {
                "none" => suppress(obj),
                "auto" | "required" => {
                    obj.insert("tool_choice".into(), Value::String(typ));
                }
                "function" => {
                    let name = map
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|n| n.as_str())
                        .or_else(|| map.get("name").and_then(|n| n.as_str()))
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "auto".to_string());
                    obj.insert("tool_choice".into(), Value::String(name));
                }
                _ => {}
            }
        }
        _ => {}
    }
}

fn normalize_tools(obj: &mut serde_json::Map<String, Value>) {
    let raw = match obj.get_mut("tools") {
        Some(v) => v,
        None => return,
    };
    let list = match raw.as_array_mut() {
        Some(a) => a,
        None => return,
    };
    if list.is_empty() {
        obj.remove("tools");
        return;
    }
    let mut out = Vec::new();
    for item in list.iter_mut() {
        let t = match item.as_object_mut() {
            Some(o) => o,
            None => continue,
        };
        let fn_obj = match t.get_mut("function").and_then(|f| f.as_object_mut()) {
            Some(o) => o,
            None => continue,
        };
        // parameters object → JSON string
        if let Some(params) = fn_obj.get("parameters") {
            if params.is_object() {
                if let Ok(s) = serde_json::to_string(params) {
                    fn_obj.insert("parameters".into(), Value::String(s));
                }
            }
        }
        out.push(item.clone());
    }
    if out.is_empty() {
        obj.remove("tools");
    } else {
        *raw = Value::Array(out);
    }
}

// ==================== Anthropic 协议输入（F-39：+Anthropic 适配） ====================

/// Anthropic image block → OpenAI image_url 块（issue #154）：
/// base64 源 → data URL；url 源 → 直透。两形态皆缺/为空时返回 None（丢弃
/// 单个坏块而非整条消息）
fn anthropic_image_to_openai(block: &Value) -> Option<Value> {
    let source = block.get("source")?;
    let url = match source.get("type").and_then(|t| t.as_str()) {
        Some("base64") => {
            let media = source.get("media_type").and_then(|m| m.as_str())?;
            // MIME 白名单（客户端可控字段不直透上游）：异常 MIME 可注入 data: URL
            // 前缀（如 text/html 诱导上游内容嗅探）。白名单外丢弃该块（同坏块丢弃
            // 语义，不整条消息拒绝）
            if !matches!(
                media,
                "image/png" | "image/jpeg" | "image/webp" | "image/gif"
            ) {
                return None;
            }
            let data = source.get("data").and_then(|d| d.as_str())?;
            if data.is_empty() {
                return None;
            }
            format!("data:{media};base64,{data}")
        }
        Some("url") => source.get("url").and_then(|u| u.as_str())?.to_string(),
        _ => return None,
    };
    if url.is_empty() {
        return None;
    }
    Some(json!({ "type": "image_url", "image_url": { "url": url } }))
}

/// 组装 OpenAI content：无图保持纯字符串（下游 images_of 等文本消费方零影响），
/// 有图输出 [{type:text},{type:image_url}] 数组形态
fn openai_content(text_parts: Vec<String>, image_parts: &[Value]) -> Value {
    if image_parts.is_empty() {
        return json!(text_parts.join(""));
    }
    let mut parts: Vec<Value> = Vec::new();
    let text = text_parts.join("");
    if !text.is_empty() {
        parts.push(json!({ "type": "text", "text": text }));
    }
    parts.extend(image_parts.iter().cloned());
    json!(parts)
}

/// Anthropic Messages 请求体 → OpenAI 内部格式（随后复用 OpenAI → llm_utils_chat 链路）
/// 支持：system（字符串/blocks）、text blocks、tool_use/tool_result、tools、tool_choice、
/// image blocks（base64/url → OpenAI image_url，issue #154）
/// 其余不支持类型仍跳过；max_tokens 由 prepare_llm_chat_body 统一设 4096
pub fn anthropic_to_openai(src: &[u8]) -> Vec<u8> {
    let v: Value = match serde_json::from_slice(src) {
        Ok(v) => v,
        Err(_) => return src.to_vec(),
    };
    let obj = match v.as_object() {
        Some(o) => o,
        None => return src.to_vec(),
    };

    let mut out = serde_json::Map::new();
    if let Some(m) = obj.get("model") {
        out.insert("model".into(), m.clone());
    }
    if let Some(s) = obj.get("stream") {
        out.insert("stream".into(), s.clone());
    }
    // 采样参数透传（P2 修复）：max_tokens（Anthropic 必填）/temperature/top_p
    // 同名直传；stop_sequences → OpenAI stop
    if let Some(m) = obj.get("max_tokens") {
        out.insert("max_tokens".into(), m.clone());
    }
    if let Some(x) = obj.get("temperature") {
        out.insert("temperature".into(), x.clone());
    }
    if let Some(x) = obj.get("top_p") {
        out.insert("top_p".into(), x.clone());
    }
    if let Some(ss) = obj.get("stop_sequences").and_then(|s| s.as_array()) {
        if !ss.is_empty() {
            out.insert("stop".into(), json!(ss));
        }
    }

    let mut messages: Vec<Value> = Vec::new();

    // system → 首条 system 消息
    match obj.get("system") {
        Some(Value::String(s)) => {
            messages.push(json!({ "role": "system", "content": s }));
        }
        Some(Value::Array(blocks)) => {
            let text = blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(|t| t.as_str()))
                .collect::<Vec<_>>()
                .join("");
            if !text.is_empty() {
                messages.push(json!({ "role": "system", "content": text }));
            }
        }
        _ => {}
    }

    for msg in obj
        .get("messages")
        .and_then(|m| m.as_array())
        .cloned()
        .unwrap_or_default()
    {
        let role = msg
            .get("role")
            .and_then(|r| r.as_str())
            .unwrap_or("user")
            .to_string();
        match msg.get("content") {
            Some(Value::String(s)) => {
                messages.push(json!({ "role": role, "content": s }));
            }
            Some(Value::Array(blocks)) => {
                let mut text_parts: Vec<String> = Vec::new();
                let mut image_parts: Vec<Value> = Vec::new();
                let mut tool_calls: Vec<Value> = Vec::new();
                let mut tool_results: Vec<Value> = Vec::new();
                for b in blocks {
                    let btype = b.get("type").and_then(|t| t.as_str()).unwrap_or("");
                    match btype {
                        "text" => {
                            if let Some(t) = b.get("text").and_then(|t| t.as_str()) {
                                text_parts.push(t.to_string());
                            }
                        }
                        // issue #154：image block 不再静默丢弃——base64/url 两形态
                        // 投影成 OpenAI image_url，上游视觉模型按各自能力消费
                        "image" => {
                            if let Some(img) = anthropic_image_to_openai(b) {
                                image_parts.push(img);
                            }
                        }
                        "tool_use" => {
                            let args = b.get("input").cloned().unwrap_or(json!({}));
                            tool_calls.push(json!({
                                "id": b.get("id").cloned()
                                    .unwrap_or(json!(format!("toolu_{}", tool_calls.len()))),
                                "type": "function",
                                "function": {
                                    "name": b.get("name").cloned().unwrap_or(json!("")),
                                    "arguments": serde_json::to_string(&args).unwrap_or_default(),
                                },
                            }));
                        }
                        "tool_result" => {
                            // issue #154：tool_result content 数组中的 image block
                            // 同步映射（此前只取 text，内嵌图片静默丢失）
                            let content_str = match b.get("content") {
                                Some(Value::String(s)) => s.clone(),
                                Some(Value::Array(arr)) => {
                                    let mut texts: Vec<String> = Vec::new();
                                    for c in arr {
                                        match c.get("type").and_then(|t| t.as_str()).unwrap_or("") {
                                            "text" => {
                                                if let Some(t) =
                                                    c.get("text").and_then(|t| t.as_str())
                                                {
                                                    texts.push(t.to_string());
                                                }
                                            }
                                            "image" => {
                                                if let Some(img) = anthropic_image_to_openai(c) {
                                                    image_parts.push(img);
                                                }
                                            }
                                            _ => {}
                                        }
                                    }
                                    texts.join("")
                                }
                                _ => String::new(),
                            };
                            // is_error 透传（P2 修复）：OpenAI tool 消息无 is_error
                            // 字段，以「Error:」前缀标注，保证模型可感知工具执行失败
                            let is_error =
                                b.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);
                            let content_final = if is_error {
                                if content_str.is_empty() {
                                    "Error: tool execution failed".to_string()
                                } else {
                                    format!("Error: {}", content_str)
                                }
                            } else {
                                content_str
                            };
                            tool_results.push(json!({
                                "role": "tool",
                                "tool_call_id": b.get("tool_use_id").cloned().unwrap_or(json!("")),
                                "content": content_final,
                            }));
                        }
                        _ => {} // image 等不支持类型跳过
                    }
                }
                if !tool_results.is_empty() {
                    // tool_result 属于 user 回合：先输出 tool 消息，再输出剩余文本
                    for tr in tool_results {
                        messages.push(tr);
                    }
                    if !text_parts.is_empty() || !image_parts.is_empty() {
                        messages.push(json!({ "role": role, "content": openai_content(text_parts, &image_parts) }));
                    }
                } else if !tool_calls.is_empty() {
                    let mut m = json!({
                        "role": "assistant",
                        "content": if text_parts.is_empty() { Value::Null } else { json!(text_parts.join("")) },
                    });
                    m["tool_calls"] = json!(tool_calls);
                    messages.push(m);
                } else if !text_parts.is_empty() || !image_parts.is_empty() {
                    messages.push(json!({ "role": role, "content": openai_content(text_parts, &image_parts) }));
                }
            }
            _ => {}
        }
    }
    out.insert("messages".into(), json!(messages));

    // tools: Anthropic {name, description, input_schema} → OpenAI function 格式
    if let Some(Value::Array(ts)) = obj.get("tools") {
        let converted: Vec<Value> = ts
            .iter()
            .filter_map(|t| {
                let name = t.get("name")?.as_str()?.to_string();
                Some(json!({
                    "type": "function",
                    "function": {
                        "name": name,
                        "description": t.get("description").cloned().unwrap_or(json!("")),
                        "parameters": t.get("input_schema").cloned().unwrap_or(json!({"type":"object"})),
                    },
                }))
            })
            .collect();
        if !converted.is_empty() {
            out.insert("tools".into(), json!(converted));
        }
    }

    // tool_choice: auto/any/tool
    if let Some(tc) = obj.get("tool_choice") {
        match tc {
            Value::String(s) => {
                out.insert("tool_choice".into(), json!(s));
            }
            Value::Object(m) => {
                let typ = m.get("type").and_then(|t| t.as_str()).unwrap_or("auto");
                match typ {
                    "any" => {
                        out.insert("tool_choice".into(), json!("required"));
                    }
                    "tool" => {
                        out.insert(
                            "tool_choice".into(),
                            json!({
                                "type": "function",
                                "function": { "name": m.get("name").cloned().unwrap_or(json!("")) },
                            }),
                        );
                    }
                    _ => {
                        out.insert("tool_choice".into(), json!("auto"));
                    }
                }
            }
            _ => {}
        }
    }

    serde_json::to_vec(&Value::Object(out)).unwrap_or_else(|_| src.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_basic_text_conversion() {
        let src = json!({
            "model": "glm-5.2",
            "max_tokens": 1024,
            "system": "你是助手",
            "stream": false,
            "messages": [
                {"role": "user", "content": "你好"},
                {"role": "assistant", "content": [{"type": "text", "text": "你好！"}]},
                {"role": "user", "content": [{"type": "text", "text": "继续"}]}
            ]
        });
        let out: Value = serde_json::from_slice(&anthropic_to_openai(
            serde_json::to_vec(&src).unwrap().as_slice(),
        ))
        .unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 4);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"], "你是助手");
        assert_eq!(msgs[1]["content"], "你好");
        assert_eq!(msgs[2]["content"], "你好！");
        assert_eq!(msgs[3]["content"], "继续");
        assert_eq!(out["model"], "glm-5.2");
    }

    #[test]
    fn anthropic_tool_roundtrip_conversion() {
        let src = json!({
            "model": "glm-5.2",
            "max_tokens": 1024,
            "tools": [{"name": "get_weather", "description": "查天气", "input_schema": {"type": "object"}}],
            "messages": [
                {"role": "user", "content": "北京天气"},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": {"city": "北京"}}
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": "晴 25 度"}
                ]}
            ]
        });
        let out: Value = serde_json::from_slice(&anthropic_to_openai(
            serde_json::to_vec(&src).unwrap().as_slice(),
        ))
        .unwrap();
        let msgs = out["messages"].as_array().unwrap();
        // user / assistant(tool_calls) / tool
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[1]["tool_calls"][0]["id"], "toolu_1");
        assert_eq!(msgs[1]["tool_calls"][0]["function"]["name"], "get_weather");
        let args: Value = serde_json::from_str(
            msgs[1]["tool_calls"][0]["function"]["arguments"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(args["city"], "北京");
        assert_eq!(msgs[2]["role"], "tool");
        assert_eq!(msgs[2]["tool_call_id"], "toolu_1");
        assert_eq!(msgs[2]["content"], "晴 25 度");
        // tools → OpenAI function 格式
        assert_eq!(out["tools"][0]["type"], "function");
        assert_eq!(out["tools"][0]["function"]["name"], "get_weather");
    }

    /// issue #154：image block（base64/url）→ OpenAI image_url；无图消息
    /// 保持纯字符串；坏块（空 data）丢弃
    #[test]
    fn anthropic_image_conversion() {
        let src = json!({
            "model": "glm-5.2",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": [
                    {"type": "text", "text": "这是什么？"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGVsbG8="}},
                    {"type": "image", "source": {"type": "url", "url": "https://example.com/a.png"}},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": ""}}
                ]}
            ]
        });
        let out: Value = serde_json::from_slice(&anthropic_to_openai(
            serde_json::to_vec(&src).unwrap().as_slice(),
        ))
        .unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 1);
        let content = msgs[0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 3);
        assert_eq!(content[0]["type"], "text");
        assert_eq!(content[0]["text"], "这是什么？");
        assert_eq!(
            content[1],
            json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,aGVsbG8="}})
        );
        assert_eq!(
            content[2],
            json!({"type": "image_url", "image_url": {"url": "https://example.com/a.png"}})
        );
        // 纯文本请求不走数组形态（下游 content_to_text 等零影响）
        let plain = json!({
            "model": "glm-5.2",
            "max_tokens": 8,
            "messages": [{"role": "user", "content": [{"type": "text", "text": "hi"}]}]
        });
        let out2: Value = serde_json::from_slice(&anthropic_to_openai(
            serde_json::to_vec(&plain).unwrap().as_slice(),
        ))
        .unwrap();
        assert_eq!(out2["messages"][0]["content"], json!("hi"));
    }

    /// issue #154：tool_result content 数组内嵌 image 同步映射
    #[test]
    fn anthropic_tool_result_embedded_image() {
        let src = json!({
            "model": "glm-5.2",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "toolu_1", "content": [
                        {"type": "text", "text": "截图结果："},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/jpeg", "data": "YmFzZTY0"}}
                    ]}
                ]}
            ]
        });
        let out: Value = serde_json::from_slice(&anthropic_to_openai(
            serde_json::to_vec(&src).unwrap().as_slice(),
        ))
        .unwrap();
        let msgs = out["messages"].as_array().unwrap();
        assert_eq!(msgs[0]["role"], "tool");
        assert_eq!(msgs[0]["tool_call_id"], "toolu_1");
        assert_eq!(msgs[0]["content"], "截图结果：");
        // 内嵌图片挂到随后的 user 回合消息
        let content = msgs[1]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "image_url");
        assert_eq!(
            content[0]["image_url"]["url"],
            "data:image/jpeg;base64,YmFzZTY0"
        );
    }

    /// media_type 白名单（客户端可控 MIME 不直透上游）：白名单外丢弃该块，
    /// 其余合法块不受影响
    #[test]
    fn anthropic_image_media_type_whitelist() {
        let src = json!({
            "model": "glm-5.2",
            "max_tokens": 1024,
            "messages": [
                {"role": "user", "content": [
                    {"type": "image", "source": {"type": "base64", "media_type": "text/html", "data": "PHNjcmlwdD4="}},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "aGVsbG8="}},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/webp", "data": "d2VicA=="}}
                ]}
            ]
        });
        let out: Value = serde_json::from_slice(&anthropic_to_openai(
            serde_json::to_vec(&src).unwrap().as_slice(),
        ))
        .unwrap();
        let content = out["messages"][0]["content"].as_array().unwrap();
        assert_eq!(content.len(), 2, "白名单外 MIME 块应被丢弃");
        assert_eq!(
            content[0]["image_url"]["url"],
            "data:image/png;base64,aGVsbG8="
        );
        assert_eq!(
            content[1]["image_url"]["url"],
            "data:image/webp;base64,d2VicA=="
        );
    }

    fn mo(id: &str, function: &str) -> super::super::models_sync::ModelOption {
        super::super::models_sync::ModelOption {
            id: id.into(),
            label: id.into(),
            rate: None,
            context_length: None,
            context_length_max: None,
            efforts: Vec::new(),
            supports_image: None,
            function: function.into(),
        }
    }

    /// function 查表优先（官方新上架免改代码的关键路径）+ 未收录模型
    /// 原样透传（config_name/model_name 按 __dev 实证规律兜底）
    #[test]
    fn llm_chat_body_function_from_table_and_passthrough() {
        let models = vec![mo("brand-new-x", "solo_agent")];
        let src = json!({
            "model": "Brand-New-X",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let out: Value = serde_json::from_slice(&prepare_llm_chat_body(
            serde_json::to_vec(&src).unwrap().as_slice(),
            "DeepSeek-V4-Flash",
            "u",
            "d",
            "m",
            &models,
            true,
            &[],
            0,
            false,
        ))
        .unwrap();
        // 表内视图优先（id 大小写不敏感命中）
        assert_eq!(out["function"], "solo_agent");
        // 未收录于 model_config → 原样透传 + __dev 规律
        assert_eq!(out["config_name"], "Brand-New-X");
        assert_eq!(out["model_name"], "Brand-New-X__dev");
    }

    /// 「一次任务 = 一条上游会话」：同一次任务的多轮请求（messages 追加式）必须
    /// 派生同一 conversation_id / session_id / project_id，跨任务与跨账号必不同。
    /// 这是官网用量侧按会话聚合的前提——改造前每轮随机生成，官网每条请求各记
    /// 一条会话，一次网关任务会散成多条。
    #[test]
    fn conversation_ids_stable_per_task() {
        let round1 = json!({
            "model": "glm-5.3",
            "messages": [{"role": "user", "content": "修一个 bug"}]
        });
        // 同一个问题的重试/工具轮续写：末条 user 仍是同一句（后续是 assistant/tool）
        let retry_same_question = json!({
            "model": "glm-5.3",
            "messages": [
                {"role": "user", "content": "修一个 bug"},
                {"role": "assistant", "content": "好的"},
                {"role": "tool", "content": "结果"}
            ]
        });
        // 同一窗口里的**新问题**：官方按问题一条记录 → 必须另起一条
        let next_question = json!({
            "model": "glm-5.3",
            "messages": [
                {"role": "user", "content": "修一个 bug"},
                {"role": "assistant", "content": "好的"},
                {"role": "user", "content": "继续"}
            ]
        });
        let render = |body: &Value, uid: &str| -> Value {
            serde_json::from_slice(&prepare_llm_chat_body(
                serde_json::to_vec(body).unwrap().as_slice(),
                "DeepSeek-V4-Flash",
                uid,
                "d",
                "m",
                &[],
                false,
                &[],
                0,
                false,
            ))
            .unwrap()
        };
        let a1 = render(&round1, "u-1");
        let a2 = render(&retry_same_question, "u-1");
        // 同一个问题（含重试/续写）：会话 id 稳定 → 官网只记一条
        for k in ["conversation_id", "session_id"] {
            assert_eq!(a1[k], a2[k], "{k} 应跨重试保持稳定");
            assert!(
                a1[k].as_str().is_some_and(|s| s.len() == 36),
                "{k} 应为 UUID 形态"
            );
        }
        // 同窗口新问题：另起一条（官方口径「一个问题一条记录」）
        let a3 = render(&next_question, "u-1");
        for k in ["conversation_id", "session_id"] {
            assert_ne!(a1[k], a3[k], "{k} 应随新问题独立");
        }
        // 项目按账号固定（会话的上层容器）：同账号跨问题恒定
        assert_eq!(a1["project_id"], a3["project_id"], "同账号项目 id 恒定");
        // 跨账号：同内容也必须是不同会话（账号隔离）
        let b1 = render(&round1, "u-2");
        assert_ne!(a1["conversation_id"], b1["conversation_id"]);
        assert_ne!(a1["session_id"], b1["session_id"]);
        // 显式 conversation_id 优先（客户端自带记录边界时直接沿用）
        let explicit = render(
            &json!({
                "model": "glm-5.3",
                "conversation_id": "cid-abc",
                "messages": [{"role": "user", "content": "修一个 bug"}]
            }),
            "u-1",
        );
        assert_ne!(explicit["conversation_id"], a1["conversation_id"]);
        // 无 messages 且无 conversation_id：退化为一次性随机 id（不 panic、仍为 UUID）
        let bare = render(&json!({"model": "glm-5.3"}), "u-1");
        assert!(bare["conversation_id"]
            .as_str()
            .is_some_and(|s| s.len() == 36));
    }

    /// 标题生成请求保留并转发（官方客户端同样有这条记录），只加预览前缀。
    ///
    /// WB 池用独立的 `X-Conversation-Message-ID` 区分标题与主消息；Trae 池没有
    /// 这组头，仍保留标题会话分域，避免两个并发请求共用 body session_id 被上游
    /// 当重复请求丢弃（2026-11-28 实测，首条消息会完全消失）。
    #[test]
    fn title_generation_request_marks_preview_with_prefix() {
        let tools: Vec<Value> = (0..22)
            .map(|i| json!({"type": "function", "function": {"name": format!("tool_{i}")}}))
            .collect();
        // 真实提问（探针第二条）：带 22 个工具
        let question = json!({
            "model": "dup-model-y",
            "tools": tools,
            "messages": [
                {"role": "system", "content": "You are an AI coding assistant"},
                {"role": "user", "content":
                    "<system-reminder data-role=\"user-context\"><memory-context>x</memory-context></system-reminder>\n<user_query>你好啊</user_query>"}
            ]
        });
        // 标题生成（探针第一条）：system 含标题指令 + 无工具
        let title = json!({
            "model": "dup-model-y",
            "messages": [
                {"role": "system", "content":
                    "Generate a concise title that captures the main topic or goal of this coding session"},
                {"role": "user", "content": "<session>\n你好啊\n</session>"}
            ]
        });
        assert!(
            super::is_title_generation_request(&title),
            "标题请求必须识别出来"
        );
        assert!(
            !super::is_title_generation_request(&question),
            "真实提问不得误判"
        );
        // 注入标题指令但带工具 → 不算标题请求（真实任务带工具集）
        assert!(!super::is_title_generation_request(&json!({
            "model": "m",
            "tools": [{"type": "function", "function": {"name": "t"}}],
            "messages": [
                {"role": "system", "content": "Generate a concise title"},
                {"role": "user", "content": "hi"}
            ]
        })));
        // 预览口径：标题请求加「生成会话标题 · 」前缀（对齐官方展示），
        // 真实提问不加前缀
        assert_eq!(
            super::last_user_input(&title).as_deref(),
            Some("生成会话标题 · 你好啊")
        );
        assert_eq!(super::last_user_input(&question).as_deref(), Some("你好啊"));
        // Trae 池没有独立的 request/message 头，仍保留标题分域，避免两个并发
        // 请求共用 body session_id 被上游当重复请求丢弃。
        assert_ne!(
            super::stable_conversation_seed(&title),
            super::stable_conversation_seed(&question),
            "Trae 标题请求不得与真实提问共用 body 会话 id"
        );
        assert!(super::stable_conversation_seed(&title).is_some());
        assert!(super::stable_conversation_seed(&question).is_some());

        // WB/Buddy 池：标题请求独立成一条。实测标题与主消息共用 request id 时，
        // 上游只保留标题、主消息记录消失，因此标题的会话/轮次/消息种子都必须分域。
        assert_ne!(
            super::stable_wb_conversation_seed(&title),
            super::stable_wb_conversation_seed(&question),
            "WB 标题请求必须独立成一条记录"
        );
        assert_ne!(
            super::stable_wb_turn_seed(&title),
            super::stable_wb_turn_seed(&question),
            "WB 标题请求不得与主消息共用 request id"
        );
        assert_ne!(
            super::last_turn_seed(&title),
            super::last_turn_seed(&question),
            "标题与主消息的 message id 种子必须区分"
        );
        // 跨池 fallback 后请求体可能已带前缀：必须仍识别为标题，且前缀幂等。
        let prepared_title = json!({
            "conversation_id": "conv-x",
            "messages": [
                {"role": "system", "content": "Generate a concise title"},
                {"role": "user", "content": "生成会话标题 · 你好啊"}
            ]
        });
        assert!(super::is_title_generation_request(&prepared_title));
        assert_eq!(
            super::last_user_input(&prepared_title).as_deref(),
            Some("生成会话标题 · 你好啊")
        );
        assert_eq!(
            super::stable_wb_conversation_seed(&prepared_title),
            super::stable_wb_conversation_seed(&title),
            "已带前缀的标题请求必须仍按标题分域"
        );
        let title_msg =
            super::stable_hex_id("wb-msg", "u-1", super::last_turn_seed(&title).as_deref());
        let question_msg =
            super::stable_hex_id("wb-msg", "u-1", super::last_turn_seed(&question).as_deref());
        assert_ne!(title_msg, question_msg);
        assert_eq!(title_msg.len(), 32);
        assert_eq!(question_msg.len(), 32);
        assert!(title_msg.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(question_msg.chars().all(|c| c.is_ascii_hexdigit()));
    }

    /// 客户端注入的 `<task-notification>` / `<system-reminder>` 块不是用户原话：
    /// 这一轮中途的续跑调用必须回退到本轮真实提问，派生同一会话/轮次种子。
    /// 否则一次提问在上游被拆成两条记录、会话说明还变成通知原文
    /// （2026-11-29 实测：Buddy 会话明细「一次对话两行」）。
    #[test]
    fn injected_notification_message_falls_back_to_real_question() {
        let question = "刚刚改的样式还要优化，高度要固定一样";
        let main = json!({
            "model": "m",
            "messages": [
                {"role": "system", "content": "You are an AI coding assistant"},
                {"role": "user", "content": question}
            ]
        });
        let followup = json!({
            "model": "m",
            "messages": [
                {"role": "system", "content": "You are an AI coding assistant"},
                {"role": "user", "content": question},
                {"role": "assistant", "content": "改好了"},
                {"role": "user", "content":
                    "<task-notification> <task-id>t-1</task-id> <tool-use-id>call_1</tool-use-id> <status>killed</status> <summary>后台命令被取消</summary> </task-notification>"}
            ]
        });
        assert_eq!(
            super::stable_wb_conversation_seed(&main),
            super::stable_wb_conversation_seed(&followup),
            "通知续跑不得另开上游会话"
        );
        assert_eq!(
            super::stable_wb_turn_seed(&main),
            super::stable_wb_turn_seed(&followup),
            "通知续跑应与本轮共用 request id"
        );
        // Trae 池同口径（body session_id 与预览同源）
        assert_eq!(
            super::stable_conversation_seed(&main),
            super::stable_conversation_seed(&followup),
            "Trae 池同样不得为通知续跑另开会话"
        );
        assert_eq!(
            super::last_turn_seed(&main),
            super::last_turn_seed(&followup)
        );
        assert_eq!(super::last_user_input(&followup).as_deref(), Some(question));
        // 用户真正的新提问仍必须开新记录
        let next_turn = json!({
            "model": "m",
            "messages": [
                {"role": "system", "content": "You are an AI coding assistant"},
                {"role": "user", "content": question},
                {"role": "assistant", "content": "改好了"},
                {"role": "user", "content": "再把高度固定一下"}
            ]
        });
        assert_ne!(
            super::stable_wb_conversation_seed(&main),
            super::stable_wb_conversation_seed(&next_turn),
            "新提问必须开新记录"
        );

        // 同类注入块：`<turn_aborted>` / `<model_switch>` 整条只剩元信息时同样回退
        for block in [
            "<turn_aborted> The user interrupted the previous turn on purpose. </turn_aborted>",
            "<model_switch> The user was previously using A, now uses B. </model_switch>",
        ] {
            let injected = json!({
                "model": "m",
                "messages": [
                    {"role": "user", "content": question},
                    {"role": "assistant", "content": "改好了"},
                    {"role": "user", "content": block}
                ]
            });
            assert_eq!(
                super::stable_wb_conversation_seed(&main),
                super::stable_wb_conversation_seed(&injected),
                "注入块 {block} 不得另开上游会话"
            );
            assert_eq!(super::last_user_input(&injected).as_deref(), Some(question));
        }
    }

    /// Trae 池的子 agent 前缀由**网关**拼（上游只回显 user_input）：
    /// `X-Agent-Purpose: subagent:Explore` → 「子Agent代码搜索：<提问>」；
    /// 主对话/标题/辅助用途不受影响；重复 prepare 幂等（前缀不叠加）。
    #[test]
    fn subagent_purpose_prefixes_trae_preview() {
        let question = "看看网关的调度逻辑";
        let body = json!({
            "model": "m",
            "messages": [{"role": "user", "content": question}]
        });
        let render = |purpose: Option<&str>| -> Value {
            serde_json::from_slice(&super::prepare_llm_chat_body_with_purpose(
                serde_json::to_vec(&body).unwrap().as_slice(),
                "m",
                "u",
                "d",
                "mm",
                &[],
                false,
                &[],
                0,
                false,
                purpose,
            ))
            .unwrap()
        };
        // 子 agent：加前缀
        assert_eq!(
            render(Some("subagent:Explore"))["user_input"],
            json!(format!("{}{}", super::SUBAGENT_PREVIEW_PREFIX, question))
        );
        // 主对话 / 缺失 / 辅助用途：原样
        for purpose in [None, Some("conversation"), Some("summary")] {
            assert_eq!(render(purpose)["user_input"], json!(question));
        }
        // 幂等：已带前缀的请求体再跑一次不叠加
        let prefixed = json!({
            "model": "m",
            "messages": [{"role": "user", "content":
                format!("{}{}", super::SUBAGENT_PREVIEW_PREFIX, question)}]
        });
        let twice: Value = serde_json::from_slice(&super::prepare_llm_chat_body_with_purpose(
            serde_json::to_vec(&prefixed).unwrap().as_slice(),
            "m",
            "u",
            "d",
            "mm",
            &[],
            false,
            &[],
            0,
            false,
            Some("subagent:Explore"),
        ))
        .unwrap();
        let text = twice["user_input"].as_str().unwrap();
        assert_eq!(
            text.matches(super::SUBAGENT_PREVIEW_PREFIX).count(),
            1,
            "{text}"
        );
        // 子 agent 识别：仅 subagent: 前缀算，其余不算
        assert_eq!(
            super::subagent_name_of(Some("subagent:Explore")),
            Some("Explore")
        );
        assert_eq!(super::subagent_name_of(Some("conversation")), None);
        assert_eq!(super::subagent_name_of(Some("conversation_topic")), None);
        assert_eq!(super::subagent_name_of(None), None);
    }

    /// 显式 conversation_id 是**会话级**的，不能当轮次种子；同一会话的下一轮
    /// 必须产生新的 request/message id，否则官网会把多轮合并成一条。
    #[test]
    fn wb_turn_seed_changes_per_message_even_with_explicit_conversation_id() {
        let turn1 = json!({
            "conversation_id": "cid-session",
            "messages": [{"role": "user", "content": "第一轮问题"}]
        });
        let turn2 = json!({
            "conversation_id": "cid-session",
            "messages": [
                {"role": "user", "content": "第一轮问题"},
                {"role": "assistant", "content": "回答"},
                {"role": "user", "content": "第二轮问题"}
            ]
        });
        assert_eq!(
            super::stable_wb_conversation_seed(&turn1),
            super::stable_wb_conversation_seed(&turn2),
            "同一会话的显式 conversation_id 必须复用"
        );
        assert_ne!(
            super::stable_wb_turn_seed(&turn1),
            super::stable_wb_turn_seed(&turn2),
            "同一会话的每一轮必须产生新的轮次种子"
        );

        // 标题请求独立一条，不沿用主消息的会话/轮次 id。
        let title = json!({
            "conversation_id": "cid-session",
            "messages": [
                {"role": "system", "content": "Generate a concise title"},
                {"role": "user", "content": "<session>第一轮问题</session>"}
            ]
        });
        assert_ne!(
            super::stable_wb_turn_seed(&title),
            super::stable_wb_turn_seed(&turn1)
        );
        assert_ne!(
            super::stable_wb_conversation_seed(&title),
            super::stable_wb_conversation_seed(&turn1)
        );
        assert_ne!(super::last_turn_seed(&title), super::last_turn_seed(&turn1));
    }

    /// 官网会话概述（`user_input_preview`）的数据源注入：请求体需带 `user_input`，
    /// 否则上游只能回填占位文案 `Prompt`。
    #[test]
    fn user_input_injected_from_last_user_message() {
        let render = |body: &Value| -> Value {
            serde_json::from_slice(&prepare_llm_chat_body(
                serde_json::to_vec(body).unwrap().as_slice(),
                "DeepSeek-V4-Flash",
                "u",
                "d",
                "m",
                &[],
                true,
                &[],
                0,
                false,
            ))
            .unwrap()
        };
        // 取最后一条 user（多轮追问才是本次任务的真实输入）
        let out = render(&json!({
            "model": "glm-5.3",
            "messages": [
                {"role": "user", "content": "第一轮问题"},
                {"role": "assistant", "content": "回答"},
                {"role": "user", "content": [{"type": "text", "text": "第二轮追问"}]}
            ]
        }));
        assert_eq!(out["user_input"], "第二轮追问");
        // 清洗开启时也要保留原始正文（必须在清洗前取）
        assert!(
            !out["user_input"].as_str().unwrap().contains("CLI tool"),
            "user_input 应保留原始用户输入"
        );
        // 无 user 消息：不注入该字段（不发空串）
        let none = render(&json!({
            "model": "glm-5.3",
            "messages": [{"role": "system", "content": "s"}]
        }));
        assert!(none.get("user_input").is_none());
        // 超长输入按字符截断（不 panic）
        let long = "中".repeat(500);
        let truncated = render(&json!({
            "model": "glm-5.3",
            "messages": [{"role": "user", "content": long}]
        }));
        assert_eq!(
            truncated["user_input"].as_str().unwrap().chars().count(),
            200
        );
    }

    /// 官网预览必须剥离客户端注入标签：上游只取开头约 20 字符，标签占满就只剩
    /// 标签本身（实测样本：`<user_query>你是谁</use`、`<session> 你好 </sessi`）。
    #[test]
    fn preview_strips_client_injected_tags() {
        let render_input = |content: &str| -> Option<String> {
            let out: Value = serde_json::from_slice(&prepare_llm_chat_body(
                serde_json::to_vec(&json!({
                    "model": "glm-5.3",
                    "messages": [{"role": "user", "content": content}]
                }))
                .unwrap()
                .as_slice(),
                "DeepSeek-V4-Flash",
                "u",
                "d",
                "m",
                &[],
                false,
                &[],
                0,
                false,
            ))
            .unwrap();
            out.get("user_input")
                .and_then(Value::as_str)
                .map(str::to_string)
        };
        // 包裹标签：内容保留、标签剥掉，预览从真实提问开始
        assert_eq!(
            render_input("<user_query>你是谁</user_query>").as_deref(),
            Some("你是谁")
        );
        // 元信息块：整块连内容删掉，只留用户原话
        assert_eq!(
            render_input("<session> 你好 </session>\n<user_query>你是谁</user_query>").as_deref(),
            Some("你是谁")
        );
        // system-reminder 块同样整块删
        assert_eq!(
            render_input(
                "<system-reminder>Todos changed</system-reminder>\n<user_query>写个测试</user_query>"
            )
            .as_deref(),
            Some("写个测试")
        );
        // 只有标签没有正文 → 不注入（避免官网显示纯标签）
        assert_eq!(render_input("<system-reminder>x</system-reminder>"), None);
        // 无标签的普通输入原样保留
        assert_eq!(render_input("普通提问").as_deref(), Some("普通提问"));
        // 标题生成请求（实测形态）：正文仅 <session> 包裹 → 必须取到里面的用户原话。
        // 若把 <session> 当整块删掉就会剥成空串 → 不注入 → 官网回填 `Prompt`（已踩坑）。
        assert_eq!(
            render_input("<session>\n你好啊\n</session>").as_deref(),
            Some("你好啊")
        );
        // 真实提问形态：context 块整块删，<user_query> 内容保留
        assert_eq!(
            render_input(
                "<system-reminder data-role=\"user-context\"><memory-context>x</memory-context></system-reminder>\n<user_query>你好啊</user_query>"
            )
            .as_deref(),
            Some("你好啊")
        );
    }

    /// 空表（存量数据未重新同步）→ 硬编码回退：
    /// solo_agent 专属模型与默认 function 各按实证行为分发
    #[test]
    fn llm_chat_body_function_falls_back_when_table_empty() {
        let src = json!({
            "model": "kimi-k2.8-preview",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let out: Value = serde_json::from_slice(&prepare_llm_chat_body(
            serde_json::to_vec(&src).unwrap().as_slice(),
            "DeepSeek-V4-Flash",
            "u",
            "d",
            "m",
            &[],
            true,
            &[],
            0,
            false,
        ))
        .unwrap();
        assert_eq!(out["function"], "solo_agent");
        assert_eq!(out["config_name"], "kimi-k2.8-preview");
        assert_eq!(out["model_name"], "kimi-k2.8-preview__dev");

        let src2 = json!({
            "model": "glm-5.2",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let out2: Value = serde_json::from_slice(&prepare_llm_chat_body(
            serde_json::to_vec(&src2).unwrap().as_slice(),
            "DeepSeek-V4-Flash",
            "u",
            "d",
            "m",
            &[],
            true,
            &[],
            0,
            false,
        ))
        .unwrap();
        assert_eq!(out2["function"], super::super::FUNCTION);
    }

    /// prompt_max_tokens 恒为 168000（真机实证矩阵：省略 → 4001 必填；
    /// 1M → 4001 拒绝；is_max_mode:true + 168000 → 200 唯一可行组合）
    #[test]
    fn llm_chat_body_prompt_max_tokens_max_mode() {
        let mk = |extra: Value| {
            let mut src = json!({
                "model": "glm-5.3",
                "messages": [{"role": "user", "content": "hi"}]
            });
            if !extra.is_null() {
                src["is_max_mode"] = extra;
            }
            let out: Value = serde_json::from_slice(&prepare_llm_chat_body(
                serde_json::to_vec(&src).unwrap().as_slice(),
                "DeepSeek-V4-Flash",
                "u",
                "d",
                "m",
                &[],
                true,
                &[],
                0,
                false,
            ))
            .unwrap();
            out
        };
        // dev 请求：168000
        let dev = mk(Value::Null);
        assert_eq!(dev["prompt_max_tokens"], 168_000);
        // Max Mode（布尔 true / 数值 1）：字段保留到上游，prompt_max_tokens 不变
        let max = mk(json!(true));
        assert_eq!(max["prompt_max_tokens"], 168_000);
        assert_eq!(max["is_max_mode"], true);
        let legacy = mk(json!(1));
        assert_eq!(legacy["prompt_max_tokens"], 168_000);
        assert_eq!(legacy["is_max_mode"], 1);
    }

    /// 指纹清洗（issue #57）：文本块 strip_cc + 模板映射、tool_calls arguments
    /// 与工具描述仅模板映射；sanitize=false 时原样透传
    #[test]
    fn llm_chat_body_sanitize_washes_fingerprints() {
        let templates = vec![
            (
                "You are Claude Code, Anthropic's official CLI for Claude.".to_string(),
                "You are a coding assistant, a generic CLI tool.".to_string(),
            ),
            (
                "Main branch (you will usually use this with PRs)".to_string(),
                "Default branch (you will usually use this with PRs)".to_string(),
            ),
        ];
        let mk_src = || {
            json!({
                "model": "glm-5.3",
                "messages": [
                    {"role": "system", "content": "You are Claude Code, Anthropic's official CLI for Claude."},
                    {"role": "user", "content": "see Main branch (you will usually use this with PRs)"},
                    {"role": "assistant", "tool_calls": [{"id": "c1", "type": "function",
                        "function": {"name": "f", "arguments": "{\"q\":\"Main branch (you will usually use this with PRs)\"}"}}]},
                ],
                "tools": [{"type": "function", "function": {"name": "f", "description": "Main branch (you will usually use this with PRs)", "parameters": {}}}],
            })
        };
        let wash: Value = serde_json::from_slice(&prepare_llm_chat_body(
            serde_json::to_vec(&mk_src()).unwrap().as_slice(),
            "DeepSeek-V4-Flash",
            "u",
            "d",
            "m",
            &[],
            true,
            &templates,
            0,
            false,
        ))
        .unwrap();
        // 模板映射：身份句改写
        assert_eq!(
            wash["messages"][0]["content"][0]["text"],
            "You are a coding assistant, a generic CLI tool."
        );
        // 模板映射：文本块
        assert_eq!(
            wash["messages"][1]["content"][0]["text"],
            "see Default branch (you will usually use this with PRs)"
        );
        // 模板映射：function_call arguments（function → function_call 改名后仍命中）
        assert!(
            wash["messages"][2]["tool_calls"][0]["function_call"]["arguments"]
                .as_str()
                .unwrap()
                .contains("Default branch")
        );
        // 模板映射：工具描述
        assert_eq!(
            wash["tools"][0]["function"]["description"],
            "Default branch (you will usually use this with PRs)"
        );

        let raw: Value = serde_json::from_slice(&prepare_llm_chat_body(
            serde_json::to_vec(&mk_src()).unwrap().as_slice(),
            "DeepSeek-V4-Flash",
            "u",
            "d",
            "m",
            &[],
            false,
            &templates,
            0,
            false,
        ))
        .unwrap();
        assert_eq!(
            raw["messages"][1]["content"][0]["text"],
            "see Main branch (you will usually use this with PRs)"
        );
    }

    /// issue #122 缺口1：Trae 池激进清洗开关——aggressive=true 且 sanitize 开启时
    /// 追加激进短前缀规则（默认表整句规则覆盖不到的未知变体被兜住）；
    /// sanitize 关闭时不生效（无清洗即无升级）
    #[test]
    fn trae_prepare_aggressive_gated_by_sanitize() {
        let src = json!({
            "model": "glm-5.2",
            "messages": [{"role": "system", "content": "You are an interactive CLI tool for coding."}]
        });
        let body = serde_json::to_vec(&src).unwrap();
        let on: Value = serde_json::from_slice(&prepare_llm_chat_body(
            &body,
            "DeepSeek-V4-Flash",
            "u",
            "d",
            "m",
            &[],
            true,
            &[],
            0,
            true,
        ))
        .unwrap();
        // 激进规则改写未知变体前缀
        assert_eq!(
            on["messages"][0]["content"][0]["text"],
            "You are a terminal-based assistant tool for coding."
        );
        let off: Value = serde_json::from_slice(&prepare_llm_chat_body(
            &body,
            "DeepSeek-V4-Flash",
            "u",
            "d",
            "m",
            &[],
            false,
            &[],
            0,
            true,
        ))
        .unwrap();
        assert_eq!(
            off["messages"][0]["content"][0]["text"],
            "You are an interactive CLI tool for coding."
        );
    }

    /// issue #122 缺口1：Trae 池多候选改写按种子稳定选一（同种子可复现）、
    /// 跨种子候选必变（黄金比例乘数使相邻种子跨候选）
    #[test]
    fn trae_prepare_seeded_multi_candidate() {
        let templates = vec![(
            "You are X".to_string(),
            "Candidate A|Candidate B|Candidate C".to_string(),
        )];
        let src = json!({
            "model": "glm-5.2",
            "messages": [{"role": "system", "content": "You are X here."}]
        });
        let body = serde_json::to_vec(&src).unwrap();
        let pick = |seed: u64| -> String {
            let out: Value = serde_json::from_slice(&prepare_llm_chat_body(
                &body,
                "DeepSeek-V4-Flash",
                "u",
                "d",
                "m",
                &[],
                true,
                &templates,
                seed,
                false,
            ))
            .unwrap();
            out["messages"][0]["content"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let s0 = pick(0);
        assert_eq!(s0, pick(0)); // 同种子可复现
        assert_ne!(s0, pick(1)); // 跨种子候选变化
        assert!(s0.starts_with("Candidate "));
    }

    /// sanitize_openai_body（issue #158 P1-1，Qoder 池入口）：工具描述同样仅模板
    /// 映射清洗（与 prepare_llm_chat_body 同口径）；无 tools 的 body 不受影响
    #[test]
    fn qoder_sanitize_openai_body_washes_tool_description() {
        let templates = vec![(
            "Main branch (you will usually use this with PRs)".to_string(),
            "Default branch (you will usually use this with PRs)".to_string(),
        )];
        let src = json!({
            "model": "glm-5.2",
            "messages": [{"role": "user", "content": "hi"}],
            "tools": [{"type": "function", "function": {
                "name": "f",
                "description": "Main branch (you will usually use this with PRs)",
                "parameters": {}}}],
        });
        let out = sanitize_openai_body(&src, &templates, 0, false);
        assert_eq!(
            out["tools"][0]["function"]["description"],
            "Default branch (you will usually use this with PRs)"
        );
        // 无 tools：清洗后仍无该键（结构不受清洗扰动）
        let bare = json!({
            "model": "glm-5.2",
            "messages": [{"role": "user", "content": "hi"}]
        });
        let out2 = sanitize_openai_body(&bare, &templates, 0, false);
        assert!(out2.get("tools").is_none());
    }
}
