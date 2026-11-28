// Client for a drone agent's FC setup routes (pairing-key auth, WS ticket
// scope `fc.setup`):
//   GET  /api/v1/fc-setup                                    wizards, state, report
//   POST /api/v1/fc-setup/{wizard}/start                     -> {ok, wizard}
//   POST /api/v1/fc-setup/{wizard}/resume                    -> {ok, wizard} (an interrupted run)
//   POST /api/v1/fc-setup/{wizard}/steps/{step}/actions/{id} {args?} -> {ok, step}
//   POST /api/v1/fc-setup/{wizard}/steps/{step}/run          -> {ok, step}
//   POST /api/v1/fc-setup/{wizard}/abort                     -> {ok, wizard}
//   POST /api/v1/fc-setup/revert {snapshot}                  -> {ok, restored}
//   WS   /api/v1/fc-setup/stream                             step/wizard frames, 5 Hz while running
// A refusal is HTTP 409/422 with `{ok:false, err:"<msg_key>"}`; a node with no
// setup engine (no pilot service, e.g. a ground station) answers 503.
//
// Requests go through a `SetupTransport`, so each surface reaches the agent
// its own way (the page's own origin on the agent's dashboard and cockpit,
// the paired node's address or the demo engine in Mission Control).

import { parseStatus, parseStep, parseWizard } from "./parse";
import { setupRefusalText, setupText } from "./strings";
import type { SetupFrame, SetupStatus, SetupStep, SetupValue, Wizard } from "./types";

export const FC_SETUP_BASE = "/api/v1/fc-setup";
export const FC_SETUP_SCOPE = "fc.setup" as const;

const seg = encodeURIComponent;

/** Every fc-setup URL, built in one place. */
export const fcSetupUrls = {
  status: () => FC_SETUP_BASE,
  start: (wizard: string) => `${FC_SETUP_BASE}/${seg(wizard)}/start`,
  resume: (wizard: string) => `${FC_SETUP_BASE}/${seg(wizard)}/resume`,
  action: (wizard: string, step: string, action: string) =>
    `${FC_SETUP_BASE}/${seg(wizard)}/steps/${seg(step)}/actions/${seg(action)}`,
  run: (wizard: string, step: string) => `${FC_SETUP_BASE}/${seg(wizard)}/steps/${seg(step)}/run`,
  abort: (wizard: string) => `${FC_SETUP_BASE}/${seg(wizard)}/abort`,
  revert: () => `${FC_SETUP_BASE}/revert`,
  /** The stream URL on the given origin (`ws:` or `wss:`). */
  stream: (loc: { protocol: string; host: string }) =>
    `${loc.protocol === "https:" ? "wss:" : "ws:"}//${loc.host}${FC_SETUP_BASE}/stream`,
};

/** A refused or failed setup request: the HTTP status and the engine's
 *  message key when the body carries one. */
export class SetupRequestError extends Error {
  constructor(
    public readonly status: number,
    public readonly errKey: string | null,
    message: string,
  ) {
    super(message);
    this.name = "SetupRequestError";
  }
}

/** How the setup client reaches one drone's setup engine. A transport throws
 *  `SetupRequestError` for an HTTP refusal. */
export interface SetupTransport {
  get: (path: string, signal?: AbortSignal) => Promise<unknown>;
  post: (path: string, body: unknown) => Promise<unknown>;
  /** Hold the stream open. `onOpen` fires on each (re)connect, so the caller
   *  can re-read the full status it may have missed; `onUp` reports the
   *  stream up on each open and down on each close or silence, when the
   *  transport tracks it. Returns the stop function. */
  openStream: (
    onFrame: (frame: SetupFrame) => void,
    onOpen?: () => void,
    onUp?: (up: boolean) => void,
  ) => () => void;
}

/** The engine's message key from a refused request, else null. */
export function setupErrorKey(err: unknown): string | null {
  return err instanceof SetupRequestError ? err.errKey : null;
}

/** A failed request as display text: the engine's refusal in words, a 503 as
 *  "setup not available on this node" (no flight controller service, as on a
 *  ground station) rather than a transport error, else the error message. */
export function setupFailureText(err: unknown): string {
  const key = setupErrorKey(err);
  if (key) return setupRefusalText(key);
  if (err instanceof SetupRequestError && err.status === 503) return setupText("setup.blocker.setup_unavailable");
  return err instanceof Error ? err.message : String(err);
}

function badBody(path: string): Error {
  return new Error(`unexpected response from ${path}`);
}

export async function fetchSetupStatus(t: SetupTransport, signal?: AbortSignal): Promise<SetupStatus> {
  const path = fcSetupUrls.status();
  const status = parseStatus(await t.get(path, signal));
  if (!status) throw badBody(path);
  return status;
}

async function postWizard(t: SetupTransport, path: string): Promise<Wizard> {
  const body = (await t.post(path, {})) as { wizard?: unknown } | null;
  const wizard = parseWizard(body?.wizard);
  if (!wizard) throw badBody(path);
  return wizard;
}

async function postStep(t: SetupTransport, path: string, body: unknown): Promise<SetupStep> {
  const res = (await t.post(path, body)) as { step?: unknown } | null;
  const step = parseStep(res?.step);
  if (!step) throw badBody(path);
  return step;
}

export function startWizard(t: SetupTransport, wizard: string): Promise<Wizard> {
  return postWizard(t, fcSetupUrls.start(wizard));
}

/** Continue an `interrupted` wizard from its first unfinished step. */
export function resumeWizard(t: SetupTransport, wizard: string): Promise<Wizard> {
  return postWizard(t, fcSetupUrls.resume(wizard));
}

export function abortWizard(t: SetupTransport, wizard: string): Promise<Wizard> {
  return postWizard(t, fcSetupUrls.abort(wizard));
}

export function runStepAction(
  t: SetupTransport,
  wizard: string,
  step: string,
  action: string,
  args?: Record<string, SetupValue>,
): Promise<SetupStep> {
  return postStep(t, fcSetupUrls.action(wizard, step, action), args && Object.keys(args).length ? { args } : {});
}

export function rerunStep(t: SetupTransport, wizard: string, step: string): Promise<SetupStep> {
  return postStep(t, fcSetupUrls.run(wizard, step), {});
}

export async function revertToSnapshot(t: SetupTransport, snapshot: string): Promise<number> {
  const body = (await t.post(fcSetupUrls.revert(), { snapshot })) as { restored?: unknown } | null;
  return typeof body?.restored === "number" ? body.restored : 0;
}
