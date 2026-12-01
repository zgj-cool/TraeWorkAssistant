//! 上游积分字段的归一化与下发。
//!
//! CodeBuddy IDE 每轮对话下方的「积分消耗」只读响应 usage 中的**单数** `credit`
//! （harness `firstNonNegativeNumber(raw, ["credit"])`）；「缓存命中率」则读
//! 命中 /（命中 + 写入 + 未命中）三项。
//!
//! ## 各池数据源（2026-11-30 实测确认，勿再搞错）
//!
//! | 池 | 上游 usage 计费字段 | 网关行为 |
//! | --- | --- | --- |
//! | Qoder | 复数 `credits` + `original_credits`（单数 `credit` 是旧字段，恒 0） | 归一为单数 `credit` 下发 |
//! | Buddy | 单数 `credit`（WB `/v2/chat/completions` 原始 usage 自带，实测与官网一致） | 原样透传 |
//! | Trae | **上游 usage 无任何计费字段** | 每轮结束查询 `get_session_usage` 取真实积分后注入 `credit` |
//!
//! ## Trae 的积分来源（2026-11-30 逆向官方客户端确认）
//!
//! 官方 CN 客户端「消耗 X 积分」不读对话 SSE，而是在每轮结束后轮询
//! `POST {agent.domain}/api/v1/commercial/get_session_usage`
//! （`agent.domain` = `https://trae-api-cn.mchost.guru`，body `{"session_id":"<本轮消息 id>"}`），
//! 解析 `data.user_usage_group_by_session ?? data` 的 `credits_float` 后才显示；
//! 首查在首个 token 后约 2s，之后约每 10s 一次，说明账单是**异步出账**。
//!
//! 网关在 SOLO 流结束 / 聚合结束后，用上游请求体里已发送的同一个 `session_id`
//! 查询该接口（[`fetch_trae_session_credit`]），查到真实值才写 `credit`；
//! 查不到就不下发——**不估算、也不填 0**（2026-11-30 起彻底移除估算：
//! 上游 `token_usage` 的 `cached_tokens` 自 2026-10-28 恒 0，按「倍率 × token」
//! 估算与账单相差 3~4 倍）。
//!
//! ## 只在轮末取一次总消耗（一轮多次请求的关键）
//!
//! `get_session_usage` 返回的是**一轮（一个 user message）的累计积分**，不是单次
//! 模型调用的增量：一轮内的工具续写复用同一 `session_id`，累计值单调递增
//!（0.09 → 0.15 → 0.20）。CodeBuddy harness 对该字段是**覆盖语义**
//!（`TurnBilling.recordStep` 用新值替换上一步值），最终 totals 等于最后一次收到的值。
//!
//! 因此网关**只在轮末那一次请求**查询并下发该累计值（即官网该轮总消耗）：
//! 中间的工具调用请求不查询、不下发；判定条件是本次响应未产生 `tool_calls`
//!（带工具调用 = 客户端还会继续发下一轮模型请求，不是轮末）。
//! 请求日志**不记录** Trae 积分（多请求轮次无法按行统计）。
//!
//! 缓存字段的写入侧（`prompt_cache_write_tokens` / `cache_creation_input_tokens`）
//! 仍由 `sse::normalize_openai_usage` 原样透传，不属于本模块职责。

use serde_json::{json, Value};

/// 官方客户端每轮积分查询端点（与 `llm_utils_chat` 同域）。
pub const TRAE_SESSION_USAGE_PATH: &str = "/api/v1/commercial/get_session_usage";

/// 把上游真实计费字段并入出口 usage，并把键名归一化为客户端可读的 `credit`。
///
/// 为什么需要（Qoder 显示 0 的根因）：IDE harness 只读单数 `rawUsage.credit`，
/// 而 Qoder 上游下发的是**复数** `credits`——原样透传客户端读不到，于是
/// 「积分消耗」恒为 0。上游单数 `credit` 是旧字段（qoder2api-hub issue #22：
/// 读它恒为 0），复数才是真值；两值同现取较大者。
///
/// 返回归一后的真实积分；无真实值返回 `None`（调用方不应补值——Trae 池即
/// 无真实值，按「不下发」处理，避免客户端显示 0）。
pub fn merge_real_billing(usage: &mut Value, src: &Value) -> Option<f64> {
    let Some(obj) = usage.as_object_mut() else {
        return None;
    };
    for k in ["credit", "credits", "original_credits"] {
        if let Some(v) = src.get(k).filter(|x| x.as_f64().map_or(false, |n| n > 0.0)) {
            obj.insert(k.to_string(), v.clone());
        }
    }
    let pick = ["credits", "credit"]
        .iter()
        .filter_map(|k| obj.get(*k).and_then(Value::as_f64))
        .filter(|v| *v > 0.0)
        .fold(None::<f64>, |acc, v| Some(acc.map_or(v, |a: f64| a.max(v))));
    if let Some(c) = pick {
        obj.insert("credit".to_string(), json!(c));
    }
    pick
}

/// 从上游 usage 提取 (实扣, 原价) 双口径，供日志与用量记账。
///
/// 与 [`merge_real_billing`] 同键集：复数 `credits` 优先（Qoder 真值），
/// 单数 `credit` 兜底（Buddy 形态）；`original_credits` 为峰谷折扣前原价。
/// 仅认正值，缺失返回 None（不伪造）。
pub fn extract_billing(usage: Option<&Value>) -> (Option<f64>, Option<f64>) {
    let Some(u) = usage else {
        return (None, None);
    };
    let num = |k: &str| {
        u.get(k)
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0)
    };
    let credits = num("credits").or_else(|| num("credit"));
    let original = num("original_credits").or_else(|| num("original_credit"));
    (credits, original)
}

/// 从已构造好的 Trae 上游请求体里取本轮 `session_id`。
///
/// 网关在 `prepare_llm_chat_body` 中按「账号 + 本轮问题」派生并写入该字段，
/// 上游用量记录也以它为分组键；结算查询必须用同一个值。
pub fn session_id_from_body(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body).ok().and_then(|v| {
        v.get("session_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

/// 解析 `get_session_usage` 响应：官方客户端读
/// `data.user_usage_group_by_session ?? data` 的 `credits_float`。
///
/// `code` 存在且非 0 = 业务拒绝（鉴权/参数），调用方不应重试；
/// 返回 `Some(0.0)`/None 无法区分「未出账」与「免费」，故统一按 None 处理。
pub fn parse_session_credit(resp: &Value) -> Option<f64> {
    if resp.get("code").is_some() && !is_code_zero(resp.get("code").unwrap()) {
        return None;
    }
    let data = resp.get("data").unwrap_or(resp);
    let row = data.get("user_usage_group_by_session").unwrap_or(data);
    let row = match row {
        Value::Array(rows) => rows.first()?,
        other => other,
    };
    row.get("credits_float")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
}

/// `code` 兼容数字与字符串两种形态；缺失视为成功（部分网关只在失败时带 code）
fn is_code_zero(code: &Value) -> bool {
    match code {
        Value::Number(n) => n.as_i64() == Some(0) || n.as_f64() == Some(0.0),
        Value::String(s) => s.trim() == "0",
        _ => false,
    }
}

/// 业务拒绝 = 明确带非 0 `code`（鉴权/参数），重试无意义
fn is_business_reject(resp: &Value) -> bool {
    resp.get("code").is_some() && !is_code_zero(resp.get("code").unwrap())
}

/// 结算查询专用 agent：800ms 硬超时 + 全局连接池（同 host 复用 TLS 连接）。
fn settle_agent() -> &'static ureq::Agent {
    static AGENT: std::sync::OnceLock<ureq::Agent> = std::sync::OnceLock::new();
    AGENT.get_or_init(|| {
        ureq::AgentBuilder::new()
            .timeout(std::time::Duration::from_millis(800))
            .build()
    })
}

/// 每轮结束后查询 Trae 真实积分（官方客户端同款接口）。
///
/// 出账是异步的：官方客户端首查在首个 token 后约 2s，之后每 10s 轮询。
/// 网关在流结束时只做**很短**的几次尝试（单次请求 800ms 硬超时，
/// 间隔 600ms / 1200ms，覆盖官方「首 token 后 2s」的出账窗口），
/// 拿到就注入出口 `credit`，拿不到就保持「不下发」（不估算、不填 0）。
/// 该函数只做网络 IO，任何失败都折叠为 None，永不打断响应。
pub fn fetch_trae_session_credit(jwt: &str, session_id: &str) -> Option<f64> {
    if jwt.trim().is_empty() || session_id.trim().is_empty() {
        return None;
    }
    let raw_jwt = jwt.trim().trim_start_matches("Cloud-IDE-JWT ");
    let auth = format!("Cloud-IDE-JWT {}", raw_jwt);
    let url = format!(
        "{}{}",
        crate::api_server::AGENT_HOST,
        TRAE_SESSION_USAGE_PATH
    );
    let agent = settle_agent();
    for attempt in 0..3u32 {
        if attempt > 0 {
            let delay_ms = if attempt == 1 { 600 } else { 1200 };
            std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        }
        let resp = agent
            .post(&url)
            .set("accept", "application/json, text/plain, */*")
            .set("authorization", &auth)
            .set("x-ide-token", raw_jwt)
            .set("x-app-id", crate::api_server::APP_ID)
            .set("x-ide-version", crate::api_server::IDE_VERSION)
            .set("content-type", "application/json")
            .set("user-agent", "VSCode 1.107.1 (TRAE SOLO CN)")
            .set("package-type", "stable_cn")
            .send_json(json!({ "session_id": session_id }));
        let body: Value = match resp {
            Ok(r) => match r.into_json() {
                Ok(v) => v,
                Err(_) => continue,
            },
            // HTTP 层失败（网关短暂 5xx/429）：账单可能稍后出，重试
            Err(ureq::Error::Status(_, _)) => continue,
            // 传输层失败（DNS/连接/超时）：网络不可达，重试只会拖长尾延迟
            Err(_) => return None,
        };
        if let Some(c) = parse_session_credit(&body) {
            return Some(c);
        }
        // 业务拒绝（code != 0）：鉴权/参数问题，重试无意义
        if is_business_reject(&body) {
            return None;
        }
        // 未出账（code=0 但 credits_float 缺失/为 0）：继续下一次
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 键名归一化（Qoder 显示 0 的根因）：复数 credits → 单数 credit
    #[test]
    fn merge_normalizes_plural_key() {
        let mut out = json!({});
        let src = json!({"credits": 12.5, "original_credits": 25.0});
        assert_eq!(merge_real_billing(&mut out, &src), Some(12.5));
        assert_eq!(out["credit"], json!(12.5), "必须补写单数 credit 键");
        assert_eq!(out["credits"], json!(12.5));
        assert_eq!(out["original_credits"], json!(25.0));
    }

    /// 上游单数 credit 恒 0（旧字段）时以复数为准
    #[test]
    fn plural_wins_over_zero_singular() {
        let mut out = json!({});
        assert_eq!(
            merge_real_billing(&mut out, &json!({"credits": 7.0, "credit": 0})),
            Some(7.0)
        );
    }

    /// Buddy 形态：上游只给单数 credit → 原样下发
    #[test]
    fn singular_buddy_value_passes_through() {
        let mut out = json!({});
        let src = json!({"credit": 0.0009013568248638934, "prompt_tokens": 19});
        assert_eq!(
            merge_real_billing(&mut out, &src),
            Some(0.0009013568248638934)
        );
        assert_eq!(out["credit"], json!(0.0009013568248638934));
    }

    /// Trae 形态：无任何计费字段 → 返回 None，且不写任何键（客户端显示空，不是 0）
    #[test]
    fn trae_without_billing_writes_nothing() {
        let mut out = json!({"prompt_tokens": 19, "completion_tokens": 8});
        let before = out.clone();
        assert_eq!(
            merge_real_billing(&mut out, &json!({"prompt_tokens": 19})),
            None
        );
        assert_eq!(out, before, "不得写入任何积分键（尤其不能写 0）");
    }

    /// 负值视为未下发（不把错误值透给客户端）
    #[test]
    fn negative_values_ignored() {
        let mut out = json!({});
        assert_eq!(
            merge_real_billing(&mut out, &json!({"credits": -3.0})),
            None
        );
        assert!(out.get("credit").is_none());
    }

    /// get_session_usage 扁平形态：data.credits_float
    #[test]
    fn session_credit_flat_data() {
        let v = json!({"code": 0, "data": {"credits_float": 0.09}});
        assert_eq!(parse_session_credit(&v), Some(0.09));
    }

    /// get_session_usage 嵌套形态：data.user_usage_group_by_session
    #[test]
    fn session_credit_nested_object() {
        let v = json!({
            "code": 0,
            "data": {"user_usage_group_by_session": {"credits_float": 0.55}}
        });
        assert_eq!(parse_session_credit(&v), Some(0.55));
    }

    /// 数组形态取首条
    #[test]
    fn session_credit_array_first_row() {
        let v = json!({
            "data": {"user_usage_group_by_session": [{"credits_float": 0.2}]}
        });
        assert_eq!(parse_session_credit(&v), Some(0.2));
    }

    /// 未出账 / 免费 / 负值 → None（网关不下发，不填 0）
    #[test]
    fn session_credit_missing_or_zero_is_none() {
        assert_eq!(parse_session_credit(&json!({"code": 0, "data": {}})), None);
        assert_eq!(
            parse_session_credit(&json!({"data": {"credits_float": 0}})),
            None
        );
        assert_eq!(
            parse_session_credit(&json!({"data": {"credits_float": -1.0}})),
            None
        );
    }

    /// 业务拒绝（code != 0）→ None，调用方不再重试
    #[test]
    fn session_credit_business_error_is_none() {
        let v = json!({"code": 4001, "data": {"credits_float": 0.09}});
        assert_eq!(parse_session_credit(&v), None);
        assert!(is_business_reject(&v));
    }

    /// code 兼容字符串形态："0" 视为成功，非 "0" 视为业务拒绝
    #[test]
    fn session_credit_string_code() {
        let ok = json!({"code": "0", "data": {"credits_float": 0.3}});
        assert_eq!(parse_session_credit(&ok), Some(0.3));
        assert!(!is_business_reject(&ok));
        let bad = json!({"code": "4001", "data": {"credits_float": 0.3}});
        assert_eq!(parse_session_credit(&bad), None);
        assert!(is_business_reject(&bad));
    }

    /// 从上游请求体提取 session_id
    #[test]
    fn session_id_from_body_extracts_value() {
        let body = br#"{"session_id":"3f2a0c1e-aaaa-bbbb-cccc-1234567890ab","model_name":"x"}"#;
        assert_eq!(
            session_id_from_body(body).as_deref(),
            Some("3f2a0c1e-aaaa-bbbb-cccc-1234567890ab")
        );
        assert_eq!(session_id_from_body(br#"{"session_id":"  "}"#), None);
        assert_eq!(session_id_from_body(b"not json"), None);
    }
}
