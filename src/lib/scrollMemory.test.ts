import { describe, expect, it } from "vitest";
import { captureScroll, restoreScroll, type ScrollNode } from "./scrollMemory";

/** 构造最小可滚动节点树（叶子写了 scrollTop 后 capture 才记录） */
function node(
  scrollTop = 0,
  scrollLeft = 0,
  children: ScrollNode[] = [],
): ScrollNode {
  return { scrollTop, scrollLeft, children };
}

describe("captureScroll / restoreScroll", () => {
  it("按子节点索引路径记录非零滚动位置", () => {
    const tree = node(120, 0, [
      node(0, 0, [node(42, 7)]),
      node(300, 5),
    ]);
    expect(captureScroll(tree)).toEqual([
      ["", 120, 0],
      ["0.0", 42, 7],
      ["1", 300, 5],
    ]);
  });

  it("还原到对应节点，未变化的节点保持 0", () => {
    const tree = node(0, 0, [node(0, 0, [node(0, 0)]), node(0, 0)]);
    restoreScroll(tree, [
      ["", 120, 0],
      ["0.0", 42, 7],
      ["1", 300, 5],
    ]);
    expect(tree.scrollTop).toBe(120);
    expect(tree.scrollLeft).toBe(0);
    expect(tree.children[0].children[0].scrollTop).toBe(42);
    expect(tree.children[0].children[0].scrollLeft).toBe(7);
    expect(tree.children[1].scrollTop).toBe(300);
    expect(tree.children[1].scrollLeft).toBe(5);
  });

  it("结构不符的路径静默跳过（不抛错）", () => {
    const tree = node(0, 0, [node()]);
    expect(() =>
      restoreScroll(tree, [
        ["0.3", 10, 0],
        ["9", 10, 0],
      ]),
    ).not.toThrow();
    expect(tree.children[0].scrollTop).toBe(0);
  });
});
