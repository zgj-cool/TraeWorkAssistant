/**
 * 滚动位置快照工具（页面缓存用）。
 *
 * 页面切走后容器被 `display:none` 隐藏，浏览器会丢掉该子树内的滚动偏移
 * （含页面内部的次级滚动容器，如日志列表 / 表格体）。这里在隐藏前把整棵
 * 子树的 scrollTop/scrollLeft 按「子节点索引路径」记下来，重新显示时还原。
 *
 * 抽成只依赖最小结构（children + scrollTop/scrollLeft）的纯函数，便于单测。
 */

export interface ScrollNode {
  scrollTop: number;
  scrollLeft: number;
  readonly children: ArrayLike<ScrollNode>;
}

/** [子节点索引路径（""=根，如 "0.2.1"）, scrollTop, scrollLeft] */
export type ScrollSnapshot = Array<[string, number, number]>;

export function captureScroll(root: ScrollNode): ScrollSnapshot {
  const out: ScrollSnapshot = [];
  const walk = (node: ScrollNode, path: string) => {
    if (node.scrollTop !== 0 || node.scrollLeft !== 0) {
      out.push([path, node.scrollTop, node.scrollLeft]);
    }
    for (let i = 0; i < node.children.length; i++) {
      walk(node.children[i], path ? `${path}.${i}` : String(i));
    }
  };
  walk(root, "");
  return out;
}

export function restoreScroll(root: ScrollNode, snapshot: ScrollSnapshot): void {
  for (const [path, top, left] of snapshot) {
    const node = resolvePath(root, path);
    if (!node) continue;
    node.scrollTop = top;
    node.scrollLeft = left;
  }
}

function resolvePath(root: ScrollNode, path: string): ScrollNode | null {
  if (!path) return root;
  let node: ScrollNode | null = root;
  for (const part of path.split(".")) {
    node = (node.children[Number(part)] as ScrollNode | undefined) ?? null;
    if (!node) return null;
  }
  return node;
}
