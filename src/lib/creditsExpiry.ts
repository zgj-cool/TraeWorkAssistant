/**
 * 积分到期提醒窗口（设置项 `credits_expiry_days`）的单一口径来源。
 *
 * 全平台的「N 天内到期」提示（总览卡片 / 积分看板 KPI / 各平台概述告警 /
 * 账号页到期徽标 / 到期日历高亮）统一走这里，避免各处硬编码 7 天导致口径分叉。
 * 后端 `Settings::credits_expiry_days` 与 Buddy `expire_soon` 计算同口径。
 */

/** 可选窗口（天）：下拉顺序即展示顺序 */
export const CREDITS_EXPIRY_DAYS_OPTIONS = [7, 5, 3] as const;

/** 缺省窗口（天），与 Rust `default_credits_expiry_days` 一致 */
export const DEFAULT_CREDITS_EXPIRY_DAYS = 7;

const DAY_SEC = 86_400;

/** 归一化：仅接受 3 / 5 / 7，其余（缺省、脏值、旧配置）一律回退 7 天 */
export function normalizeCreditsExpiryDays(value: unknown): number {
  const n = typeof value === "number" ? value : Number(value);
  return (CREDITS_EXPIRY_DAYS_OPTIONS as readonly number[]).includes(n)
    ? n
    : DEFAULT_CREDITS_EXPIRY_DAYS;
}

/** 窗口对应的秒数（用于与 Unix 秒级到期时间比较） */
export function creditsExpiryWindowSecs(days: number): number {
  return normalizeCreditsExpiryDays(days) * DAY_SEC;
}

/** 文案片段：`7 天内到期` / `3 日内到期` */
export function expiryWindowLabel(days: number): string {
  return `${normalizeCreditsExpiryDays(days)} 天内到期`;
}
