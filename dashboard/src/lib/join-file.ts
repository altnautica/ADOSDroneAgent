import { mintJoinFile } from "@ados/web-shared/api/fleet-links.ts";

/** The name a drone looks for on its boot partition. */
export const JOIN_FILE_NAME = "ados-join.json";

/** Mint a join file and hand it straight to the browser's downloads. The file
 *  holds the hotspot passphrase and the join token, so nothing of it is
 *  returned or kept. */
export async function downloadNewJoinFile(): Promise<void> {
  const body = JSON.stringify(await mintJoinFile(), null, 2);
  const url = URL.createObjectURL(new Blob([body, "\n"], { type: "application/json" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = JOIN_FILE_NAME;
  a.click();
  URL.revokeObjectURL(url);
}
