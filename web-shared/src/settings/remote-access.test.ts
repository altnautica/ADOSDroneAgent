import { describe, expect, it } from "vitest";

import type { TailscaleStatus } from "../agent-api.generated";
import { remoteSummaryView, tailscaleCardState, tunnelTokenBody, viaTailnet } from "./remote-access";

function status(p: Partial<TailscaleStatus>): TailscaleStatus {
  return {
    schema: 1,
    installed: true,
    version: "1.90.0",
    backend_state: "Running",
    auth_url: null,
    dns_name: "drone-1.example-tailnet.ts.net",
    tailnet: "example-tailnet.ts.net",
    ips: ["100.64.0.1"],
    https_available: true,
    serve: { enabled: false, url: null, mode: null },
    install_job: null,
    updated_at_ms: 0,
    ...p,
  };
}

describe("tailscaleCardState", () => {
  it("offers the install while Tailscale is absent and shows a failed install's log", () => {
    expect(tailscaleCardState(status({ installed: false }))).toEqual({ kind: "absent" });
    expect(
      tailscaleCardState(status({ installed: false, install_job: { state: "failed", log_tail: ["E: no curl"] } })),
    ).toEqual({ kind: "install_failed", logTail: ["E: no curl"] });
  });

  it("shows a running install even before the binary appears", () => {
    const s = status({ installed: false, install_job: { state: "running", log_tail: ["fetching"] } });
    expect(tailscaleCardState(s)).toEqual({ kind: "installing", logTail: ["fetching"] });
  });

  it("asks to connect for every logged-out backend state", () => {
    for (const backend_state of ["NeedsLogin", "Stopped", "NoState", null]) {
      expect(tailscaleCardState(status({ backend_state })).kind).toBe("disconnected");
    }
    expect(tailscaleCardState(status({ backend_state: "NeedsMachineAuth" })).kind).toBe("waiting_approval");
  });

  it("does not offer to publish until the tailnet has HTTPS certificates", () => {
    expect(tailscaleCardState(status({ https_available: false })).kind).toBe("https_off");
    expect(tailscaleCardState(status({})).kind).toBe("ready");
  });

  it("names the published address, falling back to the node's DNS name", () => {
    expect(tailscaleCardState(status({ serve: { enabled: true, url: null, mode: "proxy-protocol" } }))).toEqual({
      kind: "published",
      url: "https://drone-1.example-tailnet.ts.net",
    });
  });
});

describe("viaTailnet", () => {
  it("recognises tailnet names and addresses only", () => {
    expect(viaTailnet("drone-1.example-tailnet.ts.net")).toBe(true);
    expect(viaTailnet("100.64.0.1")).toBe(true);
    expect(viaTailnet("100.127.255.254")).toBe(true);
    expect(viaTailnet("100.128.0.1")).toBe(false);
    expect(viaTailnet("192.168.1.50")).toBe(false);
    expect(viaTailnet("drone.local")).toBe(false);
  });
});

describe("remoteSummaryView", () => {
  it("prefers Tailscale, then a Cloudflare tunnel, else off", () => {
    const cf = { enabled: true };
    expect(remoteSummaryView({ tailscale: { state: "running", url: null }, cloudflare: cf })?.kind).toBe("tailscale");
    expect(remoteSummaryView({ tailscale: { state: "absent", url: null }, cloudflare: cf })?.kind).toBe("cloudflare");
    expect(remoteSummaryView({ tailscale: { state: "absent", url: null }, cloudflare: { enabled: false } })?.kind).toBe("off");
    expect(remoteSummaryView(undefined)).toBeNull();
  });
});

describe("tunnelTokenBody", () => {
  it("trims the token and refuses an empty one, so the slide stays disabled", () => {
    expect(tunnelTokenBody("   ")).toBeNull();
    expect(tunnelTokenBody(" abc ")).toEqual({ token_or_script: "abc" });
  });
});
