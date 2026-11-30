import { describe, expect, it } from "vitest";

import { dateStrToEndTs } from "./format";
import {
  hasPreciseExpire,
  qoderPackageExpireTs,
  qoderPlanExpireTs,
} from "./creditsExpiry";

describe("qoderPackageExpireTs", () => {
  it("优先使用后端精确到期秒（毫秒时间戳转换）", () => {
    expect(
      qoderPackageExpireTs({
        amount: 100,
        expire_at: "2026-12-30",
        expire_ts: 1_798_590_567,
        expire_ms: 1_798_590_567_891,
        source: "bonus",
      }),
    ).toBe(1_798_590_567);
  });

  it("缺 expire_ts 时由 expire_ms 换算", () => {
    expect(
      qoderPackageExpireTs({
        amount: 100,
        expire_at: "2026-12-30",
        expire_ms: 1_798_590_567_891,
        source: "bonus",
      }),
    ).toBe(1_798_590_567);
  });

  it("随订阅周期的包回退订阅到期精确秒，无精确值再回退日期末尾", () => {
    const planTs = 1_791_673_619;
    expect(
      qoderPackageExpireTs(
        { amount: 300, expire_at: "2026-12-01", expire_ms: 0, source: "plan" },
        { plan_expires_ts: planTs },
      ),
    ).toBe(planTs);
    expect(
      qoderPackageExpireTs({
        amount: 300,
        expire_at: "2026-12-01",
        source: "plan",
      }),
    ).toBe(dateStrToEndTs("2026-12-01"));
  });
});

describe("qoderPlanExpireTs", () => {
  it("精确秒优先，缺失回退日期字符串", () => {
    expect(
      qoderPlanExpireTs({
        plan_expires_ts: 1_791_673_619,
        plan_expires_at: "2026-12-01",
      }),
    ).toBe(1_791_673_619);
    expect(
      qoderPlanExpireTs({ plan_expires_at: "2026-12-01" }),
    ).toBe(dateStrToEndTs("2026-12-01"));
  });
});

describe("hasPreciseExpire", () => {
  it("仅在携带秒/毫秒时间戳时为真", () => {
    expect(
      hasPreciseExpire({
        amount: 1,
        expire_at: "2026-12-01",
        expire_ts: 1,
        source: "bonus",
      }),
    ).toBe(true);
    expect(
      hasPreciseExpire({
        amount: 1,
        expire_at: "2026-12-01",
        expire_ts: 0,
        source: "bonus",
      }),
    ).toBe(false);
  });
});
