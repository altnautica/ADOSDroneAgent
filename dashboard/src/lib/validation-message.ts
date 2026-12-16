// A form check that failed, in words. The schema's own message is English
// written for developers and names the wire path (`board_override: Invalid`);
// the operator reads which field is wrong and how to fix it.

import type { ParseKeys } from "i18next";

import i18n from "@ados/web-shared/i18n.ts";

const FIELD_KEYS: Record<string, ParseKeys> = {
  board_override: "settingsMore.validation.boardOverride",
};

export function issueMessage(issue: { path: ReadonlyArray<PropertyKey> }): string {
  const key = FIELD_KEYS[issue.path.map(String).join(".")];
  return i18n.t(key ?? "settingsMore.validation.invalid");
}
