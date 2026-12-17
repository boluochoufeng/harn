import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { MarkdownContent, splitStreamingMarkdownBlocks } from "@/components/ui/MarkdownContent";
import { advanceReveal, revealOffset } from "@/components/ui/markdownReveal";
import { cancelReveal, queueReveal, type RevealRow } from "@/components/ui/markdownRevealScheduler";
import * as wordFade from "@/components/ui/markdownWordFade";

afterEach(() => {
  window.getSelection()!.removeAllRanges();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function fakeFrames() {
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  let now = 0;
  let id = 0;
  const pending = new Map<number, FrameRequestCallback>();
  vi.spyOn(performance, "now").mockImplementation(() => now);
  vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
    pending.set(++id, callback);
    return id;
  });
  vi.stubGlobal("cancelAnimationFrame", (key: number) => pending.delete(key));
  const tick = (time: number) => act(() => {
    const elapsed = time - now;
    now = time;
    vi.advanceTimersByTime(elapsed);
    const current = [...pending.values()];
    pending.clear();
    current.forEach((callback) => callback(now));
  });
  return { tick, pending, spend: (ms: number) => { now += ms; } };
}

describe("streaming Markdown reveal", () => {
  it("hides the quiet caret without reparsing or disabling tail repair", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="**partial" />);
    const strong = container.querySelector("strong");
    expect(strong?.textContent).toBe("partial");
    tick(9999);
    expect(container.querySelector(".harn-stream-caret")).toBeTruthy();
    tick(10_000);
    expect(container.querySelector(".harn-stream-caret")).toBeNull();
    expect(container.querySelector("strong")).toBe(strong);
    rerender(<MarkdownContent streaming content="**partial response" />);
    expect(container.querySelector(".harn-stream-caret")).toBeTruthy();
  });

  it("spreads overlapping bursts across independent 350 ms windows at 60 ms steps", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Intro" />);
    const update = (n: number) => rerender(<MarkdownContent streaming content={"Intro" + "文".repeat(n)} />);
    update(350);
    tick(100);
    expect(container.textContent).toHaveLength(105);
    update(525);
    tick(159);
    expect(container.textContent).toHaveLength(105);
    tick(160);
    expect(container.textContent).toHaveLength(195);
    tick(350);
    expect(container.textContent).toHaveLength(480);
    tick(450);
    expect(container.textContent).toHaveLength(530);
    expect(pending.size).toBe(0);
    tick(750);
    expect(vi.getTimerCount()).toBe(1); // Only the caret timeout remains.
    tick(10_450);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("steps only the oldest row, yields to input and parks after costly commits", () => {
    const { tick, pending, spend } = fakeFrames();
    const input = vi.fn().mockReturnValueOnce(true);
    vi.stubGlobal("navigator", { scheduling: { isInputPending: input } });
    const first: RevealRow = { costs: [], steppedAt: -Infinity, step: () => () => spend(30) };
    const second: RevealRow = { costs: [], steppedAt: -Infinity, step: () => undefined };
    queueReveal(first);
    queueReveal(second);
    try {
      expect(pending.size).toBe(1);
      tick(10);
      expect(first.costs).toEqual([]);
      tick(20);
      expect(first.costs).toEqual([30]);
      expect(second.steppedAt).toBe(-Infinity);
      tick(55);
      expect(second.steppedAt).toBe(55);
      expect(second.costs).toEqual([]);
      tick(65);
      expect(pending.size).toBe(0);
      expect(vi.getTimerCount()).toBe(1);
      tick(139);
      expect(first.costs).toHaveLength(1);
      tick(140);
      expect(first.costs).toHaveLength(2);
    } finally {
      cancelReveal(first);
      cancelReveal(second);
    }
    expect(vi.getTimerCount()).toBe(0);
    expect(pending.size).toBe(0);
  });

  it("drains in hidden tabs, snaps on visibility resume and cancels parked work on removal", () => {
    const { tick, pending } = fakeFrames();
    vi.spyOn(document, "hidden", "get").mockReturnValue(true);
    const { container, unmount } = render(<MarkdownContent streaming revealFromStart content={"文".repeat(350)} />);
    expect(pending.size).toBe(0);
    tick(100);
    expect(container.textContent).toHaveLength(100);
    fireEvent(document, new Event("visibilitychange"));
    expect(container.textContent).toHaveLength(350);
    expect(container.querySelector("[data-word]")).toBeNull();
    expect(vi.getTimerCount()).toBe(1); // Only the caret timeout remains.
    unmount();
    const next = render(<MarkdownContent streaming revealFromStart content="another answer" />);
    next.unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("holds a partial word until a delimiter or its own deadline and paces CJK by character", () => {
    expect(revealOffset("unfinished", 0, 5, 0)).toBe(0);
    expect(revealOffset("finished next", 0, 5, 0)).toBe(8);
    expect(revealOffset("finished next", 0, 11, 0)).toBe(9);
    expect(revealOffset("你好", 0, 1, 0)).toBe(1);
    expect(advanceReveal("你好", 0, [{ from: 0, to: 2, at: 5 }], 3)).toBe(1);
    const arrivals = [{ from: 0, to: 3, at: 0 }, { from: 3, to: 8, at: 200 }];
    expect(advanceReveal("abcdefgh", 0, arrivals, 349)).toBe(0);
    expect(advanceReveal("abcdefgh", 0, arrivals, 350)).toBe(3);
    expect(advanceReveal("abcdefgh", 3, arrivals, 550)).toBe(8);
    expect(revealOffset("| first cell | second cell |", 0, 4, 0)).toBe(7);
  });

  it("keeps clusters and split UTF-16 and CRLF deliveries intact", () => {
    for (const cluster of ["e\u0301", "👩🏽‍💻", "🇨🇳", "\r\n"]) {
      expect(revealOffset(cluster + "next", 0, 1, 1)).toBe(cluster.length);
    }
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="A" />);
    const update = (text: string) => rerender(<MarkdownContent streaming content={"A" + text} />);
    update("\uD83D");
    tick(400);
    expect(container.textContent).toBe("A");
    expect(pending.size).toBe(0);
    update("😀\r");
    tick(750);
    expect(container.textContent).toBe("A😀");
    update("😀\r\nnext");
    tick(1100);
    expect(container.textContent!.replace("\r\n", "\n")).toBe("A😀\nnext");
  });

  it("holds fence metadata until newline, glides through long code and retains Wrap on close and settle", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Intro" />);
    const update = (text: string) => rerender(<MarkdownContent streaming content={"Intro\n\n" + text} />);
    update("``");
    tick(100);
    expect(container.textContent).toBe("Intro");
    update("```ts:file");
    tick(500);
    expect(screen.getByText("text")).toBeInTheDocument();
    expect(screen.queryByText("ts · file")).toBeNull();
    fireEvent.click(screen.getByLabelText("Wrap lines"));
    const pre = container.querySelector("pre")!;
    const code = "**" + "x".repeat(5000);
    const source = "```ts:file.ts\n" + code;
    update(source);
    tick(560);
    expect(screen.getByText("ts · file.ts")).toBeInTheDocument();
    expect(pre.textContent).toMatch(/^\*\*x{700,900}$/);
    tick(620);
    expect(pre.textContent!.length).toBeGreaterThan(1500);
    update(source + "\n``");
    tick(870);
    expect(pre.textContent).toBe(code);
    const closed = source + "\n```\n\nDone";
    update(closed);
    tick(1220);
    expect(pending.size).toBe(0);
    expect(container.querySelector("pre")).toBe(pre);
    rerender(<MarkdownContent content={"Intro\n\n" + closed} />);
    expect(container.querySelector("pre")).toBe(pre);
    expect(screen.getByLabelText("Disable line wrap")).toHaveAttribute("aria-pressed", "true");
  });

  it("repairs only the live prose tail and leaves open fences literal", () => {
    const { container, rerender } = render(<MarkdownContent streaming content={"**raw\n\n**bold"} />);
    expect(container.querySelector("p")!.textContent).toBe("**raw");
    expect(container.querySelector("strong")).toHaveTextContent("bold");
    rerender(<MarkdownContent streaming content="`code" />);
    expect(container.querySelector("code")).toHaveTextContent("code");
    rerender(<MarkdownContent streaming content="[label](https://partial" />);
    expect(container.textContent).toBe("label");
    expect(container.querySelector("a")).toBeNull();
    rerender(<MarkdownContent streaming content={"~~~ts\n[raw](file:///abc\n~~~x"} />);
    expect(container.querySelector("pre")!.textContent).toBe("[raw](file:///abc\n~~~x");
    expect(container.querySelector(".harn-stream-caret")).toBeNull();
    rerender(<MarkdownContent content="前**加粗**：中**句末。**后" />);
    expect([...container.querySelectorAll("strong")].map(el => el.textContent)).toEqual(["加粗", "句末。"]);
  });

  it("reveals labels and multi-word formatting without waiting for the closing marker", () => {
    const { tick } = fakeFrames();
    const source = "**first second third** [label](file:///" + "x".repeat(300) + ") done";
    const { container } = render(<MarkdownContent streaming revealFromStart content={source} />);
    tick(5);
    expect(container.querySelector("strong")!.textContent).toBe("first");
    tick(70);
    expect(container.textContent).toBe("first second third label");
    expect(container.querySelector("a")).toBeNull();
    const end = source.indexOf(")") + 1;
    expect(revealOffset(source, 0, 70, 0)).toBe(end);
    expect(revealOffset(source, end, 150, 0)).toBe(end);
    tick(350);
    expect(container.textContent).toBe("first second third label done");
  });

  it("holds an incomplete destination at the label until closure or its deadline", () => {
    const { tick } = fakeFrames();
    const source = "[label](file:///aaa";
    const opener = "[label](".length;
    const arrivals = [{ from: 0, to: source.length, at: 0 }];
    expect(advanceReveal(source, 0, arrivals, 60)).toBe(opener);
    expect(advanceReveal(source, opener, arrivals, 240)).toBe(opener);
    expect(advanceReveal(source, opener, arrivals, 350)).toBe(source.length);
    const { container, rerender } = render(<MarkdownContent streaming revealFromStart content={source} />);
    tick(60);
    expect(container.textContent).toBe("label");
    rerender(<MarkdownContent streaming content={source + ") done"} />);
    tick(240);
    expect(container.textContent).toBe("label");
    tick(410);
    expect(container.textContent).toBe("label done");
  });

  it("skips closed destinations at EOF and still holds an unfinished word after a link", () => {
    for (const source of ["[label](file:///aaa)", "[label](https://x/a(1))"]) {
      expect(revealOffset(source, 0, 12, 0)).toBe(source.length);
      expect(revealOffset(source, 0, source.length, 0)).toBe(source.length);
    }
    const text = "[a](x) bar";
    expect(revealOffset(text, 0, 4, 0)).toBe("[a](x)".length);
    expect(revealOffset(text, 6, 9, 0)).toBe("[a](x) ".length);
    expect(revealOffset(text + " ", 7, 9, 0)).toBe(text.length);
    expect(revealOffset(text, 7, text.length, text.length)).toBe(text.length);
  });

  it("does not replay the previous fade after an idle gap", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming revealFromStart content="first" />);
    tick(350);
    tick(650);
    rerender(<MarkdownContent streaming content="first second" />);
    expect(container.querySelector("[data-word]")).toBeNull();
    tick(1000);
    expect(container.querySelector("[data-word]")!.textContent).toBe("second");
  });

  it("arms immediately for a new reply, animates individual words and skips links and code", () => {
    const { tick } = fakeFrames();
    const content = "one  two 你好 [link](https://example.org) `code`\n\n```\nbody";
    const { container } = render(<MarkdownContent streaming revealFromStart content={content} />);
    const root = container.firstElementChild!;
    expect(root.textContent).toBe("");
    expect(root).toHaveAttribute("data-word-fade");
    expect(root).toHaveAttribute("data-block-fade");
    tick(350);
    expect([...root.querySelectorAll("[data-word]")].map(el => el.textContent)).toEqual(["one", "two", "你", "好"]);
    expect(root.querySelector("a [data-word], code [data-word], pre [data-word-group]")).toBeNull();
    tick(649);
    expect(root.querySelector("[data-word-group]")).toBeTruthy();
    tick(650);
    expect(root.querySelector("[data-word-group]")).toBeNull();
    expect(root).not.toHaveAttribute("data-word-fade");
    expect(root).not.toHaveAttribute("data-block-fade");
  });

  it("arms after mount and pins a settled block until the fade boundary passes it", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Intro" />);
    const root = container.firstElementChild!;
    const update = (text: string) => rerender(<MarkdownContent streaming content={"Intro" + text} />);
    const first = "甲".repeat(100);
    update(first);
    expect(root).not.toHaveAttribute("data-word-fade");
    tick(175);
    expect(root).toHaveAttribute("data-word-fade");
    expect(root.querySelectorAll("[data-word]")).toHaveLength(50);
    update(first + "\n\n" + "乙".repeat(350));
    tick(350);
    const pinned = root.querySelector("p [data-word]")!;
    tick(480);
    expect(root.querySelector("p [data-word]")).toBe(pinned);
    tick(660);
    expect(root.querySelector("p")!.querySelector("[data-word-group]")).toBeNull();
    expect(root.querySelector("p:last-of-type [data-word]")).toBeTruthy();
    const samples = [{ at: -Infinity, length: 10 }];
    expect(wordFade.recordFade(samples, 2000, 0)).toBe(500);
    expect(wordFade.recordFade(samples, 2010, 300)).toBe(2000);
    expect(samples).toHaveLength(2);
  });

  it("preserves selected fading nodes while new text streams and until deselection", () => {
    const { tick } = fakeFrames();
    const parse = vi.spyOn(wordFade, "rehypeWordFade");
    const { container, rerender } = render(<MarkdownContent streaming revealFromStart content="hello world" />);
    tick(350);
    const word = container.querySelector("[data-word]")!;
    const selection = window.getSelection()!;
    selection.selectAllChildren(word);
    fireEvent(document, new Event("selectionchange"));
    expect(parse).toHaveBeenCalled();
    parse.mockClear();
    fireEvent(document, new Event("selectionchange"));
    expect(parse).not.toHaveBeenCalled();
    expect(container.querySelector("[data-word]")).toBe(word);
    rerender(<MarkdownContent streaming content="hello world more words" />);
    tick(700);
    tick(1100);
    expect(container.textContent).toBe("hello world more words");
    expect(container.querySelector("[data-word]")).toBe(word);
    expect(selection.toString()).toBe("hello");
    selection.removeAllRanges();
    fireEvent(document, new Event("selectionchange"));
    tick(1101);
    expect(container.querySelector("[data-word-group]")).toBeNull();
  });

  it.each(["settle", "tool"])("drains commentary on %s before clearing the caret and fade", (reason) => {
    const { tick } = fakeFrames();
    const content = "字".repeat(350);
    const { container, rerender } = render(
      <MarkdownContent streaming variant="commentary" revealFromStart content={content} />,
    );
    tick(70);
    expect(container.textContent).toHaveLength(70);
    rerender(<MarkdownContent streaming={reason === "tool"} variant="commentary" pace={false} content={content + "!"} />);
    expect(container.textContent).toHaveLength(70);
    tick(350);
    expect(container.textContent!.length).toBeGreaterThanOrEqual(350);
    tick(420);
    expect(container.textContent).toBe(content + "!");
    if (reason === "settle") expect(container.querySelector(".harn-stream-caret")).toBeNull();
    expect(container.querySelector("[data-word]")).toBeTruthy();
    tick(720);
    expect(container.querySelector("[data-word-group]")).toBeNull();
  });

  it.each(["search", "replacement", "snapshot", "motion"])("flushes plainly on %s", (reason) => {
    const { tick, pending } = fakeFrames();
    const motion = Object.assign(new EventTarget(), { matches: false });
    vi.stubGlobal("matchMedia", () => motion);
    const content = "字".repeat(100);
    const { container, rerender, unmount } = render(<MarkdownContent streaming revealFromStart content={content} />);
    tick(70);
    expect(container.querySelector("[data-word]")).toBeTruthy();
    const next = reason === "replacement" ? "Other text" : content;
    if (reason === "motion") {
      motion.matches = true;
      act(() => { motion.dispatchEvent(new Event("change")); });
    } else {
      rerender(<MarkdownContent streaming flush={reason === "search"} snapshotGen={reason === "snapshot" ? 1 : 0} content={next} />);
    }
    expect(container.textContent).toBe(next);
    expect(container.querySelector("[data-word-group]")).toBeNull();
    expect(pending.size).toBe(0);
    unmount();
    expect(vi.getTimerCount()).toBe(0);
  });

  it("resumes an unchanged remount but never replays unseen appends or completed replies", () => {
    const { tick, pending } = fakeFrames();
    const reply = (content: string) => <MarkdownContent streaming revealKey="thread:a" revealFromStart content={content} />;
    const text = "字".repeat(350);
    const first = render(reply(text));
    tick(70);
    first.unmount();
    expect(pending.size).toBe(0);
    const second = render(reply(text));
    expect(second.container.textContent).toHaveLength(70);
    expect(second.container.querySelector("[data-word-fade]")).toBeNull();
    tick(140);
    expect(second.container.textContent).toHaveLength(140);
    expect(second.container.querySelectorAll("[data-word]")).toHaveLength(70);
    second.unmount();
    const third = render(reply(text + "more"));
    expect(third.container.textContent).toBe(text + "more");
    third.unmount();
    const fourth = render(reply(text + "more"));
    expect(fourth.container.querySelector("[data-word-fade]")).toBeNull();
    expect(fourth.container.textContent).toBe(text + "more");
  });
});

describe("streaming list boundaries", () => {
  const lines = Array.from({ length: 23 }, (_, i) => `- item ${i}`);
  const list = lines.join("\n");

  it("paces the new tail when the eleventh sibling confirms a batch cut", () => {
    const { tick } = fakeFrames();
    const first = lines.slice(0, 10).join("\n");
    const { container, rerender } = render(<MarkdownContent streaming content={first} />);
    const next = "a longer item in the next batch";
    rerender(<MarkdownContent streaming content={first + "\n- " + next} />);
    expect(container.querySelectorAll("li")).toHaveLength(10);
    tick(115);
    const tail = container.querySelector("ul:last-of-type li")!;
    expect(tail.textContent).toBe("a longer");
    tick(350);
    expect(tail.textContent).toBe(next);
  });

  it("paces ordinary lists and groups only confirmed siblings at their source offsets", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="- a" />);
    rerender(<MarkdownContent streaming content="- abcdefghij" />);
    tick(20);
    expect(container.querySelector("li")!.textContent).toBe("a");
    const chunks = splitStreamingMarkdownBlocks(list);
    expect(chunks.map((chunk) => chunk.text).join("")).toBe(list);
    expect(chunks.map((chunk) => chunk.offset)).toEqual([0, list.indexOf("- item 10"), list.indexOf("- item 20")]);
    expect(splitStreamingMarkdownBlocks(lines.slice(0, 10).join("\n") + "\n- ")).toHaveLength(1);
    rerender(<MarkdownContent streaming content={list} />);
    expect(container.querySelectorAll("ul[data-list-continues]")).toHaveLength(2);
    rerender(<MarkdownContent content={list} />);
    expect(container.querySelectorAll("ul")).toHaveLength(3);
    expect(container.querySelectorAll("li")).toHaveLength(23);
  });

  it("checkpoints closed blocks and batches dense bullets by character count", () => {
    const dense = ("- " + "x".repeat(350) + "\n").repeat(9).trimEnd();
    const source = "Intro\n\n" + dense;
    const chunks = splitStreamingMarkdownBlocks(source);
    expect(chunks.map(chunk => chunk.offset)).toEqual([0, 7, 1066, 2125]);
    const next = splitStreamingMarkdownBlocks(source + " more");
    expect(next[0]).toBe(chunks[0]);
    expect(next[2]).toBe(chunks[2]);
    expect(next[3]).not.toBe(chunks[3]);
    expect(splitStreamingMarkdownBlocks(source + " more\n\n[ref]: /link")).toHaveLength(1);
    expect(splitStreamingMarkdownBlocks(source, false)).toHaveLength(2);
    expect(splitStreamingMarkdownBlocks(source + "\r\n")[0]).not.toBe(chunks[0]);
  });

  it("preserves ordered numbering and excludes complex or ambiguous lists", () => {
    const ordered = lines.map((_, i) => `${i + 4}) entry`).join("\n");
    const { container } = render(<MarkdownContent streaming content={ordered} />);
    expect([...container.querySelectorAll("ol")].map((ol) => ol.start)).toEqual([4, 14, 24]);
    for (const source of [
      "1. repeated\n".repeat(23), list.replace("- item 11", "  - child"),
      list.replace("- item 11", "continuation"), list.replace("- item 11", "\n- loose"),
      list.replace("- item 11", "- [x] task"), list.replaceAll("- item", "* item").replace("* item 11", "* * *"),
      list + "\n\n[link]: https://example.com",
    ]) {
      expect(splitStreamingMarkdownBlocks(source), source).toHaveLength(1);
    }
  });

  it("retains Wrap when a fence inside a list closes and settles", () => {
    const open = list + "\n- ```\n  code";
    const closed = open + "\n  ```";
    const { rerender, container } = render(<MarkdownContent streaming content={open} />);
    fireEvent.click(screen.getByLabelText("Wrap lines"));
    rerender(<MarkdownContent streaming content={closed} />);
    expect(screen.getByLabelText("Disable line wrap")).toHaveAttribute("aria-pressed", "true");
    expect(container.querySelectorAll("ul")).toHaveLength(1);
    rerender(<MarkdownContent content={closed} />);
    expect(screen.getByLabelText("Disable line wrap")).toHaveAttribute("aria-pressed", "true");
  });
});
