export const MAX_MERGE_LEARNINGS = 6;
export const MAX_RECOMMENDED_LEARNING_RUNES = 600;

export const LEARNING_CATEGORIES = [
  "style",
  "discussion",
  "workflow",
  "engineering",
  "communication",
] as const;

export function isMergeableLearningStatus(status: string): boolean {
  return status === "candidate" || status === "active";
}

export function toggleMergeSelection(
  selected: string[],
  id: string,
  max = MAX_MERGE_LEARNINGS,
): string[] {
  if (selected.includes(id)) {
    return selected.filter((item) => item !== id);
  }
  if (selected.length >= max) {
    return selected;
  }
  return [...selected, id];
}

export function toggleOverlapSelection(
  selected: string[],
  cardId: string,
  overlapId: string,
  max = MAX_MERGE_LEARNINGS,
): string[] {
  if (selected.includes(overlapId)) {
    return selected.filter((item) => item !== overlapId);
  }
  const additions: string[] = [];
  if (!selected.includes(cardId)) {
    additions.push(cardId);
  }
  if (overlapId !== cardId) {
    additions.push(overlapId);
  }
  if (selected.length + additions.length > max) {
    return selected;
  }
  return [...selected, ...additions];
}

export function toggleCardOverlapGroup(
  selected: string[],
  cardId: string,
  mergeableOverlapIds: string[],
  max = MAX_MERGE_LEARNINGS,
): string[] {
  const group: string[] = [cardId];
  for (const id of mergeableOverlapIds) {
    if (!group.includes(id)) {
      group.push(id);
    }
  }
  const allSelected = group.every((id) => selected.includes(id));
  if (allSelected) {
    const groupSet = new Set(group);
    return selected.filter((id) => !groupSet.has(id));
  }
  const next = [...selected];
  for (const id of group) {
    if (next.length >= max) {
      break;
    }
    if (!next.includes(id)) {
      next.push(id);
    }
  }
  return next;
}

export function parseLanguageInput(raw: string): string[] {
  const trimmed = raw.trim();
  if (!trimmed || trimmed.toLowerCase() === "none") {
    return [];
  }
  return trimmed
    .split(",")
    .map((part) => part.trim())
    .filter(Boolean);
}

export function deletedSourceIdsOnApply(sourceIds: string[], targetId: string): string[] {
  const trimmedTarget = targetId.trim();
  return sourceIds.filter((id) => id !== trimmedTarget);
}

export function countUnicodeChars(text: string): number {
  return Array.from(text.trim()).length;
}
