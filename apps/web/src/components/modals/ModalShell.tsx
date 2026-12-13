import { X } from "lucide-react";

export function ModalShell({
  title,
  maxWidth = "460px",
  onClose,
  children,
}: {
  title: string;
  maxWidth?: string;
  onClose: () => void;
  children: React.ReactNode;
}) {
  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label={title}
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ background: "var(--harn-scrim)" }}
    >
      <div
        className="flex w-full flex-col gap-3 rounded-[12px] p-4"
        style={{
          maxWidth,
          background: "var(--harn-canvas)",
          border: "1px solid var(--harn-border-strong)",
          boxShadow: "var(--harn-popover-shadow)",
        }}
      >
        <div className="flex items-center justify-between gap-2">
          <h2
            className="text-[15px] font-semibold tracking-[-0.015em]"
            style={{ color: "var(--harn-fg)" }}
          >
            {title}
          </h2>
          <button
            type="button"
            onClick={onClose}
            aria-label="Close modal"
            className="inline-flex h-6 w-6 cursor-pointer items-center justify-center rounded-[5px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <X size={14} />
          </button>
        </div>
        {children}
      </div>
    </div>
  );
}
