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
  it.each([15.4, 11.1, 8.3])(
    "follows native rAF without dropping frames at %s ms per frame",
    (interval) => {
      const { tick } = fakeFrames();
      const { container, rerender } = render(<MarkdownContent streaming content="a" />);
      tick(3);
      rerender(<MarkdownContent streaming content={"a" + "x".repeat(100)} />);
      for (let index = 0; index < 5; index++) {
        const now = (index + 1) * interval;
        tick(now);
        expect(container.textContent).toHaveLength(1 + Math.ceil(100 * (now - 3) / 180));
      }
    },
  );

  it("advances even when the frame timestamp trails the commit clock", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="a" />);
    tick(4);
    rerender(<MarkdownContent streaming content="abcdef" />);
    tick(3);
    expect(container.textContent).toBe("ab");
  });

  it("adds overlapping ramps without restarting and expires each batch within its window", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content={"Intro\n\na"} />);
    const first = container.querySelector("p");
    const update = (length: number) =>
      rerender(<MarkdownContent streaming content={"Intro\n\na" + "x".repeat(length)} />);
    const count = () => container.querySelector("p:last-of-type")!.textContent!.length - 1;
    update(180);
    tick(90);
    expect(count()).toBe(90);
    update(270);
    expect(pending.size).toBe(1);
    tick(120);
    expect(count()).toBe(135);
    tick(180);
    expect(count()).toBe(225);
    tick(270);
    expect(count()).toBe(270);
    expect(container.querySelector("p")).toBe(first);
    expect(pending.size).toBe(0);
  });

  it("keeps an unfinished paragraph on its original clock across a block split", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="A" />);
    const first = "A" + "x".repeat(180);
    rerender(<MarkdownContent streaming content={first} />);
    tick(30);
    const p = container.querySelector("p")!;
    expect(p.textContent).toBe("A" + "x".repeat(30));
    rerender(<MarkdownContent streaming content={first + "\n\n" + "y".repeat(178)} />);
    expect(p.textContent).toHaveLength(31);
    tick(60);
    expect(p.textContent).toHaveLength(91);
    expect(container.querySelectorAll("p")).toHaveLength(1);
    tick(120);
    expect(p.textContent).toBe(first);
    expect(container.querySelectorAll("p")[1]?.textContent).toBe("y".repeat(28));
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
      paragraph.slice(0, Math.ceil((paragraph.length + 2) * 20 / 180) - 2),
    );
    tick(180);
    expect(container.textContent).toBe("Intro" + paragraph);
    update("Different intro\n\nReplacement");
    expect(container.textContent).toBe("Different introReplacement");
    expect(pending.size).toBe(0);
  });

  it("keeps CJK, combining marks, emoji and split UTF-16/CRLF deliveries intact", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="A" />);
    const update = (text: string) => rerender(<MarkdownContent streaming content={"A" + text} />);
    const clusters = ["你", "e\u0301", "👩🏽‍💻", "好", "🇨🇳"];
    const text = clusters.join("");
    const prefixes = clusters.map((_, i) => "A" + clusters.slice(0, i + 1).join(""));
    update(text);
    for (let now = 16; now < 200; now += 16) {
      tick(now);
      expect(prefixes).toContain(container.textContent);
    }
    update(text + "\uD83D");
    expect(pending.size).toBe(0);
    update(text + "😀\r");
    tick(400);
    expect(container.textContent).toBe("A" + text + "😀");
    update(text + "😀\r\nnext");
    tick(420);
    expect(container.textContent!.replace("\r\n", "\n")).not.toContain("\r");
    tick(600);
    expect(container.textContent!.replace("\r\n", "\n")).toBe("A" + text + "😀\nnext");
  });

  it("holds partial fence markers, mounts a neutral shell and paces code through close", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Intro" />);
    const update = (text: string) => rerender(<MarkdownContent streaming content={"Intro\n\n" + text} />);
    update("``");
    tick(100);
    expect(container.textContent).toBe("Intro");
    update("```t");
    tick(150);
    expect(screen.getByText("text")).toBeInTheDocument();
    expect(screen.queryByText("t")).toBeNull();
    fireEvent.click(screen.getByLabelText("Wrap lines"));
    const pre = container.querySelector("pre")!;
    const code = "**" + "x".repeat(100) + "**";
    const source = "```ts\n" + code;
    update(source);
    tick(170);
    expect(screen.getByText("ts")).toBeInTheDocument();
    expect(pre.textContent!.startsWith("**")).toBe(true);
    expect(pre.textContent!.length).toBeLessThan(20);
    update(source + "\n``");
    tick(340);
    expect(pre.textContent).toBe(code);
    update(source + "\n```\n\n" + "z".repeat(90));
    tick(370);
    expect(pre.textContent).toBe(code);
    expect(container.querySelectorAll("p")[1]?.textContent).toMatch(/^z{1,20}$/);
    tick(550);
    expect(pending.size).toBe(0);
    expect(container.querySelector("pre")).toBe(pre);
    rerender(<MarkdownContent content={"Intro\n\n" + source + "\n```\n\n" + "z".repeat(90)} />);
    expect(container.querySelector("pre")).toBe(pre);
    expect(screen.getByLabelText("Disable line wrap")).toHaveAttribute("aria-pressed", "true");
  });

  it("reveals complete spans and a table delimiter without partial autolinks or markers", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Start " />);
    const spans = "Start **hi** `code` [link](https://example.com/a_(b))";
    rerender(<MarkdownContent streaming content={spans + "\n\n| a | b |\n| --- | --- |\n| c | d |"} />);
    for (let now = 16; now <= 192; now += 16) {
      tick(now);
      expect(container.textContent).not.toMatch(/[*`\[\]-]|https/);
      const link = container.querySelector("a");
      if (link) expect(link).toHaveAttribute("href", "https://example.com/a_(b)");
    }
    expect(container.querySelector("strong")).toHaveTextContent("hi");
    expect(container.querySelector("code")).toHaveTextContent("code");
    expect(container.querySelector("td")).toHaveTextContent("c");
  });

  it("takes a complete fence header on the first tick and ignores prose syntax inside it", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content={"Intro\n\n"} />);
    const source = "Intro\n\n~~~~ts:file.ts\n[link](https://example.com)\n~~~\n~~~~\nDone";
    rerender(<MarkdownContent streaming content={source} />);
    tick(3);
    expect(screen.getByText("ts · file.ts")).toBeInTheDocument();
    const code = container.querySelector("pre code")!;
    expect(code.textContent).toBe("");
    tick(90);
    expect(code.textContent).toMatch(/^\[link\]\(h/);
    expect(container.querySelector("a")).toBeNull();
    tick(180);
    expect(code.textContent).toBe("[link](https://example.com)\n~~~");
    expect(screen.getByText("Done")).toBeInTheDocument();
  });

  it("bounds the wait for an unresolved suffix even while appends keep arriving", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Start " />);
    rerender(<MarkdownContent streaming content="Start **hi" />);
    tick(100);
    expect(container.textContent).toBe("Start");
    rerender(<MarkdownContent streaming content="Start **hi there" />);
    tick(180);
    expect(container.textContent).toContain("**hi");
  });

  it("holds a selected live answer until release and prioritizes authoritative changes", () => {
    const { tick, pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="Start" />);
    const update = (content: string) => rerender(<MarkdownContent streaming content={content} />);
    const select = () => {
      window.getSelection()!.selectAllChildren(container.querySelector("p")!);
      fireEvent(document, new Event("selectionchange"));
    };
    update("Start more");
    select();
    update("Start more text");
    tick(220);
    expect(container.textContent).toBe("Start");
    expect(pending.size).toBe(0);
    window.getSelection()!.removeAllRanges();
    fireEvent(document, new Event("selectionchange"));
    expect(container.textContent).toBe("Start more text");
    select();
    update("Replacement");
    expect(container.textContent).toBe("Replacement");
    select();
    rerender(<MarkdownContent content="Saved" />);
    expect(container.textContent).toBe("Saved");
  });

  it("flushes prefix snapshots and unpaced text while retaining the streaming shell", () => {
    const { pending } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="A" />);
    rerender(<MarkdownContent streaming content="A queued" />);
    expect(pending.size).toBe(1);
    rerender(<MarkdownContent streaming content="A queued snapshot" snapshotGen={1} />);
    expect(container.textContent).toBe("A queued snapshot");
    expect(pending.size).toBe(0);
    rerender(<MarkdownContent streaming content="A queued snapshot!" snapshotGen={1} />);
    expect(pending.size).toBe(1);
    rerender(<MarkdownContent streaming content="A queued snapshot!" snapshotGen={1} pace={false} />);
    expect(container.textContent).toBe("A queued snapshot!");
    expect(pending.size).toBe(0);
    rerender(<MarkdownContent streaming variant="commentary" content="Checking" />);
    rerender(<MarkdownContent streaming variant="commentary" content={"Checking\n\n```ts\ncode"} />);
    expect(container.querySelector("pre code")).toHaveTextContent("code");
    expect(container.querySelector(".harn-stream-caret")).toBeNull();
    expect(pending.size).toBe(0);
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
    tick(60);
    const tail = container.querySelector("ul:last-of-type li")!;
    expect(tail.textContent).toBe("a longer");
    tick(180);
    expect(tail.textContent).toBe(next);
  });

  it("paces ordinary lists and groups only confirmed siblings at their source offsets", () => {
    const { tick } = fakeFrames();
    const { container, rerender } = render(<MarkdownContent streaming content="- a" />);
    rerender(<MarkdownContent streaming content="- abcdefghij" />);
    tick(20);
    expect(container.querySelector("li")!.textContent).toBe("ab");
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
