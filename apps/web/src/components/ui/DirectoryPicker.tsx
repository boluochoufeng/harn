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
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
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
      const isCurrent = () => mountedRef.current && requestSeqRef.current === reqId;
      const list = (path: string | null) => listDirectory({ path, show_hidden: includeHidden });

      setSelectedPath(null);
      setLoading(true);
      setError(null);
      try {
        const result = await list(targetPath).catch((err: unknown) => {
          if (!fallbackToHome || targetPath === null || !isCurrent()) throw err;
          return list(null);
        });
        if (!isCurrent()) return;
        setListing(result);
        setFilter("");
      } catch (err) {
        if (!isCurrent()) return;
        setError(err instanceof Error ? err.message : "Failed to list directory");
      } finally {
        if (isCurrent()) setLoading(false);
      }
    },
    [listDirectory],
  );

  const initialPathRef = useRef(initialPath);
  useEffect(() => {
    const startPath = initialPathRef.current?.trim() ? initialPathRef.current : null;
    void loadDirectory(startPath, false, Boolean(startPath));
  }, [loadDirectory]);

  const toggleHidden = () => {
    const next = !showHidden;
    setShowHidden(next);
    void loadDirectory(listing?.current_path ?? null, next);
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
  const selected = visibleEntries.find((entry) => entry.path === selectedPath);
  const targetPath = selected?.path ?? listing?.current_path;
  const targetIsGitRepo = selected?.is_git_repo ?? listing?.is_git_repo;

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
                {isLast ? (
                  <span
                    aria-current="location"
                    className="harn-mono rounded-[4px] px-1 py-0.5 font-medium"
                    style={{ color: "var(--harn-fg)" }}
                  >
                    {crumb.label}
                  </span>
                ) : (
                  <button
                    type="button"
                    onClick={() => void loadDirectory(crumb.path, showHidden)}
                    className="harn-mono cursor-pointer rounded-[4px] px-1 py-0.5 hover:bg-[var(--harn-hover)]"
                    style={{ color: "var(--harn-fg-2)" }}
                  >
                    {crumb.label}
                  </button>
                )}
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
          onChange={(event) => {
            const next = event.target.value;
            setFilter(next);
            if (selectedPath && !selected?.name.toLowerCase().includes(next.trim().toLowerCase())) {
              setSelectedPath(null);
            }
          }}
          aria-label="Filter folders"
          placeholder="Filter folders..."
          className="w-full bg-transparent text-[12px] outline-none"
          style={{ color: "var(--harn-fg)" }}
        />
      </div>

      {/* Directory list */}
      <div
        data-testid="directory-list"
        onClick={(event) => {
          if (event.target === event.currentTarget && !loading) setSelectedPath(null);
        }}
        className="harn-scroll flex max-h-[200px] min-h-[120px] flex-col overflow-y-auto p-1"
      >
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
          visibleEntries.map((entry) => {
            const isSelected = entry === selected;
            const FolderIcon = entry.is_git_repo ? FolderGit2 : Folder;
            return (
              <div
                key={entry.path}
                className={`group flex h-7 shrink-0 items-center rounded-[6px] ${
                  isSelected ? "bg-[var(--harn-active)]" : "hover:bg-[var(--harn-hover)]"
                }`}
              >
                <button
                  type="button"
                  disabled={loading}
                  aria-pressed={isSelected}
                  onClick={() => setSelectedPath(entry.path)}
                  onDoubleClick={() => void loadDirectory(entry.path, showHidden)}
                  className={`flex h-full min-w-0 flex-1 cursor-pointer items-center gap-2 px-2 text-left text-[12.5px] ${
                    isSelected ? "font-medium" : ""
                  }`}
                  style={{ color: "var(--harn-fg)" }}
                >
                  <FolderIcon
                    size={14}
                    className="shrink-0"
                    style={{ color: entry.is_git_repo ? "var(--harn-ready-fg)" : "var(--harn-fg-muted)" }}
                    aria-hidden="true"
                  />
                  <span className="truncate">{entry.name}</span>
                </button>
                <button
                  type="button"
                  disabled={loading}
                  aria-label={`Open ${entry.name}`}
                  onClick={(event) => {
                    event.stopPropagation();
                    void loadDirectory(entry.path, showHidden);
                  }}
                  className={`flex h-full w-7 shrink-0 cursor-pointer items-center justify-center transition-opacity ${
                    isSelected ? "opacity-75" : "opacity-0 group-hover:opacity-75 group-focus-within:opacity-75"
                  }`}
                  style={{ color: "var(--harn-fg-muted)" }}
                >
                  <ChevronRight size={13} aria-hidden="true" />
                </button>
              </div>
            );
          })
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

      <div
        className="flex items-center justify-between gap-2 px-2.5 py-2"
        style={{
          background: "var(--harn-canvas)",
          borderTop: "1px solid var(--harn-border)",
        }}
      >
        <div className="flex min-w-0 items-center gap-1.5">
          {targetIsGitRepo && (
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
            title={targetPath ?? ""}
          >
            {targetPath ?? ""}
          </span>
          {selected && (
            <button
              type="button"
              aria-label="Clear selection"
              title="Clear selection"
              disabled={loading}
              onClick={() => setSelectedPath(null)}
              className="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded-[4px] hover:bg-[var(--harn-hover)] disabled:opacity-40"
              style={{ color: "var(--harn-fg-muted)" }}
            >
              <X size={12} aria-hidden="true" />
            </button>
          )}
        </div>

        <button
          type="button"
          disabled={loading || !targetPath}
          onClick={() => targetPath && onSelect(targetPath)}
          className="inline-flex h-6 shrink-0 cursor-pointer items-center gap-1 rounded-[5px] px-2.5 text-[11.5px] font-medium disabled:cursor-not-allowed disabled:opacity-50"
          style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
        >
          <Check size={11} />
          <span>{selected ? "Use selected" : "Use current folder"}</span>
        </button>
      </div>
    </div>
  );
}
