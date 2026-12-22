import type { TFunction } from "i18next";
import { describe, expect, it } from "vitest";

import { failureText, installStatusKey, installStatusTone, parseInstalls } from "./plugin-catalog";

describe("extension install status", () => {
  it("maps every host status to a label key, never the raw word", () => {
    for (const s of ["installed", "enabled", "running", "disabled", "failed", "incompatible"]) {
      expect(installStatusKey(s)).toBe(`extensions.status.${s}`);
    }
    expect(installStatusKey("WEIRD")).toBe("extensions.status.unknown");
    expect(installStatusKey(null)).toBe("extensions.status.unknown");
  });

  it("tones a failed start as an error, unlike a disabled one", () => {
    expect(installStatusTone("failed")).toBe("err");
    expect(installStatusTone("incompatible")).toBe("warn");
    expect(installStatusTone("disabled")).toBe("muted");
  });

  it("carries the failure reason", () => {
    const [row] = parseInstalls({ installs: [{ plugin_id: "a", status: "failed", failure_reason: "crashed on start" }] });
    expect(row.failureReason).toBe("crashed on start");
  });

  it("says why the host stopped it in words, never by its code", () => {
    const t = ((key: string, opts?: Record<string, unknown>) =>
      opts ? `${key}:${JSON.stringify(opts)}` : key) as unknown as TFunction;
    expect(failureText(null, t)).toBeNull();
    expect(failureText("tampered: agent/py/x.py digest mismatch", t)).toBe("extensions.failure.tampered");
    expect(failureText("signer_revoked", t)).toBe("extensions.failure.signerRevoked");
    expect(failureText("archive_revoked", t)).toBe("extensions.failure.archiveRevoked");
    expect(failureText("exit 3", t)).toBe('extensions.failure.other:{"reason":"exit 3"}');
  });
});
