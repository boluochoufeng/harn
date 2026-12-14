import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { expect, it } from "vitest";
import App from "@/App";
import { MockTransport } from "@/rpc";

it("queues follow-ups from the keyboard, edits the FIFO and keeps stopped messages paused", async () => {
  const transport = new MockTransport({ streamDelayMs: 60000 });
  const { unmount } = render(<App transport={transport} />);
  const button = (name: string) => screen.getByRole("button", { name });
  fireEvent.click(await screen.findByText(/CLI Spec sync/i));
  const composer = await screen.findByPlaceholderText(/Ask Antigravity/i);
  fireEvent.change(composer, { target: { value: "First turn" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  await screen.findByPlaceholderText(/Add another instruction/i);

  fireEvent.change(composer, { target: { value: "Review" } });
  fireEvent.compositionStart(composer);
  fireEvent.keyDown(composer, { key: "Enter" });
  fireEvent.compositionEnd(composer);
  fireEvent.keyDown(composer, { key: "Enter", repeat: true });
  fireEvent.keyDown(composer, { key: "Enter", shiftKey: true });
  expect(screen.queryByLabelText("Queued messages")).toBeNull();
  fireEvent.keyDown(composer, { key: "Enter" });
  await waitFor(() => expect(composer).toHaveValue(""));
  expect(button("Next after this turn · 1")).toHaveAttribute("aria-expanded", "false");
  const paste = Array.from({ length: 52 }, (_, index) => `Line ${index}`).join("\n");
  fireEvent.paste(composer, { clipboardData: { getData: () => paste } });
  fireEvent.change(composer, { target: { value: "Second" } });
  fireEvent.keyDown(composer, { key: "Enter", ctrlKey: true });
  await waitFor(() => expect(composer).toHaveValue(""));

  fireEvent.click(button("Next after this turn · 2"));
  fireEvent.click(button("Move queued message 2 up"));
  await waitFor(() => expect(button("Edit queued message 1")).toBeEnabled());
  fireEvent.click(button("Edit queued message 1"));
  const edit = screen.getByRole("textbox", { name: "Edit queued message" });
  expect(edit).toHaveValue("Second");
  expect(screen.getByText("Pasted 52 lines")).toBeVisible();
  fireEvent.change(edit, { target: { value: "Updated" } });
  fireEvent.click(button("Save"));
  await screen.findByText("Updated");
  fireEvent.click(button("Delete queued message 2"));
  await waitFor(() => expect(button("Pause queue")).toBeEnabled());
  fireEvent.click(button("Pause queue"));
  await waitFor(() => expect(button("Resume queue")).toBeEnabled());
  fireEvent.click(button("Resume queue"));
  await waitFor(() => expect(button("Pause queue")).toBeEnabled());
  fireEvent.click(button("Next after this turn · 1"));
  expect(button("Next after this turn · 1")).toHaveTextContent("Updated");

  fireEvent.click(button("Stop"));
  await screen.findByPlaceholderText(/Ask Antigravity/i);
  expect(button("Queue paused · 1")).toHaveTextContent("Updated");
  fireEvent.click(button("Resume queue"));
  await screen.findByPlaceholderText(/Add another instruction/i);
  expect(screen.queryByLabelText("Queued messages")).toBeNull();
  expect(screen.getAllByText("Updated")).toHaveLength(1);
  expect(screen.getByTitle("Inspect Pasted 52 lines")).toBeVisible();
  unmount();
});

it("preserves manual diff_note composer chips across queueing, editing, and dispatch without marking annotations sent", async () => {
  const transport = new MockTransport({ streamDelayMs: 60000 });
  const { container, unmount } = render(<App transport={transport} />);
  const button = (name: string | RegExp) => screen.getByRole("button", { name });

  fireEvent.click(await screen.findByText(/CLI Spec sync/i));
  const composer = await screen.findByPlaceholderText(/Ask Antigravity/i);

  // Start a running turn so the subsequent manual diff_note message enters the FIFO queue.
  fireEvent.change(composer, { target: { value: "Start active turn" } });
  fireEvent.keyDown(composer, { key: "Enter" });
  const queuedComposer = await screen.findByPlaceholderText(/Add another instruction/i);

  // Open Diff pane and switch to Against main (ws_chore_docs has committed README.md changes).
  fireEvent.click(button("Toggle Changes"));
  fireEvent.click(await screen.findByRole("button", { name: "Diff scope" }));
  fireEvent.click(screen.getByRole("menuitem", { name: /Against main/i }));
  const annotateBtns = await screen.findAllByRole("button", {
    name: /^Annotate .+ new line \d+$/i,
  });
  fireEvent.click(annotateBtns[0]!);
  const noteInput = await screen.findByPlaceholderText("Write Markdown review note...");
  fireEvent.change(noteInput, { target: { value: "Verify edge handling before merge." } });
  fireEvent.click(button("Save note"));
  await screen.findByText("Verify edge handling before merge.");

  // Attach open note manually as composer chip: annotation must stay open with NO View message backlink.
  fireEvent.click(button(/Send \d+ notes? to/i));
  fireEvent.click(button("Attach as composer chips"));
  expect(container.querySelector('[data-annotation-status="open"]')).not.toBeNull();
  expect(screen.queryByRole("button", { name: /View message/i })).toBeNull();

  // Queue the follow-up message carrying the manual diff_note chip.
  fireEvent.change(queuedComposer, { target: { value: "Queued diff follow-up" } });
  fireEvent.keyDown(queuedComposer, { key: "Enter" });
  await waitFor(() => expect(queuedComposer).toHaveValue(""));

  // Expand queue, edit body text, and save — chip metadata must survive editing.
  fireEvent.click(button("Next after this turn · 1"));
  await waitFor(() => expect(button("Edit queued message 1")).toBeEnabled());
  fireEvent.click(button("Edit queued message 1"));
  const editBox = screen.getByRole("textbox", { name: "Edit queued message" });
  expect(editBox).toHaveValue("Queued diff follow-up");
  fireEvent.change(editBox, { target: { value: "Edited queued diff follow-up" } });
  fireEvent.click(button("Save"));
  await screen.findByText("Edited queued diff follow-up");

  // Stop the active turn and resume the queue to dispatch the edited follow-up.
  fireEvent.click(button("Stop"));
  await screen.findByPlaceholderText(/Ask Antigravity/i);
  fireEvent.click(button("Resume queue"));
  await screen.findByPlaceholderText(/Add another instruction/i);

  // Dispatched user turn shows the edited text and structured diff_note attachment.
  expect(screen.getAllByText("Edited queued diff follow-up")).toHaveLength(1);
  const inspectBtn = screen.getByTitle(/^README\.md · README\.md:L\d+ \(new\)$/);
  fireEvent.click(inspectBtn);
  const openDiffBtn = await screen.findByRole("button", { name: "Open Diff" });
  expect(screen.getAllByText("Verify edge handling before merge.").length).toBeGreaterThanOrEqual(2);

  // Clicking Open Diff from the replayed manual attachment highlights the exact diff line.
  fireEvent.click(openDiffBtn);
  await waitFor(() => {
    expect(container.querySelectorAll('[data-diff-target-line="true"]').length).toBeGreaterThan(0);
  });

  // Manual attachment and dispatch never turn the annotation into `sent`.
  expect(container.querySelector('[data-annotation-status="open"]')).not.toBeNull();
  expect(screen.queryByRole("button", { name: /View message/i })).toBeNull();
  unmount();
});
