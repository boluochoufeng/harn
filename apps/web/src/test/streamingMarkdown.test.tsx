import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { MarkdownContent, splitStreamingMarkdownBlocks } from "@/components/ui/MarkdownContent";

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

function fakeFrames() {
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
    now = time;
    const current = [...pending.values()];
    pending.clear();
    current.forEach((callback) => callback(now));
  });
  return { tick, pending };
}

describe("streaming Markdown reveal", () => {
  it("reveals on the first vsync after commit and caps subsequent ticks at 60 Hz", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="a" />);
    tick(3);
    rerender(<MarkdownContent streaming content={"a" + "x".repeat(100)} />);
    tick(16.7);
    const first = container.textContent!.length;
    expect(first).toBe(1 + Math.ceil(100 * (1 - Math.exp(-13.7 / 65))));
    tick(25);
    expect(container.textContent).toHaveLength(first);
    tick(33.4);
    expect(container.textContent!.length).toBeGreaterThan(first);
  });

  it("advances even when the frame timestamp trails the commit clock", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="a" />);
    tick(4);
    rerender(<MarkdownContent streaming content="abcdef" />);
    tick(3);
    expect(container.textContent).toBe("ab");
  });

  it("paces just the mutable tail at most once per frame and respects the oldest watermark", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content={"Intro\n\na"} />);
    const first = container.querySelector("p");
    const update = (length: number) =>
      rerender(<MarkdownContent streaming content={"Intro\n\na" + "x".repeat(length)} />);
    const count = () => container.querySelector("p:last-of-type")!.textContent!.length - 1;
    update(1000);
    tick(20);
    expect(count()).toBe(Math.ceil(1000 * (1 - Math.exp(-20 / 65))));
    tick(100);
    update(1010);
    tick(140);
    expect(count()).toBeLessThan(1000);
    tick(150);
    expect(count()).toBe(1000);
    expect(container.querySelector("p")).toBe(first);
    tick(300);
    expect(count()).toBe(1010);
    expect(pending.size).toBe(0);
  });

  it("paces a new paragraph while rendering initial snapshots and replacements immediately", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content={"Intro\n\nSecond paragraph"} />);
    expect(container.querySelectorAll("p")).toHaveLength(2);
    expect(pending.size).toBe(0);
    const update = (content: string) => rerender(<MarkdownContent streaming content={content} />);
    update("Intro");
    const paragraph = "Second paragraph with many words";
    update("Intro\n\n" + paragraph);
    expect(container.textContent).toBe("Intro");
    tick(20);
    expect(container.querySelector("p:last-of-type")!.textContent).toBe(
      paragraph.slice(0, Math.ceil(paragraph.length * (1 - Math.exp(-20 / 65)))),
    );
    tick(150);
    expect(container.textContent).toBe("Intro" + paragraph);
    update("Different intro\n\nReplacement");
    expect(container.textContent).toBe("Different introReplacement");
    expect(pending.size).toBe(0);
  });

  it("advances over whole surrogate pairs and CRLF", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Hi" />);
    rerender(<MarkdownContent streaming content="Hia😀xxxx" />);
    tick(20);
    expect(container.textContent).toBe("Hia😀");
    rerender(<MarkdownContent streaming content="New" />);
    rerender(<MarkdownContent streaming content={"Newa\r\nxxxx"} />);
    tick(40);
    tick(60);
    expect(container.textContent?.replace("\r\n", "\n")).toBe("Newa\nxx");
  });

  it("flushes replacements, visibility resume, reduced motion and settlement and cancels on removal", () => {
    const { tick, pending } = fakeFrames();
    const motion = Object.assign(new EventTarget(), { matches: false });
    vi.stubGlobal("matchMedia", () => motion);
    const { container, rerender, unmount } = render(<MarkdownContent streaming content="A" />);
    const update = (content: string) => rerender(<MarkdownContent streaming content={content} />);
    update("A long discarded suffix");
    update("A new answer");
    expect(container.textContent).toBe("A new answer");
    expect(pending.size).toBe(0);
    update("A new answer!");
    expect(pending.size).toBe(1);
    fireEvent(document, new Event("visibilitychange"));
    expect(container.textContent).toBe("A new answer!");
    expect(pending.size).toBe(0);
    motion.matches = true;
    update("A new answer!!");
    expect(container.textContent).toBe("A new answer!!");
    expect(pending.size).toBe(0);
    motion.matches = false;
    update("A new answer!!!");
    expect(pending.size).toBe(1);
    rerender(<MarkdownContent content="Saved" />);
    tick(200);
    expect(container.textContent).toBe("Saved");
    update("More");
    update("More text");
    expect(pending.size).toBe(1);
    unmount();
    expect(pending.size).toBe(0);
  });

  it("throttles an oversized unsplit table and flushes the latest text on the trailing edge", () => {
    vi.useFakeTimers();
    const table = "| Header |\n| --- |\n| " + "x".repeat(4500);
    const { container, rerender, unmount } = render(<MarkdownContent streaming content={table} />);
    const update = (suffix: string) => rerender(<MarkdownContent streaming content={table + suffix} />);
    update("first");
    act(() => vi.advanceTimersByTime(60));
    update("first last");
    expect(container.querySelector("td")!.textContent).not.toContain("first");
    act(() => vi.advanceTimersByTime(30));
    expect(container.querySelector("td")!.textContent).toContain("first last");
    update("first last more");
    unmount();
    expect(vi.getTimerCount()).toBe(0);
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
    tick(20);
    const tail = container.querySelector("ul:last-of-type li")!;
    expect(tail.textContent).toBe("a longe");
    tick(150);
    expect(tail.textContent).toBe(next);
  });

  it("paces ordinary lists and groups only confirmed siblings at their source offsets", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="- a" />);
    rerender(<MarkdownContent streaming content="- abcdefghij" />);
    tick(20);
    expect(container.querySelector("li")!.textContent).toBe("abcd");
    const chunks = splitStreamingMarkdownBlocks(list);
    expect(chunks.map((chunk) => chunk.text).join("")).toBe(list);
    expect(chunks.map((chunk) => chunk.offset)).toEqual([0, list.indexOf("- item 10"), list.indexOf("- item 20")]);
    expect(splitStreamingMarkdownBlocks(lines.slice(0, 10).join("\n") + "\n- ")).toHaveLength(1);
    rerender(<MarkdownContent streaming content={list} />);
    expect(container.querySelectorAll("ul[data-list-continues]")).toHaveLength(2);
    rerender(<MarkdownContent content={list} />);
    expect(container.querySelectorAll("ul")).toHaveLength(1);
    expect(container.querySelectorAll("li")).toHaveLength(23);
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
