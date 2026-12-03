import { memo, useLayoutEffect, useMemo, useRef, type ReactNode } from "react";
import type { ViewKey } from "../types";
import { PageActiveContext } from "../lib/pageVisibility";
import {
  captureScroll,
  restoreScroll,
  type ScrollNode,
  type ScrollSnapshot,
} from "../lib/scrollMemory";

interface Props {
  /** 视图 key（同时作为缓存键：同一视图只保留一个实例） */
  view: ViewKey;
  /** 是否处于前台：false 时仅隐藏，不卸载 */
  active: boolean;
  /** 视图渲染函数（模块级稳定引用，保证未激活分支被 memo 跳过） */
  renderView: (view: ViewKey) => ReactNode;
}

/**
 * 页面状态缓存（keep-alive）：访问过的页面常驻 DOM，切走只 `display:none`，
 * 切回时组件实例、局部 useState、表单输入、Tab 选择与滚动位置全部保留；
 * 应用重启后缓存自然清空，各页面回到初始状态。
 *
 * - 未访问过的页面不挂载（懒挂载），首屏不为全部页面付出初始化开销。
 * - 隐藏页仍会响应 store 更新，但页面内轮询经 `usePageActive()` 暂停。
 */
export const CachedPage = memo(function CachedPage({
  view,
  active,
  renderView,
}: Props) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const snapshotRef = useRef<ScrollSnapshot>([]);
  // 元素引用稳定：active 切换时本组件重渲染，子树（同一 element）被跳过，
  // 只有订阅了 PageActiveContext 的轮询 effect 会按新值重跑
  const content = useMemo(() => renderView(view), [renderView, view]);

  useLayoutEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const node = host as unknown as ScrollNode;
    if (!active) {
      // 隐藏前记录滚动位置：display:none 后子树 scrollTop 归零
      snapshotRef.current = captureScroll(node);
      host.style.display = "none";
      return;
    }
    host.style.display = "";
    if (snapshotRef.current.length === 0) return;
    restoreScroll(node, snapshotRef.current);
    // 异步内容（图表 / 懒加载行）撑高滚动区后再对齐一次
    const raf = requestAnimationFrame(() => {
      restoreScroll(node, snapshotRef.current);
    });
    return () => cancelAnimationFrame(raf);
  }, [active]);

  return (
    <PageActiveContext.Provider value={active}>
      <div
        ref={hostRef}
        className="absolute inset-0 overflow-auto p-6"
        data-page-cache={view}
      >
        {content}
      </div>
    </PageActiveContext.Provider>
  );
});
