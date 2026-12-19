import { useEffect, useRef, type KeyboardEvent } from "react";
import { Check } from "lucide-react";
import { InlineCodeText } from "@/components/ui/InlineCodeText";
import type { QuestionItem } from "@/generated/protocol";
import {
  usesCompactOptionLayout,
  type QuestionAnswerDraft,
} from "./questionDraft";

function SelectionIndicator({
  multiple,
  selected,
}: {
  multiple: boolean;
  selected: boolean;
}) {
  if (multiple) {
    return (
      <span
        aria-hidden="true"
        className="mt-[2px] inline-flex h-[15px] w-[15px] shrink-0 items-center justify-center rounded-[4px] transition-[background-color,border-color] duration-150"
        style={{
          background: selected ? "var(--harn-decision)" : "transparent",
          border: `1.5px solid ${selected ? "var(--harn-decision)" : "var(--harn-border-strong)"}`,
          color: "#111215",
        }}
      >
        {selected && <Check size={11} strokeWidth={3} />}
      </span>
    );
  }

  return (
    <span
      aria-hidden="true"
      className="mt-[2px] inline-flex h-[15px] w-[15px] shrink-0 items-center justify-center rounded-full transition-[border-color] duration-150"
      style={{
        border: `1.5px solid ${selected ? "var(--harn-decision)" : "var(--harn-border-strong)"}`,
      }}
    >
      {selected && (
        <span
          className="h-[7px] w-[7px] rounded-full"
          style={{ background: "var(--harn-decision)" }}
        />
      )}
    </span>
  );
}

function isImeComposing(event: KeyboardEvent<HTMLInputElement>): boolean {
  return event.nativeEvent.isComposing || event.keyCode === 229;
}

export interface QuestionOptionListProps {
  question: QuestionItem;
  draft: QuestionAnswerDraft;
  promptId?: string;
  disabled: boolean;
  showShortcutHints: boolean;
  onSelectPreset: (label: string) => void;
  onToggleOther: () => void;
  onChangeOtherText: (text: string) => void;
  onInputEnter?: () => void;
  onInputModEnter?: () => void;
}

export function QuestionOptionList({
  question,
  draft,
  promptId,
  disabled,
  showShortcutHints,
  onSelectPreset,
  onToggleOther,
  onChangeOtherText,
  onInputEnter,
  onInputModEnter,
}: QuestionOptionListProps) {
  const otherInputRef = useRef<HTMLInputElement | null>(null);
  const focusOtherPendingRef = useRef(false);
  const options = question.options ?? [];

  useEffect(() => {
    if (draft.otherSelected && focusOtherPendingRef.current) {
      focusOtherPendingRef.current = false;
      otherInputRef.current?.focus();
    }
  }, [draft.otherSelected]);

  const handleInputKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (isImeComposing(event) || event.repeat) return;
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
      event.preventDefault();
      onInputModEnter?.();
      return;
    }
    if (event.key === "Enter" && !event.metaKey && !event.ctrlKey && !event.altKey) {
      event.preventDefault();
      onInputEnter?.();
    }
  };

  if (options.length === 0) {
    return (
      <input
        type={question.is_secret ? "password" : "text"}
        autoComplete="off"
        spellCheck={false}
        disabled={disabled}
        aria-labelledby={promptId}
        value={draft.otherText}
        onChange={(e) => onChangeOtherText(e.target.value)}
        onKeyDown={handleInputKeyDown}
        placeholder={question.is_secret ? "Enter secret value..." : "Enter your answer..."}
        className="h-9 w-full rounded-[8px] px-3 text-[13px] outline-none transition-[border-color] duration-150 focus:border-[var(--harn-decision-bd)] disabled:opacity-55"
        style={{
          background: "var(--harn-canvas)",
          border: "1px solid var(--harn-border-strong)",
          color: "var(--harn-fg)",
        }}
      />
    );
  }

  const compact = usesCompactOptionLayout(question);
  const otherShortcutIndex = options.length;

  return (
    <div role="group" aria-labelledby={promptId} className="flex flex-col gap-1.5">
      {question.allow_multiple && (
        <div className="text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
          Select all that apply
        </div>
      )}

      {compact ? (
        <div className="flex flex-wrap gap-2">
          {options.map((opt, idx) => {
            const selected = draft.selected.includes(opt.label);
            return (
              <button
                key={opt.label}
                type="button"
                data-question-option="true"
                disabled={disabled}
                aria-pressed={selected}
                onClick={() => onSelectPreset(opt.label)}
                className={`inline-flex cursor-pointer items-center gap-2 rounded-[8px] px-3 py-1.5 text-left text-[13px] font-medium transition-[background-color,border-color] duration-150 disabled:cursor-not-allowed disabled:opacity-55 ${
                  selected
                    ? "bg-[var(--harn-decision-bg)]"
                    : "bg-[var(--harn-canvas)] hover:bg-[var(--harn-hover)]"
                }`}
                style={{
                  border: `1px solid ${selected ? "var(--harn-decision-bd)" : "var(--harn-border-strong)"}`,
                  color: "var(--harn-fg)",
                }}
              >
                <SelectionIndicator multiple={question.allow_multiple} selected={selected} />
                <span>
                  <InlineCodeText text={opt.label} compact />
                </span>
                {showShortcutHints && idx < 9 && (
                  <span
                    className="harn-mono ml-0.5 text-[11px] tabular-nums"
                    style={{ color: "var(--harn-fg-muted)" }}
                    aria-hidden="true"
                  >
                    {idx + 1}
                  </span>
                )}
              </button>
            );
          })}
        </div>
      ) : (
        <div className="flex flex-col gap-1">
          {options.map((opt, idx) => {
            const selected = draft.selected.includes(opt.label);
            return (
              <button
                key={opt.label}
                type="button"
                data-question-option="true"
                disabled={disabled}
                aria-pressed={selected}
                onClick={() => onSelectPreset(opt.label)}
                className={`flex w-full cursor-pointer items-start gap-2.5 rounded-[8px] px-3 py-2 text-left transition-[background-color,border-color] duration-150 disabled:cursor-not-allowed disabled:opacity-55 ${
                  selected
                    ? "bg-[var(--harn-decision-bg)]"
                    : "bg-transparent hover:bg-[var(--harn-hover)]"
                }`}
                style={{
                  border: `1px solid ${selected ? "var(--harn-decision-bd)" : "var(--harn-border)"}`,
                  color: "var(--harn-fg)",
                }}
              >
                <SelectionIndicator multiple={question.allow_multiple} selected={selected} />
                <span className="min-w-0 flex-1">
                  <span className="block text-[13px] font-medium leading-[18px]">
                    <InlineCodeText text={opt.label} compact />
                  </span>
                  {opt.description && (
                    <span
                      className="mt-0.5 block text-[12px] leading-[17px]"
                      style={{ color: "var(--harn-fg-2)" }}
                    >
                      <InlineCodeText text={opt.description} compact />
                    </span>
                  )}
                </span>
                {showShortcutHints && idx < 9 && (
                  <span
                    className="harn-mono mt-[1px] shrink-0 text-[11px] tabular-nums"
                    style={{ color: "var(--harn-fg-muted)" }}
                    aria-hidden="true"
                  >
                    {idx + 1}
                  </span>
                )}
              </button>
            );
          })}

          {question.allow_other && (
            <div
              className="flex w-full flex-col gap-2 rounded-[8px] transition-[background-color,border-color] duration-150"
              style={{
                background: draft.otherSelected ? "var(--harn-decision-bg)" : "transparent",
                border: `1px solid ${draft.otherSelected ? "var(--harn-decision-bd)" : "var(--harn-border)"}`,
              }}
            >
              <button
                type="button"
                data-question-option="true"
                disabled={disabled}
                aria-pressed={draft.otherSelected}
                onClick={() => {
                  const willActivate = question.allow_multiple ? !draft.otherSelected : true;
                  if (willActivate) {
                    if (draft.otherSelected) {
                      otherInputRef.current?.focus();
                    } else {
                      focusOtherPendingRef.current = true;
                    }
                  }
                  onToggleOther();
                }}
                className="flex w-full cursor-pointer items-start gap-2.5 rounded-[8px] px-3 py-2 text-left transition-[background-color] duration-150 hover:bg-[var(--harn-hover)] disabled:cursor-not-allowed disabled:opacity-55"
                style={{ color: "var(--harn-fg)" }}
              >
                <SelectionIndicator
                  multiple={question.allow_multiple}
                  selected={draft.otherSelected}
                />
                <span className="min-w-0 flex-1 text-[13px] font-medium leading-[18px]">
                  Other
                </span>
                {showShortcutHints && otherShortcutIndex < 9 && (
                  <span
                    className="harn-mono mt-[1px] shrink-0 text-[11px] tabular-nums"
                    style={{ color: "var(--harn-fg-muted)" }}
                    aria-hidden="true"
                  >
                    {otherShortcutIndex + 1}
                  </span>
                )}
              </button>

              {draft.otherSelected && (
                <div className="px-3 pb-2.5 pl-[37px]">
                  <input
                    ref={otherInputRef}
                    type={question.is_secret ? "password" : "text"}
                    autoComplete="off"
                    spellCheck={false}
                    disabled={disabled}
                    aria-label="Other answer"
                    value={draft.otherText}
                    onClick={(e) => e.stopPropagation()}
                    onChange={(e) => onChangeOtherText(e.target.value)}
                    onKeyDown={handleInputKeyDown}
                    placeholder={
                      question.is_secret ? "Enter secret value..." : "Type a custom answer..."
                    }
                    className="h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none transition-[border-color] duration-150 focus:border-[var(--harn-decision-bd)] disabled:opacity-55"
                    style={{
                      background: "var(--harn-canvas)",
                      border: "1px solid var(--harn-border-strong)",
                      color: "var(--harn-fg)",
                    }}
                  />
                </div>
              )}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
