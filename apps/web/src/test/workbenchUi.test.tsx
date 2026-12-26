import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import App from "@/App";
import { MockTransport } from "@/rpc";

function expectWorkspaceBrief(branch: string) {
  const brief = screen.getByRole("region", { name: "Workspace brief" });
  expect(within(brief).getByRole("heading", { level: 1 })).toHaveTextContent("Let's build");
  expect(brief).toHaveTextContent(branch);
}

describe("Harn Native Client Workbench UI flows (v4 + Scheme A)", () => {
  it("renders seamless 3-pane native shell without Focus Bar pills, resolves FIFO approval, opens bottom-left quota popover, inline new thread, and SSH modal", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    render(<App transport={transport} />);

    await waitFor(() => {
      expect(screen.getByText(/Allow command execution\?/i)).toBeInTheDocument();
    });

    // Scheme A: no redundant Focus Bar navigation bar
    expect(screen.queryByRole("navigation", { name: "Focus Bar" })).not.toBeInTheDocument();

    // Clicking Allow once advances FIFO queue to the bottom-docked blocking clarification question
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }));
    await waitFor(() => {
      const dock = screen.getByRole("region", { name: "Blocking clarification question" });
      expect(within(dock).getByText("Clarification needed")).toBeInTheDocument();
    });
    expect(
      screen.queryByPlaceholderText("Resolve the pending decision above to continue..."),
    ).not.toBeInTheDocument();

    // Bottom-left Quota HUD opens upward popover and links straight to Settings -> Providers
    fireEvent.click(screen.getByRole("button", { name: /Codex · Work/i }));
    expect(screen.getByRole("dialog", { name: "Quota" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: /Manage providers/i }));
    expect(screen.getByRole("dialog", { name: "Settings" })).toBeInTheDocument();
    expect(screen.getByRole("region", { name: "Provider Qwen Code · Personal" })).toBeInTheDocument();
    expect(screen.getByText(/Open Qwen Code to sign in/i)).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close modal" }));

    // Environment "+" opens Add Project modal for Local
    fireEvent.click(screen.getByRole("button", { name: "Add project to Local" }));
    expect(screen.getByRole("dialog", { name: /Add project to Local/i })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close modal" }));

    // Dedicated SSH sidebar entry opens SSH Remote Hosts modal
    fireEvent.click(screen.getByRole("button", { name: /Connect SSH host/i }));
    expect(screen.getByRole("dialog", { name: /SSH Remote Hosts/i })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close modal" }));

    // Instant inline "+ New thread" opens left-aligned Workspace Brief with zero modal
    fireEvent.click(screen.getByRole("button", { name: "New thread tab" }));
    expectWorkspaceBrief("feat/auth");

    // Return to active thread tab, answer the docked clarification question, then test cross-driver model pick -> Hand Off modal
    fireEvent.click(screen.getByTitle(/OAuth PKCE \(right-click/i));
    const dock = screen.getByRole("region", { name: "Blocking clarification question" });
    fireEvent.click(within(dock).getByRole("button", { name: /Lazy on lookup/i }));
    fireEvent.click(within(dock).getByRole("button", { name: "Submit" }));
    await waitFor(() => {
      expect(screen.queryByRole("region", { name: "Blocking clarification question" })).not.toBeInTheDocument();
    });
    fireEvent.click(await screen.findByRole("button", { name: /gpt-5\.4/i }));
    fireEvent.click(screen.getByRole("button", { name: /Gemini 2\.5 Pro/i }));
    expect(screen.getByRole("dialog", { name: /Tab Hand Off/i })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Close modal" }));

    // Default startup: right panel is closed (calm 2-pane view)
    expect(screen.queryByLabelText("Contextual Panel")).not.toBeInTheDocument();

    // 1. Click "+" -> neutral side panel launcher -> click Terminal (single-pane pure header, zero tab strip)
    fireEvent.click(screen.getByRole("button", { name: "Open side panel" }));
    expect(screen.getByText("Open in side panel")).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Terminal" }));
    const termInput = screen.getByPlaceholderText("Run command...") as HTMLInputElement;
    fireEvent.change(termInput, { target: { value: "cargo check" } });
    expect(screen.queryByRole("tablist", { name: "Open side panels" })).not.toBeInTheDocument();

    // 2. Click "+" again -> does NOT destroy Terminal! Opens a second live pane alongside Terminal
    fireEvent.click(screen.getByRole("button", { name: "Open side panel" }));
    expect(screen.getByRole("tablist", { name: "Open side panels" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Preview" }));
    expect(screen.getByRole("button", { name: "Pick element" })).toBeInTheDocument();

    // 3. Switch back to Terminal tab -> typed input was preserved (zero destruction!)
    fireEvent.click(screen.getByRole("tab", { name: "Terminal" }));
    expect((screen.getByPlaceholderText("Run command...") as HTMLInputElement).value).toBe(
      "cargo check",
    );

    // 4. Hide side panel -> preserves live panes; Restore brings them back intact
    fireEvent.click(screen.getByRole("button", { name: "Hide panel" }));
    fireEvent.click(screen.getByRole("button", { name: "Restore side panel" }));
    expect((screen.getByPlaceholderText("Run command...") as HTMLInputElement).value).toBe(
      "cargo check",
    );

    // 5. Industry-standard icon-only context ring opens hover/click telemetry card
    fireEvent.click(screen.getByRole("button", { name: /Context window/i }));
    expect(screen.getByRole("tooltip", { name: "Context window details" })).toBeInTheDocument();

    transport.close();
  });

  it("preserves fixed sidebar spatial order after selecting a ready workspace and marking it read", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    render(<App transport={transport} />);

    await waitFor(() => {
      expect(screen.getByText(/CLI Spec sync/i)).toBeInTheDocument();
    });

    const readBranchOrder = () =>
      Array.from(
        document.querySelectorAll('aside[aria-label="Spatial Sidebar"] section button span.harn-mono.truncate'),
      )
        .map((el) => el.textContent?.split(" · ")[0])
        .filter((txt) => txt && txt !== "ssh:dev-box");

    const beforeOrder = readBranchOrder();
    expect(beforeOrder).toEqual([
      "main",
      "feat/auth",
      "fix/token",
      "chore/docs",
      "main",
      "feat/billing",
    ]);

    fireEvent.click(screen.getByText(/CLI Spec sync/i));

    await waitFor(() => {
      expect(screen.getByText(/Updated the README CLI section/i)).toBeInTheDocument();
    });

    const afterOrder = readBranchOrder();
    expect(afterOrder).toEqual(beforeOrder);
    transport.close();
  });

  it("uses the picked folder name and blocks worktree creation in a plain mock directory", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    render(<App transport={transport} />);
    fireEvent.click(await screen.findByRole("button", { name: "Add project to Local" }));
    expect(screen.queryByLabelText("Display name (optional)")).toBeNull();
    fireEvent.change(screen.getByLabelText("Project folder path"), { target: { value: "/tmp" } });
    fireEvent.click(
      within(screen.getByRole("dialog")).getByRole("button", { name: "Add project" }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "New isolated workspace in tmp" }));
    expect(await screen.findByText(/not a Git repository/)).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Create workspace" })).toBeDisabled();
    transport.close();
  });

  it("creates linked worktrees and resolves branch_in_use via standard workspace.create in Mock mode while keeping Mock remove menu", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    render(<App transport={transport} />);

    await waitFor(() => {
      expect(screen.getByText(/Allow command execution\?/i)).toBeInTheDocument();
    });

    expect(document.querySelector('[data-workspace-kind="project_folder"]')).toHaveTextContent(
      "Project folder",
    );
    expect(screen.getByRole("button", { name: "Remove project harn" })).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for harn" }));
    expect(screen.getByText("Removed with project")).toHaveAttribute("aria-disabled", "true");
    expect(screen.queryByRole("button", { name: "Remove workspace" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Workspace actions for feat/auth" }));
    expect(screen.getByRole("button", { name: "Create child worktree" })).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Remove workspace" })).toBeInTheDocument();

    fireEvent.click(screen.getByTitle(/New isolated workspace in harn/i));
    expect(within(screen.getByRole("dialog")).queryByRole("tab")).toBeNull();

    // Conflict with existing branch -> Jump to workspace
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "chore/docs" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Jump to chore/docs" })).toBeInTheDocument();
    });
    fireEvent.click(screen.getByRole("button", { name: "Jump to chore/docs" }));
    await waitFor(() => {
      expect(screen.getByText(/Updated the README CLI section/i)).toBeInTheDocument();
    });

    // Creating a fresh worktree switches to it with NewThreadCanvas Workspace Brief
    fireEvent.click(screen.getByTitle(/New isolated workspace in harn/i));
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "Create workspace" })).toBeEnabled(),
    );
    fireEvent.click(screen.getByRole("button", { name: "Advanced" }));
    fireEvent.change(screen.getByLabelText("New branch name (optional)"), {
      target: { value: "feat/mock-b2a" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Create workspace" }));
    await waitFor(() => {
      expectWorkspaceBrief("feat/mock-b2a");
    });

    transport.close();
  });

  it("renders standard Working tree / Against base scopes, Old/New dual-side notes, and omits checkpoint placeholders in Mock mode", async () => {
    const transport = new MockTransport({ streamDelayMs: 0 });
    render(<App transport={transport} />);

    await waitFor(() => {
      expect(screen.getByText(/Allow command execution\?/i)).toBeInTheDocument();
    });

    // Deferred checkpoint placeholder is removed from TimelineStream
    expect(screen.queryByRole("button", { name: /Restore checkpoint/i })).not.toBeInTheDocument();

    // Open Changes panel -> real scopes without "Last turn"
    fireEvent.click(screen.getByRole("button", { name: "Toggle Changes" }));
    const panel = within(screen.getByLabelText("Contextual Panel"));
    await waitFor(() => {
      expect(panel.getByText("crates/harn-daemon/src/rpc.rs")).toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "Diff scope" }));
    expect(screen.getByRole("menuitem", { name: "Working tree" })).toBeInTheDocument();
    expect(screen.getByRole("menuitem", { name: "Against main" })).toBeInTheDocument();
    expect(screen.queryByRole("menuitem", { name: "Last turn" })).not.toBeInTheDocument();

    // Switch to Against main -> renamed file appears
    fireEvent.click(screen.getByRole("menuitem", { name: "Against main" }));
    await waitFor(() => {
      expect(
        screen.getByText("crates/harn-daemon/src/legacy_auth.rs → crates/harn-daemon/src/auth_pkce.rs"),
      ).toBeInTheDocument();
    });

    // Create an Old-side note on a deleted line of the renamed file
    fireEvent.click(
      screen.getByRole("button", {
        name: "Annotate crates/harn-daemon/src/legacy_auth.rs old line 13",
      }),
    );
    fireEvent.change(screen.getByPlaceholderText("Write Markdown review note..."), {
      target: { value: "Double-check old empty verifier branch" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Save note" }));

    await waitFor(() => {
      expect(screen.getByText("Double-check old empty verifier branch")).toBeInTheDocument();
    });

    transport.close();
  });
});
