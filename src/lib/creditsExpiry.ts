/**
 * 积分到期提醒窗口（设置项 `credits_expiry_days`）的单一口径来源。
 *
 * 全平台的「N 天内到期」提示（总览卡片 / 积分看板 KPI / 各平台概述告警 /
 * 账号页到期徽标 / 到期日历高亮）统一走这里，避免各处硬编码 7 天导致口径分叉。
 * 后端 `Settings::credits_expiry_days` 与 Buddy `expire_soon` 计算同口径。
 *
 * 另含 Qoder 逐包到期时间取值：后端已把官网毫秒时间戳转换为 `expire_ts`
 *（Unix 秒，含时分秒），优先于日期字符串（当日 23:59:59 的粗粒度兜底）。
 */

import { dateStrToEndTs } from "./format";
import type { QoderCreditAccount, QoderCreditPackage } from "../types";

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

/** 包是否携带精确到期时间（后端毫秒时间戳转换而来的秒级值） */
export function hasPreciseExpire(pkg: QoderCreditPackage): boolean {
  return (
    (pkg.expire_ts != null && pkg.expire_ts > 0) ||
    (pkg.expire_ms != null && pkg.expire_ms > 0)
  );
}

/**
 * Qoder 积分包到期时间（Unix 秒）。
 * 取值序：`expire_ts`（秒）→ `expire_ms / 1000` → 随订阅周期的包用
 * `account.plan_expires_ts` → 日期字符串当日 23:59:59 兜底。
 */
export function qoderPackageExpireTs(
  pkg: QoderCreditPackage,
  account?: Pick<QoderCreditAccount, "plan_expires_ts"> | null,
): number | null {
  if (pkg.expire_ts != null && pkg.expire_ts > 0) return pkg.expire_ts;
  if (pkg.expire_ms != null && pkg.expire_ms > 0) {
    return Math.floor(pkg.expire_ms / 1000);
  }
  // 无自身到期时间的包（PLAN/Add-on/dedicated 回退订阅周期）跟随订阅周期精确时间
  const cycleBound =
    pkg.source === "plan" || pkg.source === "addon" || pkg.source === "dedicated";
  if (cycleBound && account?.plan_expires_ts != null && account.plan_expires_ts > 0) {
    return account.plan_expires_ts;
  }
  return dateStrToEndTs(pkg.expire_at);
}

/** Qoder 订阅周期到期时间（Unix 秒）：精确秒优先，日期字符串兜底 */
export function qoderPlanExpireTs(
  account: Pick<QoderCreditAccount, "plan_expires_ts" | "plan_expires_at">,
): number | null {
  if (account.plan_expires_ts != null && account.plan_expires_ts > 0) {
    return account.plan_expires_ts;
  }
  return dateStrToEndTs(account.plan_expires_at);
}
