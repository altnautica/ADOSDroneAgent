import type { InviteNetwork } from "@ados/web-shared/agent-api.generated.ts";
import { mintJoinFile } from "@ados/web-shared/api/fleet-links.ts";

/** The name a drone looks for on its boot partition. */
export const JOIN_FILE_NAME = "ados-join.json";

/** Mint a join file and hand it straight to the browser's downloads. The file
 *  holds the Wi-Fi passphrase and the join token, so only the Wi-Fi name in it
 *  is returned. Without a `network` the station picks one. */
export async function downloadNewJoinFile(network?: InviteNetwork): Promise<string> {
  const file = await mintJoinFile(network);
  const body = JSON.stringify(file, null, 2);
  const url = URL.createObjectURL(new Blob([body, "\n"], { type: "application/json" }));
  const a = document.createElement("a");
  a.href = url;
  a.download = JOIN_FILE_NAME;
  a.click();
  URL.revokeObjectURL(url);
  return file.ssid;
}
