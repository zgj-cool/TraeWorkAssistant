//! Custom 池会话明细（issue #149 P2）：查询网关本地流水表 `custom_sessions`
//! （由 `record_usage_custom` 按请求级写入）。
//!
//! 会话归并核心（`aggregate_session_rows` 两遍归并）原在 Qoder 侧，Qoder 的会话明细
//! 已改为逐请求一行（行聚合对 Qoder 无实际意义）后迁入本模块——只有 custom 池仍按
//! 「会话行 + 展开看各轮请求阶段」展示。契约类型复用 `UsageSessionView` /
//! `UsageSessionsResult`。custom 侧差异：
//! - 无积分语义（credits 恒 0，前端 custom 视图不渲染积分列）；
//! - 流水 uid 落真实 key_id（区别于 custom 用量桶固定 "custom"），账号展示名
//!   直接取流水 key_name 列（自研 Key 无独立账号池）；
//! - session_id = conversation_key（前 2 条消息指纹）落库即稳定，无历史随机
//!   sid 行 → 明细展开仅按 session_id 精确匹配（sid 空串防御回退 preview）；
//! - 明细行 mode 位展示请求阶段中文标签（主对话/工具轮），失败行追加「·失败」。

use std::collections::{BTreeSet, HashMap};

use tauri::State;

use crate::commands::usage_history::{UsageSessionView, UsageSessionsResult};
use crate::state::AppState;

/// 原始流水行（custom_sessions 查询列序解包，便于聚合核心独立测试）
type RawSessionRow = (
    String, // request_id
    String, // session_id
    String, // uid
    String, // date
    i64,    // ts
    String, // model
    f64,    // credits
    i64,    // pt
    i64,    // ct
    String, // preview
);

/// 会话桶聚合中间态：sum 三元组累加；代表行按 (ts, request_id) 双键取最新
#[derive(Default)]
struct SessionAgg {
    credits: f64,
    pt: i64,
    ct: i64,
    count: u64,
    last_ts: i64,
    last_request: String,
    sid: String,
    model: String,
    preview: String,
}

impl SessionAgg {
    fn push(
        &mut self,
        request_id: &str,
        ts: i64,
        sid: &str,
        model: &str,
        preview: &str,
        row: &RawSessionRow,
    ) {
        self.credits += row.6;
        self.pt += row.7.max(0);
        self.ct += row.8.max(0);
        self.count += 1;
        if ts > self.last_ts || (ts == self.last_ts && request_id > self.last_request.as_str()) {
            self.last_ts = ts;
            self.last_request = request_id.to_string();
            self.sid = sid.to_string();
            self.model = model.to_string();
            self.preview = preview.to_string();
        }
    }

    fn merge(&mut self, other: SessionAgg) {
        self.credits += other.credits;
        self.pt += other.pt;
        self.ct += other.ct;
        self.count += other.count;
        if other.last_ts > self.last_ts
            || (other.last_ts == self.last_ts && other.last_request > self.last_request)
        {
            self.last_ts = other.last_ts;
            self.last_request = other.last_request;
            self.sid = other.sid;
            self.model = other.model;
            self.preview = other.preview;
        }
    }
}

/// 聚合核心（纯函数，独立于 Tauri State 可单测）：
/// uid 过滤（G1）→ models 收集 → model 过滤 → 两遍归并 → 视图行展开。
/// 归并规则：`session_id` 非空按 (date, uid, sid) 成桶，再按 (date, uid, 桶内最新
/// preview) 二次归并（覆盖历史随机 sid 行）；credits/pt/ct 求和、ts/model/preview
/// 取桶内最新请求，mode 复用为「N 次请求」徽标（custom 无 mode 语义）。
pub(crate) fn aggregate_session_rows(
    rows: Vec<RawSessionRow>,
    name_of: &HashMap<String, String>,
    uid_filter: Option<&str>,
    model_filter: Option<&str>,
) -> (Vec<(String, UsageSessionView)>, BTreeSet<String>) {
    // 第一遍：session_id 非空按 (date, uid, sid) 成桶；空 sid（防御）直接进 preview 桶
    let mut sid_aggs: HashMap<(String, String, String), SessionAgg> = HashMap::new();
    let mut prev_aggs: HashMap<(String, String, String), SessionAgg> = HashMap::new();
    let mut models: BTreeSet<String> = BTreeSet::new();
    for row in rows {
        let (ref request_id, ref session_id, ref uid, ref date, _ts, ref model, ..) = row;
        // uid 过滤先行（G1）：models 清单不收录被 uid 过滤掉的账号用过的模型
        if uid_filter.is_some_and(|f| uid != f) {
            continue;
        }
        // models 清单收录不受 model 过滤影响（筛选下拉用）
        models.insert(model.clone());
        if model_filter.is_some_and(|m| model != m) {
            continue;
        }
        let ts = row.4;
        if session_id.is_empty() {
            prev_aggs
                .entry((date.clone(), uid.clone(), row.9.clone()))
                .or_default()
                .push(request_id, ts, "", model, &row.9, &row);
        } else {
            sid_aggs
                .entry((date.clone(), uid.clone(), session_id.clone()))
                .or_default()
                .push(request_id, ts, session_id, model, &row.9, &row);
        }
    }
    // 第二遍：sid 桶按 (date, uid, 桶内最新 preview) 归并进 preview 桶
    for ((date, uid, _), agg) in sid_aggs {
        prev_aggs
            .entry((date, uid, agg.preview.clone()))
            .or_default()
            .merge(agg);
    }
    // 展开为视图行（request_id 槽位存桶内最新请求 id，仅作排序 tie-breaker）
    let rows = prev_aggs
        .into_iter()
        .map(|((date, uid, _), a)| {
            (
                a.model.clone(),
                UsageSessionView {
                    account_name: name_of.get(&uid).cloned().unwrap_or_default(),
                    user_id: uid,
                    session_id: a.sid,
                    ts: a.last_ts,
                    date,
                    model: a.model.clone(),
                    mode: if a.count > 1 {
                        format!("{} 次请求", a.count)
                    } else {
                        String::new()
                    },
                    credits: a.credits,
                    cost_money: 0.0,
                    input_tokens: a.pt as u64,
                    output_tokens: a.ct as u64,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    preview: a.preview,
                    record_id: String::new(),
                    ..Default::default()
                },
            )
        })
        .collect();
    (rows, models)
}

/// 阶段中文标签（明细行 mode 位展示；口径与网关侧 classify_stage 一致）
fn stage_label(stage: &str) -> &'static str {
    match stage {
        "main_first" => "主对话·首轮",
        "main" => "主对话",
        "tool" => "工具轮",
        _ => "未知阶段",
    }
}

/// 会话明细查询（纯本地流水读时聚合；区间 [start, end] 按本地日字符串比较）。
#[tauri::command(async)]
pub fn custom_sessions_query(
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
    // start/end trim 后空串不校验会退化 `date >= ''` 命中全表（对齐 qoder 口径）
    let start = start.trim().to_string();
    let end = end.trim().to_string();
    if start.is_empty() || end.is_empty() {
        return Err("start/end 日期区间不能为空".into());
    }
    let model_filter = model.as_deref().map(str::trim).filter(|m| !m.is_empty());
    let uid_filter = user_id.as_deref().map(str::trim).filter(|u| !u.is_empty());

    let raw = crate::store::db(&state.data_dir).with_conn(move |c| {
        let mut stmt = c.prepare(
            "SELECT request_id, session_id, uid, date, ts, model, pt, ct, preview, key_name
             FROM custom_sessions WHERE date >= ?1 AND date <= ?2",
        )?;
        let mut it = stmt.query_map([start.as_str(), end.as_str()], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
            ))
        })?;
        // 账号展示名映射（uid(key_id) → key_name）：流水行自带，同遍构建
        let mut name_of: HashMap<String, String> = HashMap::new();
        let mut rows: Vec<RawSessionRow> = Vec::new();
        for row in it.by_ref() {
            let (rid, sid, uid, date, ts, model, pt, ct, preview, key_name) = row?;
            name_of
                .entry(uid.clone())
                .or_insert_with(|| key_name.clone());
            // credits 槽位恒 0.0（custom 无积分语义）
            rows.push((rid, sid, uid, date, ts, model, 0.0, pt, ct, preview));
        }
        Ok(aggregate_session_rows(
            rows,
            &name_of,
            uid_filter,
            model_filter,
        ))
    })?;

    let (mut rows, models) = raw;
    // 新会话在前；桶内最新 request_id 唯一，作最终 tie-breaker 保证翻页次序稳定
    rows.sort_by(|a, b| {
        b.1.ts
            .cmp(&a.1.ts)
            .then_with(|| b.1.session_id.cmp(&a.1.session_id))
            .then_with(|| b.0.cmp(&a.0))
    });
    let total = rows.len() as u64;
    let credits_total = rows.iter().map(|r| r.1.credits).sum();
    // 页码夹取 + u64 中间量：越界页回夹到最后一页；乘法走 u64 饱和防溢出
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

/// 会话展开明细（「展开会话看各轮」）：session_id = conversation_key 落库即稳定，
/// 无历史随机 sid 行 → 仅按 session_id 精确匹配，限定同日同 Key 防跨会话误捞。
/// sid 空串（理论不出现，防御）不得带 `session_id = ''` 条件——那会把同日同 Key
/// **所有**行都误捞进本会话明细；仅按 preview 匹配。
#[tauri::command(async)]
pub fn custom_session_detail_query(
    state: State<'_, AppState>,
    date: String,
    uid: String,
    session_id: String,
    preview: String,
) -> Result<Vec<UsageSessionView>, String> {
    let sid = session_id.trim().to_string();
    let pv = preview.trim().to_string();
    crate::store::db(&state.data_dir).with_conn(move |c| {
        let sql = if sid.is_empty() {
            "SELECT ts, model, stage, key_name, pt, ct, preview, ok
             FROM custom_sessions
             WHERE date = ?1 AND uid = ?2 AND preview = ?3
             ORDER BY ts ASC
             LIMIT 500"
        } else {
            "SELECT ts, model, stage, key_name, pt, ct, preview, ok
             FROM custom_sessions
             WHERE date = ?1 AND uid = ?2 AND session_id = ?3
             ORDER BY ts ASC
             LIMIT 500"
        };
        let match_key = if sid.is_empty() { pv } else { sid.clone() };
        let mut stmt = c.prepare(sql)?;
        let mut rows: Vec<UsageSessionView> = Vec::new();
        let mut it = stmt.query_map(rusqlite::params![date, uid, match_key], |r| {
            Ok((
                r.get::<_, i64>(0)?,    // ts
                r.get::<_, String>(1)?, // model
                r.get::<_, String>(2)?, // stage
                r.get::<_, String>(3)?, // key_name
                r.get::<_, i64>(4)?,    // pt
                r.get::<_, i64>(5)?,    // ct
                r.get::<_, String>(6)?, // preview
                r.get::<_, i64>(7)?,    // ok
            ))
        })?;
        while let Some(r) = it.next() {
            let (ts, model, stage, key_name, pt, ct, row_preview, ok) = r?;
            let label = stage_label(&stage);
            rows.push(UsageSessionView {
                user_id: uid.clone(),
                account_name: key_name,
                session_id: sid.clone(),
                ts,
                date: date.clone(),
                model,
                mode: if ok != 0 {
                    label.to_string()
                } else {
                    format!("{label}·失败")
                },
                credits: 0.0,
                cost_money: 0.0,
                input_tokens: pt.max(0) as u64,
                output_tokens: ct.max(0) as u64,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                preview: row_preview,
                record_id: String::new(),
                ..Default::default()
            });
        }
        Ok(rows)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        rid: &str,
        sid: &str,
        uid: &str,
        date: &str,
        ts: i64,
        model: &str,
        pt: i64,
        ct: i64,
        preview: &str,
    ) -> RawSessionRow {
        (
            rid.into(),
            sid.into(),
            uid.into(),
            date.into(),
            ts,
            model.into(),
            0.0,
            pt,
            ct,
            preview.into(),
        )
    }

    /// 稳定 sid 跨轮（preview 不同）→ 会话级归并；随机 sid 同 preview → 二次归并；
    /// 空 sid 同 preview 归并；行内 token 合计恒等于各请求之和
    #[test]
    fn aggregate_merges_by_sid_then_preview() {
        let rows = vec![
            row("r1", "aaaa", "k1", "2026-10-12", 100, "gpt", 686, 14, "审查代码"),
            row("r2", "bbbb", "k1", "2026-10-12", 200, "gpt", 60, 14, "审查代码"),
            row("r3", "sess-1", "k1", "2026-10-12", 300, "gpt", 10, 5, "第二轮"),
            row("r4", "sess-1", "k1", "2026-10-12", 400, "gpt", 20, 8, "第三轮"),
            row("r5", "", "k2", "2026-10-12", 500, "gpt", 0, 0, "超时"),
            row("r6", "", "k2", "2026-10-12", 600, "gpt", 0, 0, "超时"),
        ];
        let name_of = HashMap::new();
        let (views, models) = aggregate_session_rows(rows, &name_of, None, None);
        assert_eq!(models.len(), 1);
        // 桶：审查代码 + sess-1 + 超时 = 3 行
        assert_eq!(views.len(), 3, "两遍归并后 3 个会话桶");
        let old = views.iter().find(|(_, v)| v.preview == "审查代码").unwrap();
        assert_eq!(old.1.mode, "2 次请求");
        assert_eq!(old.1.input_tokens, 746);
        // 稳定 sid 桶：代表取最新轮（preview=第三轮 ts=400）
        let sess = views.iter().find(|(_, v)| v.preview == "第三轮").unwrap();
        assert_eq!(sess.1.ts, 400);
        assert_eq!(sess.1.input_tokens, 30);
        assert_eq!(sess.1.output_tokens, 13);
        let fail = views.iter().find(|(_, v)| v.preview == "超时").unwrap();
        assert_eq!(fail.1.mode, "2 次请求");
    }

    /// uid/model 过滤与 G1 口径：被 uid 过滤账号的模型不进清单；
    /// models 清单不受 model 过滤影响
    #[test]
    fn aggregate_filters_and_models() {
        let rows = vec![
            row("r1", "s1", "k1", "2026-10-12", 100, "gpt", 1, 1, "p"),
            row("r2", "s2", "k2", "2026-10-12", 200, "k2", 1, 1, "p"),
        ];
        let name_of = HashMap::new();
        let (views, models) = aggregate_session_rows(rows.clone(), &name_of, Some("k1"), None);
        assert_eq!(views.len(), 1);
        assert_eq!(models.len(), 1, "uid 过滤先行：k2 的模型不收录");
        let (views2, models2) = aggregate_session_rows(rows, &name_of, None, Some("gpt"));
        assert_eq!(views2.len(), 1, "model 过滤生效");
        assert_eq!(models2.len(), 2, "models 清单不受 model 过滤影响");
    }
}
