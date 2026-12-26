import { useState } from "react";
import { FolderOpen, ChevronDown, ChevronRight } from "lucide-react";
import { DirectoryPicker } from "@/components/ui/DirectoryPicker";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

export function AddProjectModal({
  environmentId,
  onClose,
}: {
  environmentId: string;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const env = wb.environments.find((e) => e.id === environmentId);
  const [rootPath, setRootPath] = useState(
    wb.hasExtensions
      ? environmentId === "local"
        ? "/home/demo/Code/Rust/harn-tools"
        : "/srv/repos/payments-worker"
      : "",
  );
  const [name, setName] = useState("");
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [baseRef, setBaseRef] = useState("");
  const [pickerOpen, setPickerOpen] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isSubmitting) return;
    setError(null);
    if (!rootPath.trim()) {
      setError("Enter an existing absolute directory path on the harnd host.");
      return;
    }
    setPickerOpen(false);
    setIsSubmitting(true);
    try {
      await wb.addProject(environmentId, rootPath, name, baseRef);
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to add project");
    } finally {
      setIsSubmitting(false);
    }
  };

  return (
    <ModalShell
      title={`Add project to ${env?.label ?? environmentId}`}
      maxWidth={pickerOpen ? "540px" : "460px"}
      onClose={onClose}
    >
      <form onSubmit={(e) => void handleSubmit(e)} className="flex flex-col gap-3">
        <fieldset
          disabled={isSubmitting}
          className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0 disabled:opacity-70"
        >
          <div>
            <label
              htmlFor="add-project-root-path"
              className="mb-1 block text-[12px]"
              style={{ color: "var(--harn-fg-2)" }}
            >
              Project folder path
            </label>
            <div className="flex gap-2">
              <input
                id="add-project-root-path"
                type="text"
                value={rootPath}
                onChange={(e) => setRootPath(e.target.value)}
                placeholder="/absolute/path/to/project"
                className="harn-mono h-8 min-w-0 flex-1 rounded-[7px] px-2.5 text-[13px] outline-none"
                style={{
                  background: "var(--harn-elevated)",
                  border: "1px solid var(--harn-border-strong)",
                  color: "var(--harn-fg)",
                }}
              />
              <button
                type="button"
                onClick={() => setPickerOpen((open) => !open)}
                aria-expanded={pickerOpen}
                className="inline-flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-[7px] px-2.5 text-[12.5px] font-medium hover:bg-[var(--harn-hover)]"
                style={{
                  background: pickerOpen ? "var(--harn-hover)" : "var(--harn-elevated)",
                  border: "1px solid var(--harn-border-strong)",
                  color: "var(--harn-fg)",
                }}
              >
                <FolderOpen size={13} />
                <span>Browse</span>
              </button>
            </div>
            {pickerOpen && (
              <div className="mt-2">
                <DirectoryPicker
                  initialPath={rootPath}
                  onSelect={(selected) => {
                    setRootPath(selected);
                    setPickerOpen(false);
                    setError(null);
                  }}
                  onClose={() => setPickerOpen(false)}
                />
              </div>
            )}
            <div className="mt-1 text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              Must be an existing directory on the harnd host. Opens directly in the project
              directory; use <code className="harn-mono">+</code> anytime to start a new thread
              there or create an isolated Git worktree.
            </div>
          </div>

          <button
            type="button"
            aria-expanded={advancedOpen}
            onClick={() => setAdvancedOpen(!advancedOpen)}
            className="flex w-fit cursor-pointer items-center gap-1 text-[12.5px] font-medium text-[var(--harn-fg-2)]"
          >
            {advancedOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}Advanced
          </button>
          {advancedOpen && (
            <div className="grid grid-cols-[1fr_185px] gap-2.5">
              <div>
                <label
                  htmlFor="add-project-name"
                  className="mb-1 block text-[12px]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  Display name (optional)
                </label>
                <input
                  id="add-project-name"
                  type="text"
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="Defaults to folder name"
                  className="h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                  style={{
                    background: "var(--harn-elevated)",
                    border: "1px solid var(--harn-border-strong)",
                    color: "var(--harn-fg)",
                  }}
                />
              </div>
              <div>
                <label
                  htmlFor="add-project-base-ref"
                  className="mb-1 block text-[12px]"
                  style={{ color: "var(--harn-fg-2)" }}
                >
                  Base ref (optional)
                </label>
                <input
                  id="add-project-base-ref"
                  type="text"
                  value={baseRef}
                  onChange={(e) => setBaseRef(e.target.value)}
                  placeholder="Auto-detect (fallback: main)"
                  className="harn-mono h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
                  style={{
                    background: "var(--harn-elevated)",
                    border: "1px solid var(--harn-border-strong)",
                    color: "var(--harn-fg)",
                  }}
                />
              </div>
            </div>
          )}
        </fieldset>

        {error && (
          <div role="alert" className="text-[12px]" style={{ color: "var(--harn-error-fg)" }}>
            {error}
          </div>
        )}

        <div className="flex justify-end gap-2 pt-1">
          <button
            type="button"
            onClick={onClose}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] hover:bg-[var(--harn-hover)]"
            style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={isSubmitting}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium disabled:cursor-not-allowed disabled:opacity-60"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            {isSubmitting ? "Adding..." : "Add project"}
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
