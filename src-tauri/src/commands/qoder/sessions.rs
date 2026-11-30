//! Qoder 会话明细（issue #82 问题5）：官网无会话消耗明细，查询网关本地流水表
//! `qoder_sessions`（由 `record_usage_qoder` 按请求级写入）。
//!
//! 契约与 Trae `usage_sessions_query` / Buddy `workbuddy_sessions_query` 完全对齐
//! （复用 `UsageSessionView` / `UsageSessionsResult`），前端 SessionsTab 三平台共用：
//! 纯本地零网络、区间按 YYYY-MM-DD 字典序比较、model/user_id 可选过滤、
//! ts 倒序分页、models 清单不受 model 过滤影响。
//!
//! 展示口径：**逐请求一行**——网关每转发一次上游请求即一行，credits/pt/ct 为该请求
//! 的实测值（行和恒等于区间积分合计）。不再按会话（session_id / preview）两遍归并，
//! 也不再提供「展开各轮」：Qoder 侧一条转发即一次上游调用，归并只会把不同轮次的
//! 模型/时间压成一行、丢掉逐次扣费的可读性，且与官网采集源的逐请求粒度不一致。
//! 上游无 mode 语义（mode 恒空）；无官网明细，故 cost_money/缓存 token 恒为空或 0。

use std::collections::{BTreeSet, HashMap};

use tauri::State;

use crate::commands::usage_history::{UsageSessionView, UsageSessionsResult};
use crate::state::AppState;

/// 会话明细查询（纯本地流水逐请求行；区间 [start, end] 按本地日字符串比较）。
#[tauri::command(async)]
pub fn qoder_sessions_query(
    state: State<'_, AppState>,
    start: String,
    end: String,
    model: Option<String>,
    user_id: Option<String>,
    page: Option<u32>,
    page_size: Option<u32>,
) -> Result<UsageSessionsResult, String> {
    let page = page.unwrap_or(1).max(1);
    let page_size = page_size.unwrap_or(50).clamp(1, 200);
    // 审查修复（中等项）：start/end trim 后空串不校验会退化 `date >= ''` 命中全表
    let start = start.trim().to_string();
    let end = end.trim().to_string();
    if start.is_empty() || end.is_empty() {
        return Err("start/end 日期区间不能为空".into());
    }
    let model_filter = model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let uid_filter = user_id.as_deref().map(str::trim).filter(|u| !u.is_empty());

    // 官网采集源优先（Webview 同源 fetch 行级明细，逐请求）；从未采集过 → 回退网关流水。
    // Some（含空）表示官网源可用，不拿网关流水冒充同一口径。
    if let Some(r) = super::web_collect::web_sessions_query(
        &state,
        &start,
        &end,
        model_filter,
        uid_filter,
        page,
        page_size,
    ) {
        return Ok(r);
    }

    // 账号展示名以账号池为准（uid → nickname）；拷入闭包所有权（with_conn 要求 'static 闭包）
    let name_of: HashMap<String, String> = load_account_names(&state);

    let raw = crate::store::db(&state.data_dir).with_conn(move |c| {
        let mut stmt = c.prepare(
            "SELECT request_id, session_id, uid, date, ts, model, credits, pt, ct, preview, record_id
             FROM qoder_sessions WHERE date >= ?1 AND date <= ?2",
        )?;
        let mut it = stmt.query_map([start.as_str(), end.as_str()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, f64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, String>(10)?,
            ))
        })?;
        // 逐请求行（不做会话归并）；request_id 仅作排序 tie-breaker
        let mut rows: Vec<(String, UsageSessionView)> = Vec::new();
        let mut models: BTreeSet<String> = BTreeSet::new();
        for row in it.by_ref() {
            let (request_id, session_id, uid, date, ts, model, credits, pt, ct, preview, record_id) =
                row?;
            // uid 过滤先行（G1）：models 清单不收录被 uid 过滤掉的账号用过的模型——
            // 否则 A 账号可见 B 账号用过的模型名（对齐 Trae 侧口径：uid 过滤 →
            // 收录 → model 过滤）
            if uid_filter.is_some_and(|f| uid != f) {
                continue;
            }
            // models 清单收录不受 model 过滤影响（筛选下拉用）
            models.insert(model.clone());
            if model_filter.is_some_and(|m| model != m) {
                continue;
            }
            rows.push((
                request_id,
                UsageSessionView {
                    account_name: name_of.get(&uid).cloned().unwrap_or_default(),
                    user_id: uid,
                    session_id,
                    ts,
                    date,
                    model,
                    mode: String::new(),
                    credits,
                    cost_money: 0.0,
                    input_tokens: pt.max(0) as u64,
                    output_tokens: ct.max(0) as u64,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    preview,
                    record_id,
                    ..Default::default()
                },
            ));
        }
        Ok((rows, models))
    })?;

    let (mut rows, models) = raw;
    // 新请求在前；请求 id 唯一，作 tie-breaker 保证翻页次序稳定（同会话行相邻）
    rows.sort_by(|a, b| {
        b.1.ts
            .cmp(&a.1.ts)
            .then_with(|| b.1.session_id.cmp(&a.1.session_id))
            .then_with(|| b.0.cmp(&a.0))
    });
    let total = rows.len() as u64;
    let credits_total = rows.iter().map(|r| r.1.credits).sum();
    // 页码夹取 + u64 中间量：越界页回夹到最后一页（原实现越界返回空页，前端
    // 翻页期间数据减少会出现「空白页卡死」）；乘法走 u64 饱和防溢出
    let total_pages = total.div_ceil(page_size as u64).max(1) as u32;
    let page = page.min(total_pages);
    let begin = ((page as u64 - 1).saturating_mul(page_size as u64)) as usize;
    let rows: Vec<UsageSessionView> = rows
        .into_iter()
        .skip(begin)
        .take(page_size as usize)
        .map(|(_, v)| v)
        .collect();

    Ok(UsageSessionsResult {
        // 本地流水为权威态（网关记账即时落库），取当前时刻
        fetched_at: chrono::Local::now().timestamp(),
        total,
        credits_total,
        page,
        page_size,
        rows,
        models: models.into_iter().collect(),
    })
}

/// 账号展示名映射（uid → nickname）：双键匹配（id + uid）——流水 uid 列记录的是
/// 取号账号标识，不同写入路径分别落账号 id（qd- 前缀）与 uid（数字），
/// 仅按单键索引会查不到 → 归属名恒空
fn load_account_names(state: &AppState) -> HashMap<String, String> {
    super::common::load_pool(state)
        .into_iter()
        .filter(|a| !a.uid.is_empty())
        .flat_map(|a| {
            let mut kv = vec![(a.uid.clone(), a.nickname.clone())];
            if !a.id.is_empty() && a.id != a.uid {
                kv.push((a.id.clone(), a.nickname.clone()));
            }
            kv
        })
        .collect()
}
