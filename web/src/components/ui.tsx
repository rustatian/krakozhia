export const btnBase =
  "inline-flex items-center justify-center gap-1.5 rounded-md font-medium transition-colors duration-150 disabled:opacity-45 disabled:pointer-events-none select-none";

export const btnPrimary = `${btnBase} px-3 py-1.5 text-[13px] bg-zinc-950 text-zinc-50 hover:bg-zinc-800 dark:bg-zinc-50 dark:text-zinc-950 dark:hover:bg-zinc-200`;

export const btnPrimarySm = `${btnBase} px-2.5 py-1 text-xs bg-zinc-950 text-zinc-50 hover:bg-zinc-800 dark:bg-zinc-50 dark:text-zinc-950 dark:hover:bg-zinc-200`;

export const btnSecondary = `${btnBase} px-3 py-1.5 text-[13px] bg-[var(--bg-elevated)] text-[var(--text-primary)] border border-[var(--border-subtle)] hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]`;

export const btnSecondarySm = `${btnBase} px-2.5 py-1 text-xs bg-[var(--bg-elevated)] text-[var(--text-primary)] border border-[var(--border-subtle)] hover:border-[var(--border-strong)] hover:bg-[var(--bg-hover)]`;

export const btnGhost = `${btnBase} px-2.5 py-1.5 text-[13px] text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-elevated)]`;

export const btnGhostSm = `${btnBase} px-2 py-1 text-xs text-[var(--text-secondary)] hover:text-[var(--text-primary)] hover:bg-[var(--bg-elevated)]`;

export const btnEmeraldSm = `${btnBase} px-2.5 py-1 text-xs bg-[var(--accent-emerald-bg)] text-[var(--accent-emerald-text)] border border-[var(--accent-emerald-border)] hover:bg-[var(--accent-emerald)] hover:text-zinc-950`;

export const btnDangerSm = `${btnBase} px-2.5 py-1 text-xs bg-[var(--accent-rose-bg)] text-[var(--accent-rose-text)] border border-[var(--accent-rose-border)] hover:bg-rose-600 hover:text-white`;

export const inputCls =
  "h-8 rounded-md bg-[var(--bg-canvas)] border border-[var(--border-subtle)] px-2.5 text-[13px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--border-strong)] focus:outline-none transition-colors duration-150";

export const textareaCls =
  "w-full rounded-md bg-[var(--bg-canvas)] border border-[var(--border-subtle)] px-3 py-2 text-[13px] text-[var(--text-primary)] placeholder:text-[var(--text-muted)] focus:border-[var(--border-strong)] focus:outline-none transition-colors duration-150 resize-y";

export const selectCls =
  "h-8 rounded-md bg-[var(--bg-canvas)] border border-[var(--border-subtle)] px-2.5 text-[13px] text-[var(--text-primary)] focus:border-[var(--border-strong)] focus:outline-none transition-colors duration-150";

export const segmentedWrap =
  "inline-flex items-center rounded-md border border-[var(--border-subtle)] bg-[var(--bg-surface)] p-0.5";

export function segmentedItem(active: boolean): string {
  return [
    "px-2.5 py-1 rounded-[5px] text-xs font-medium transition-colors duration-150",
    active
      ? "bg-[var(--bg-elevated)] text-[var(--text-primary)] shadow-xs"
      : "text-[var(--text-secondary)] hover:text-[var(--text-primary)]",
  ].join(" ");
}

export type SemanticTone = "neutral" | "emerald" | "rose" | "amber" | "sky" | "violet";

export function tonePill(tone: SemanticTone): string {
  const base =
    "inline-flex items-center gap-1 rounded-md px-1.5 py-0.5 text-[11px] font-medium border leading-tight";
  switch (tone) {
    case "emerald":
      return `${base} bg-[var(--accent-emerald-bg)] text-[var(--accent-emerald-text)] border-[var(--accent-emerald-border)]`;
    case "rose":
      return `${base} bg-[var(--accent-rose-bg)] text-[var(--accent-rose-text)] border-[var(--accent-rose-border)]`;
    case "amber":
      return `${base} bg-[var(--accent-amber-bg)] text-[var(--accent-amber-text)] border-[var(--accent-amber-border)]`;
    case "sky":
      return `${base} bg-[var(--accent-sky-bg)] text-[var(--accent-sky-text)] border-[var(--accent-sky-border)]`;
    case "violet":
      return `${base} bg-[var(--accent-violet-bg)] text-[var(--accent-violet-text)] border-[var(--accent-violet-border)]`;
    default:
      return `${base} bg-[var(--bg-elevated)] text-[var(--text-secondary)] border-[var(--border-subtle)]`;
  }
}

export function severityTone(severity: string): SemanticTone {
  switch (severity) {
    case "critical":
    case "high":
      return "rose";
    case "medium":
      return "amber";
    default:
      return "neutral";
  }
}

export function reviewerTone(reviewer: string): SemanticTone {
  if (reviewer === "agy") {
    return "sky";
  }
  if (reviewer === "codex") {
    return "violet";
  }
  return "neutral";
}

export function categoryTone(category: string): SemanticTone {
  switch (category) {
    case "security":
    case "data_loss":
      return "rose";
    case "simplification":
      return "emerald";
    case "dead_test":
      return "amber";
    case "concurrency":
    case "performance":
      return "sky";
    default:
      return "neutral";
  }
}

export function formatCategoryLabel(category: string): string {
  switch (category) {
    case "dead_test":
      return "dead test";
    case "data_loss":
      return "data loss";
    default:
      return category;
  }
}

export function isSafeHttpURL(raw: string): boolean {
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "http:" || parsed.protocol === "https:";
  } catch {
    return false;
  }
}
