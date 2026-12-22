/** Whether a typed value cannot be written to a ranged setting: blank, not a
 *  number, or outside the range. A blank would otherwise be written as 0. */
export function draftOutsideRange(text: string, range: { min: number; max: number } | undefined): boolean {
  if (!range) return false;
  const v = text.trim() === "" ? NaN : Number(text);
  return !(v >= range.min && v <= range.max);
}

/** The edits still unsaved after a write that refused only `rejected`. */
export function draftsAfterPartialSave(drafts: ReadonlyMap<string, string>, rejected: readonly string[]): Map<string, string> {
  return new Map([...drafts].filter(([name]) => rejected.includes(name)));
}
