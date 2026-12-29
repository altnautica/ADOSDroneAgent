// The FC setup wizard's wire types: the agent-driven setup engine's step schema
// and the `GET /api/v1/fc-setup` body. Every surface renders a step generically
// from these fields; nothing here knows what a given step does.

/** A step's lifecycle. */
export type StepState = "pending" | "running" | "waiting_user" | "done" | "failed" | "skipped";

export const STEP_STATES: readonly StepState[] = [
  "pending",
  "running",
  "waiting_user",
  "done",
  "failed",
  "skipped",
];

/** How an action button is drawn. */
export type ActionStyle = "primary" | "secondary" | "danger";

export const ACTION_STYLES: readonly ActionStyle[] = ["primary", "secondary", "danger"];

/** How an action is confirmed: a tap, a 1.5 s hold, or a hold whose label
 *  reads "Propellers are removed". */
export type ConfirmKind = "none" | "hold" | "hold_props_off";

export const CONFIRM_KINDS: readonly ConfirmKind[] = ["none", "hold", "hold_props_off"];

/** The hold time of the `hold` and `hold_props_off` confirms. */
export const HOLD_CONFIRM_MS = 1500;

export interface SetupAction {
  id: string;
  label_key: string;
  style: ActionStyle;
  confirm: ConfirmKind;
}

/** A scalar the engine reports or accepts. */
export type SetupValue = string | number | boolean | null;

/** One choice of an enum input: the value sent back, and its spec text key
 *  (null shows the value itself). */
export interface InputOption {
  value: SetupValue;
  label_key: string | null;
}

/** An operator input a step's actions carry (`step.args.inputs`). Every action
 *  of that step sends the current values as `{args:{<name>: value}}`. */
export interface StepInput {
  name: string;
  kind: "number" | "enum" | "bool";
  value: SetupValue;
  options: InputOption[];
  min: number | null;
  max: number | null;
  step: number | null;
  unit: string | null;
  label_key: string;
  /** A picture per option (`setup-images/<key>.svg`), keyed by the option
   *  value as text; empty when the options are words only. */
  images: Record<string, string>;
}

/** A flight-controller parameter a step will write (`step.args.params`, the
 *  ADOS safety profile's rows), with the value it writes and the FC's
 *  current value (`have`, null when the FC has no such parameter or the
 *  engine did not read it). */
export interface ParamRow {
  name: string;
  value: SetupValue;
  have: number | null;
}

/** One wizard step. `args` holds interpolation values for the text keys;
 *  `inputs` and `params` are lifted out of `args.inputs` and `args.params`. */
export interface SetupStep {
  wizard: string;
  step: string;
  title_key: string;
  body_key: string;
  args: Record<string, SetupValue>;
  inputs: StepInput[];
  params: ParamRow[];
  image: string | null;
  state: StepState;
  progress: number | null;
  live: Record<string, SetupValue>;
  actions: SetupAction[];
  blockers: string[];
  result: Record<string, unknown> | null;
}

export type WizardId = "ground" | "air";

/** `interrupted`: the wizard was running when the agent restarted; its step
 *  records survive and `resume` continues from the first unfinished step. */
export type WizardState = "not_started" | "running" | "interrupted" | "done" | "failed" | "aborted";

export const WIZARD_STATES: readonly WizardState[] = ["not_started", "running", "interrupted", "done", "failed", "aborted"];

export interface Wizard {
  id: string;
  state: WizardState;
  /** False while a precondition is unmet (the `air` wizard needs `ground`). */
  available: boolean;
  blockers: string[];
  completed_at: string | null;
  steps: SetupStep[];
}

export interface SetupSnapshot {
  file: string;
  ts: string;
}

export interface SetupReport {
  date: string | null;
  firmware: string | null;
  firmware_version: string | null;
  vehicle_class: string | null;
  steps: Record<string, Record<string, unknown>>;
  snapshots: SetupSnapshot[];
}

export const REVERT_STATES = ["writing", "restarting", "done", "failed"] as const;
export type RevertState = (typeof REVERT_STATES)[number];

/** A snapshot restore: the parameters written back, the flight controller
 *  restarted, every value checked. `failed` names the parameters that did
 *  not take their saved value. */
export interface SetupRevert {
  snapshot: string;
  state: RevertState;
  failed: string[];
}

export type VehicleClass = "multirotor" | "fixedwing" | "vtol";

/** The whole `GET /api/v1/fc-setup` body for the connected FC. */
export interface SetupStatus {
  /** The FC's AUTOPILOT_VERSION uid; null while no FC is identified. */
  uid: string | null;
  firmware: string | null;
  firmware_version: string | null;
  vehicle_class: VehicleClass | null;
  running: { wizard: string; step: string } | null;
  wizards: Wizard[];
  report: SetupReport | null;
  /** The parameter snapshot being restored, or how the last restore ended;
   *  null without one. */
  revert: SetupRevert | null;
}

/** One `WS /api/v1/fc-setup/stream` frame. */
export type SetupFrame =
  | { kind: "step"; ts_ms: number; data: SetupStep }
  | { kind: "wizard"; ts_ms: number; data: Wizard }
  | { kind: "keepalive"; ts_ms: number };

/** The yes/no question the outputs step is asking now (`step.live` keys
 *  `output_kind`, `output_index`, `motor_number`, `question_key`); answered
 *  with the step's `answer_yes` / `answer_no` actions. */
export interface OutputQuestion {
  kind: "motor" | "surface";
  /** A motor's number on the motor-order picture, or a surface's output channel. */
  index: number;
  question_key: string;
}
