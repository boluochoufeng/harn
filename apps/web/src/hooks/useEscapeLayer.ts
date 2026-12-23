import { useEffect, useRef } from "react";

/**
 * Shared single-listener Escape dispatcher so only the topmost active UI layer
 * handles each Escape keypress (ties break LIFO by registration order).
 */
export const ESCAPE_LAYER_MODAL = 40;
export const ESCAPE_LAYER_POPOVER = 30;
export const ESCAPE_LAYER_SEARCH = 20;
export const ESCAPE_LAYER_GLOBAL = 10;

interface EscapeEntry {
  id: number;
  priority: number;
  order: number;
  onEscape: () => boolean | void;
}

const entries: EscapeEntry[] = [];
let nextId = 1;
let nextOrder = 1;
let listening = false;

function handleWindowKeyDown(event: KeyboardEvent) {
  if (event.key !== "Escape" || event.defaultPrevented || entries.length === 0) return;
  if (event.isComposing || event.keyCode === 229 || event.repeat) return;
  const sorted = [...entries].sort((a, b) => b.priority - a.priority || b.order - a.order);
  for (const entry of sorted) {
    const handled = entry.onEscape();
    if (handled !== false) {
      event.preventDefault();
      event.stopPropagation();
      return;
    }
  }
}

function syncListener() {
  if (typeof window === "undefined") return;
  if (entries.length > 0 && !listening) {
    window.addEventListener("keydown", handleWindowKeyDown);
    listening = true;
  } else if (entries.length === 0 && listening) {
    window.removeEventListener("keydown", handleWindowKeyDown);
    listening = false;
  }
}

export function useEscapeLayer(
  active: boolean,
  priority: number,
  onEscape: () => boolean | void,
): void {
  const cbRef = useRef(onEscape);
  cbRef.current = onEscape;

  useEffect(() => {
    if (!active) return;
    const entry: EscapeEntry = {
      id: nextId++,
      priority,
      order: nextOrder++,
      onEscape: () => cbRef.current(),
    };
    entries.push(entry);
    syncListener();
    return () => {
      const idx = entries.findIndex((e) => e.id === entry.id);
      if (idx !== -1) entries.splice(idx, 1);
      syncListener();
    };
  }, [active, priority]);
}
