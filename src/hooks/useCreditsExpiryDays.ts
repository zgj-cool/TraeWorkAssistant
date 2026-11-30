import { useAppStore } from '../store';
import { normalizeCreditsExpiryDays } from '../lib/creditsExpiry';

/**
 * 当前生效的积分到期提醒窗口（天，3 / 5 / 7）。
 * 设置未加载/缺字段时按默认 7 天处理；系统设置保存后经 store 即时生效。
 */
export function useCreditsExpiryDays(): number {
  const value = useAppStore((s) => s.settings?.credits_expiry_days);
  return normalizeCreditsExpiryDays(value);
}
