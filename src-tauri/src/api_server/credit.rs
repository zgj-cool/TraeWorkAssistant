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
//! | Trae | **无任何计费字段** | **不下发 `credit`**（不估算、也不填 0） |
//!
//! ## 为什么 Trae 不做估算
//! Trae 上游 `token_usage` 只有 prompt/completion/total（2026-10-28 起
//! `cached_tokens` 恒 0），拿不到真实计费口径。此前按「目录倍率 × token」估算，
//! 与官方账单实测相差 3~4 倍（会话上下文缓存命中率 91~95%，而估算无从得知），
//! 误差过大反而误导，故 2026-11-30 起**彻底移除估算**：有真实值就透传，
//! 没有就不下发该字段（客户端显示为空，不显示 0）。
//!
//! 缓存字段的写入侧（`prompt_cache_write_tokens` / `cache_creation_input_tokens`）
//! 仍由 `sse::normalize_openai_usage` 原样透传，不属于本模块职责。

use serde_json::{json, Value};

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
}
