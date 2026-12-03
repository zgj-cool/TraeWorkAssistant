import { createContext, useContext } from "react";

/**
 * 页面前台标记：页面缓存会把访问过的页面保留在 DOM 里（切走后 display:none），
 * 页面内的轮询 / 倒计时等定时器据此暂停，切回前台时 effect 自动重启并即时刷新。
 * 未包裹在页面缓存分支（独立渲染，如弹框内复用页面）时恒为 true。
 */
export const PageActiveContext = createContext(true);

/** 当前页面是否处于前台（可见） */
export function usePageActive(): boolean {
  return useContext(PageActiveContext);
}
