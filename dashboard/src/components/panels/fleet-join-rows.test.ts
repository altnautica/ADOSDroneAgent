import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import "@ados/web-shared/i18n.ts";

import { NetworkPanel } from "@/components/panels/network-panel";
import type { FleetJoin } from "@/components/panels/fleet-join-rows";
import { resourceQueryOptions } from "@/hooks/use-resource";

const JOINED: FleetJoin = { state: "joined", reason: null, slot: 7, gsDeviceId: "ground-0001", ssid: "ados-field" };

/** The network card's text on a node whose full status was read `ageMs` ago. */
function card(fleetJoin: FleetJoin | undefined, ageMs = 0): string {
  const client = new QueryClient();
  client.setQueryData(resourceQueryOptions("status-full", "/api/status/full").queryKey, { fleetJoin }, {
    updatedAt: Date.now() - ageMs,
  });
  const html = renderToStaticMarkup(createElement(QueryClientProvider, { client }, createElement(NetworkPanel)));
  client.clear();
  return html;
}

const text = (html: string) => html.replace(/<[^>]*>/g, "|").replace(/\|+/g, "|");

describe("a drone's fleet join on the network card", () => {
  it("shows the slot and the ground station once joined", () => {
    expect(text(card(JOINED))).toContain("|Ground station|Joined|Fleet slot|7|Ground station ID|ground-0001|");
  });

  it("says what a joined drone is missing", () => {
    expect(text(card({ ...JOINED, reason: "Not on the network ados-field now." }))).toContain(
      "|Joined|Fleet slot|7|Ground station ID|ground-0001|Not on the network ados-field now.|",
    );
  });

  it("says what a joining drone waits for, with no slot", () => {
    const html = card({ ...JOINED, state: "joining", slot: null, reason: "Waiting for the network ados-field." });
    expect(text(html)).toContain("|Ground station|Joining|");
    expect(html).toContain("Waiting for the network ados-field.");
    expect(html).not.toContain("Fleet slot");
  });

  it("gives the reason for a refusal, also with no station named", () => {
    const html = card({ state: "refused", reason: "This join file has expired.", slot: null, gsDeviceId: null, ssid: null });
    expect(text(html)).toContain("|Ground station|Refused|This join file has expired.|");
    expect(html).not.toContain("Ground station ID");
  });

  it("shows nothing without a join, or once the agent stopped answering", () => {
    expect(card(undefined)).toContain("Network");
    expect(card(undefined)).not.toContain("Ground station");
    expect(card(JOINED, 60_000)).not.toContain("Ground station");
  });
});
