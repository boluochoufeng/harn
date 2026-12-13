import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
  ArrowUp,
  Check,
  ChevronRight,
  Eye,
  EyeOff,
  Folder,
  FolderGit2,
  Home,
  Search,
  X,
} from "lucide-react";
import type { FsListDirResult } from "@/generated/protocol";
import { useWorkbench } from "@/state/workbenchStore";

interface PathBreadcrumb {
  label: string;
  path: string;
}

function buildBreadcrumbs(absPath: string): PathBreadcrumb[] {
  if (!absPath.startsWith("/")) {
    return [{ label: absPath, path: absPath }];
  }
  const crumbs: PathBreadcrumb[] = [{ label: "/", path: "/" }];
  const parts = absPath.split("/").filter(Boolean);
  let acc = "";
  for (const part of parts) {
    acc += `/${part}`;
    crumbs.push({ label: part, path: acc });
  }
  return crumbs;
}

export interface DirectoryPickerProps {
  initialPath?: string;
  onSelect: (path: string) => void;
  onClose: () => void;
}

export function DirectoryPicker({ initialPath, onSelect, onClose }: DirectoryPickerProps) {
  const { listDirectory } = useWorkbench();
  const [listing, setListing] = useState<FsListDirResult | null>(null);
  const [showHidden, setShowHidden] = useState(false);
  const [filter, setFilter] = useState("");
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const requestSeqRef = useRef(0);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const loadDirectory = useCallback(
    async (targetPath: string | null, includeHidden: boolean, fallbackToHome = false) => {
      const reqId = ++requestSeqRef.current;
      setLoading(true);
      setError(null);
      try {
        const result = await listDirectory({
          path: targetPath,
          show_hidden: includeHidden,
        });
        if (!mountedRef.current || requestSeqRef.current !== reqId) return;
        setListing(result);
        setFilter("");
      } catch (err) {
        if (!mountedRef.current || requestSeqRef.current !== reqId) return;
        if (fallbackToHome && targetPath !== null) {
          try {
            const fallback = await listDirectory({
              path: null,
              show_hidden: includeHidden,
            });
            if (!mountedRef.current || requestSeqRef.current !== reqId) return;
            setListing(fallback);
            setFilter("");
            return;
          } catch (fallbackErr) {
            if (!mountedRef.current || requestSeqRef.current !== reqId) return;
            setError(
              fallbackErr instanceof Error ? fallbackErr.message : "Failed to list directory",
            );
            return;
          }
        }
        setError(err instanceof Error ? err.message : "Failed to list directory");
      } finally {
        if (mountedRef.current && requestSeqRef.current === reqId) {
          setLoading(false);
        }
      }
    },
    [listDirectory],
  );

  const initialPathRef = useRef(initialPath);
  useEffect(() => {
    const startPath = initialPathRef.current?.trim() || null;
    void loadDirectory(startPath, false, Boolean(startPath));
  }, [loadDirectory]);

  const toggleHidden = () => {
    const next = !showHidden;
    setShowHidden(next);
    void loadDirectory(listing?.current_path ?? null, next, false);
  };

  const breadcrumbs = useMemo(
    () => (listing ? buildBreadcrumbs(listing.current_path) : []),
    [listing],
  );

  const visibleEntries = useMemo(() => {
    const entries = listing?.entries ?? [];
    const q = filter.trim().toLowerCase();
    if (!q) return entries;
    return entries.filter((entry) => entry.name.toLowerCase().includes(q));
  }, [listing, filter]);

  return (
    <div
      role="region"
      aria-label="Directory browser"
      className="flex flex-col overflow-hidden rounded-[8px]"
      style={{
        background: "var(--harn-elevated)",
        border: "1px solid var(--harn-border-strong)",
      }}
    >
      {/* Toolbar: Home / Up / Breadcrumbs / Hidden toggle / Close */}
      <div
        className="flex items-center gap-1 px-2 py-1.5"
        style={{ borderBottom: "1px solid var(--harn-border)" }}
      >
        <button
          type="button"
          onClick={() => void loadDirectory(null, showHidden)}
          aria-label="Go to home directory"
          title="Home directory (~)"
          className="inline-flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[5px] hover:bg-[var(--harn-hover)]"
          style={{ color: "var(--harn-fg-2)" }}
        >
          <Home size={13} />
        </button>

        <button
          type="button"
          disabled={!listing?.parent_path || loading}
          onClick={() => listing?.parent_path && void loadDirectory(listing.parent_path, showHidden)}
          aria-label="Parent directory"
          title="Parent directory"
          className="inline-flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[5px] hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-40"
          style={{ color: "var(--harn-fg-2)" }}
        >
          <ArrowUp size={13} />
        </button>

        <div className="harn-scroll flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto whitespace-nowrap px-1 text-[11.5px]">
          {breadcrumbs.map((crumb, idx) => {
            const isLast = idx === breadcrumbs.length - 1;
            return (
              <span key={crumb.path} className="inline-flex shrink-0 items-center gap-0.5">
                {idx > 0 && (
                  <ChevronRight
                    size={11}
                    aria-hidden="true"
                    style={{ color: "var(--harn-fg-muted)" }}
                  />
                )}
                <button
                  type="button"
                  onClick={() => !isLast && void loadDirectory(crumb.path, showHidden)}
                  className={`harn-mono rounded-[4px] px-1 py-0.5 ${
                    isLast ? "cursor-default font-medium" : "cursor-pointer hover:bg-[var(--harn-hover)]"
                  }`}
                  style={{ color: isLast ? "var(--harn-fg)" : "var(--harn-fg-2)" }}
                >
                  {crumb.label}
                </button>
              </span>
            );
          })}
        </div>

        <button
          type="button"
          onClick={toggleHidden}
          aria-label="Toggle hidden folders"
          aria-pressed={showHidden}
          title={showHidden ? "Hide hidden folders" : "Show hidden folders"}
          className="inline-flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[5px] hover:bg-[var(--harn-hover)]"
          style={{ color: showHidden ? "var(--harn-fg)" : "var(--harn-fg-muted)" }}
        >
          {showHidden ? <Eye size={13} /> : <EyeOff size={13} />}
        </button>

        <button
          type="button"
          onClick={onClose}
          aria-label="Close directory browser"
          title="Close browser"
          className="inline-flex h-6 w-6 shrink-0 cursor-pointer items-center justify-center rounded-[5px] hover:bg-[var(--harn-hover)]"
          style={{ color: "var(--harn-fg-muted)" }}
        >
          <X size={13} />
        </button>
      </div>

      {/* Filter input */}
      <div
        className="flex items-center gap-1.5 px-2.5 py-1.5"
        style={{ borderBottom: "1px solid var(--harn-border)" }}
      >
        <Search size={12} style={{ color: "var(--harn-fg-muted)" }} aria-hidden="true" />
        <input
          type="text"
          value={filter}
          onChange={(e) => setFilter(e.target.value)}
          aria-label="Filter folders"
          placeholder="Filter folders..."
          className="w-full bg-transparent text-[12px] outline-none"
          style={{ color: "var(--harn-fg)" }}
        />
      </div>

      {/* Directory list */}
      <div className="harn-scroll flex max-h-[200px] min-h-[120px] flex-col overflow-y-auto p-1">
        {error ? (
          <div className="flex flex-col items-start gap-2 p-2.5 text-[12px]">
            <div style={{ color: "var(--harn-error-fg)" }}>{error}</div>
            <button
              type="button"
              onClick={() => void loadDirectory(null, showHidden)}
              className="cursor-pointer rounded-[5px] px-2 py-1 text-[11.5px] font-medium hover:bg-[var(--harn-hover)]"
              style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
            >
              Go to home directory
            </button>
          </div>
        ) : loading && !listing ? (
          <div className="px-2.5 py-6 text-center text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
            Loading folders...
          </div>
        ) : visibleEntries.length === 0 ? (
          <div className="px-2.5 py-6 text-center text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
            {filter.trim() ? "No matching folders" : "No subdirectories"}
          </div>
        ) : (
          visibleEntries.map((entry) => (
            <div
              key={entry.path}
              className="group flex items-center justify-between gap-2 rounded-[6px] px-2 py-1 hover:bg-[var(--harn-hover)]"
            >
              <button
                type="button"
                onClick={() => void loadDirectory(entry.path, showHidden)}
                className="flex min-w-0 flex-1 cursor-pointer items-center gap-2 text-left text-[12.5px]"
                style={{ color: "var(--harn-fg)" }}
              >
                {entry.is_git_repo ? (
                  <FolderGit2
                    size={14}
                    className="shrink-0"
                    style={{ color: "var(--harn-ready-fg)" }}
                    aria-hidden="true"
                  />
                ) : (
                  <Folder
                    size={14}
                    className="shrink-0"
                    style={{ color: "var(--harn-fg-muted)" }}
                    aria-hidden="true"
                  />
                )}
                <span className="truncate">{entry.name}</span>
              </button>

              <button
                type="button"
                onClick={() => onSelect(entry.path)}
                aria-label={`Select ${entry.name}`}
                className="shrink-0 cursor-pointer rounded-[5px] px-2 py-0.5 text-[11px] font-medium opacity-75 transition-opacity group-hover:opacity-100 hover:bg-[var(--harn-canvas)]"
                style={{
                  border: "1px solid var(--harn-border-strong)",
                  color: "var(--harn-fg)",
                }}
              >
                Select
              </button>
            </div>
          ))
        )}
      </div>

      {listing?.truncated && (
        <div
          className="px-2.5 py-1 text-[11px]"
          style={{
            borderTop: "1px solid var(--harn-border)",
            color: "var(--harn-fg-muted)",
          }}
        >
          Showing first {listing.entries.length} folders. Type a more specific path above to jump
          directly.
        </div>
      )}

      {/* Footer: current folder summary + Use this folder */}
      <div
        className="flex items-center justify-between gap-2 px-2.5 py-2"
        style={{
          background: "var(--harn-canvas)",
          borderTop: "1px solid var(--harn-border)",
        }}
      >
        <div className="flex min-w-0 items-center gap-1.5">
          {listing?.is_git_repo && (
            <FolderGit2
              size={13}
              className="shrink-0"
              style={{ color: "var(--harn-ready-fg)" }}
              aria-hidden="true"
            />
          )}
          <span
            className="harn-mono truncate text-[11.5px]"
            style={{ color: "var(--harn-fg-2)" }}
            title={listing?.current_path ?? ""}
          >
            {listing?.current_path ?? ""}
          </span>
        </div>

        <button
          type="button"
          disabled={!listing}
          onClick={() => listing && onSelect(listing.current_path)}
          className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2.5 text-[11.5px] font-medium disabled:cursor-not-allowed disabled:opacity-50"
          style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
        >
          <Check size={11} />
          <span>Use this folder</span>
        </button>
      </div>
    </div>
  );
}
