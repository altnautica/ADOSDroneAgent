// The agent config schema (`GET /api/config/schema`, the JSON Schema emitted
// from the config model) flattened to one leaf per scalar key: the widget kind,
// bounds, enum values, default, and the settings hints the agent declares
// (`x-secret`: the value is a credential the config read redacts; `x-reboot`:
// the owning service reads it only at startup; `x-restart`: the units whose
// restart applies it; `x-upgrade`: only the installer reads it, so no restart
// does). Every settings surface reads its field metadata from here, so a bound
// or a secret is declared once, on the model. Same walk as the TUI's
// `ados-tui/src/settings/schema.rs`.

import { useCallback, useEffect, useState } from "react";

import { apiFetch } from "./api-fetch";

export const CONFIG_SCHEMA_PATH = "/api/config/schema";

/** The value `GET /api/config` returns in place of an `x-secret` field. */
export const REDACTION_SENTINEL = "***";

export type EnumValue = string | number | boolean | null;

/** How a leaf is edited. */
export type LeafKind =
  | { type: "bool" }
  | { type: "int"; min?: number; max?: number }
  | { type: "num"; min?: number; max?: number }
  | { type: "str"; pattern?: string }
  | { type: "enum"; values: EnumValue[] }
  /** Arrays and objects with no scalar leaves: shown, not edited. */
  | { type: "opaque" };

/** One dotted config key. */
export interface ConfigLeaf {
  /** Dotted key, e.g. `mavlink.baud_rate`. */
  key: string;
  kind: LeafKind;
  default: unknown;
  description?: string;
  title?: string;
  /** `x-secret: true`: masked, never echoed. */
  secret: boolean;
  /** `x-reboot: true` on the leaf or a model above it. */
  reboot: boolean;
  /** `x-restart`: restarting these units applies a change. Empty on a `reboot`
   *  leaf means no single unit does and the node has to restart. */
  restart: readonly string[];
  /** `x-upgrade: true`: a change applies at the next install or upgrade. */
  upgrade: boolean;
  /** An `anyOf`/`oneOf` with `null`: the value can be cleared to null. */
  nullable: boolean;
}

/** The flattened schema, by dotted key. */
export interface ConfigSchema {
  leaves: ReadonlyMap<string, ConfigLeaf>;
}

type Node = Record<string, unknown>;

function isNode(v: unknown): v is Node {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

/** Follow local `$ref`s (`#/$defs/Name`) and single-entry `allOf` wrappers. */
function deref(root: Node, node: Node): Node {
  let cur = node;
  for (let i = 0; i < 16; i++) {
    const ref = cur.$ref;
    if (typeof ref === "string" && ref.startsWith("#/")) {
      const target = ref
        .slice(2)
        .split("/")
        .reduce<unknown>((acc, k) => (isNode(acc) ? acc[k] : undefined), root);
      if (!isNode(target)) return cur;
      cur = target;
      continue;
    }
    const allOf = cur.allOf;
    if (Array.isArray(allOf) && allOf.length === 1 && isNode(allOf[0])) {
      cur = allOf[0];
      continue;
    }
    return cur;
  }
  return cur;
}

/** Split a nullable union into its non-null branch. */
function nonNull(root: Node, node: Node): { node: Node; nullable: boolean } {
  for (const key of ["anyOf", "oneOf"]) {
    const branches = node[key];
    if (!Array.isArray(branches)) continue;
    const isNull = (b: unknown) => isNode(b) && b.type === "null";
    const other = branches.find((b) => isNode(b) && !isNull(b));
    if (isNode(other)) return { node: deref(root, other), nullable: branches.some(isNull) };
  }
  return { node: deref(root, node), nullable: false };
}

const num = (v: unknown): number | undefined => (typeof v === "number" ? v : undefined);

function kindOf(node: Node): LeafKind {
  if (Array.isArray(node.enum)) return { type: "enum", values: node.enum as EnumValue[] };
  switch (node.type) {
    case "boolean":
      return { type: "bool" };
    case "integer":
      return { type: "int", min: num(node.minimum), max: num(node.maximum) };
    case "number":
      return { type: "num", min: num(node.minimum), max: num(node.maximum) };
    case "string":
      return { type: "str", pattern: typeof node.pattern === "string" ? node.pattern : undefined };
    default:
      return { type: "opaque" };
  }
}

function walk(root: Node, props: Node, prefix: string, reboot: boolean, out: Map<string, ConfigLeaf>, depth: number) {
  for (const [name, raw] of Object.entries(props)) {
    if (!isNode(raw)) continue;
    const key = prefix ? `${prefix}.${name}` : name;
    const { node, nullable } = nonNull(root, raw);
    const flag = (k: string) => raw[k] === true || node[k] === true;
    const leafReboot = reboot || flag("x-reboot");
    // A nested object recurses into its scalar leaves.
    if (isNode(node.properties) && depth < 8) {
      const before = out.size;
      walk(root, node.properties, key, leafReboot, out, depth + 1);
      if (out.size > before) continue;
    }
    const text = (k: string) => {
      const v = raw[k] ?? node[k];
      return typeof v === "string" ? v : undefined;
    };
    out.set(key, {
      key,
      kind: kindOf(node),
      default: raw.default ?? node.default,
      description: text("description"),
      title: text("title"),
      secret: flag("x-secret"),
      reboot: leafReboot,
      restart: Array.isArray(node["x-restart"] ?? raw["x-restart"])
        ? ((node["x-restart"] ?? raw["x-restart"]) as string[])
        : [],
      upgrade: flag("x-upgrade"),
      nullable,
    });
  }
}

/** Flatten a config schema into its leaves, in schema order. */
export function flattenConfigSchema(schema: unknown): ConfigSchema {
  const leaves = new Map<string, ConfigLeaf>();
  if (isNode(schema) && isNode(schema.properties)) walk(schema, schema.properties, "", false, leaves, 0);
  return { leaves };
}

/** The leaf at a dotted key, or undefined for a group or an unknown key. */
export function leafAt(schema: ConfigSchema | null, path: string): ConfigLeaf | undefined {
  return schema?.leaves.get(path);
}

/** True when a change at `path` (a leaf, or any leaf under a group) takes
 *  effect only after a restart. */
export function needsReboot(schema: ConfigSchema | null, path: string): boolean {
  if (!schema) return false;
  const leaf = schema.leaves.get(path);
  if (leaf) return leaf.reboot;
  const prefix = `${path}.`;
  for (const l of schema.leaves.values()) if (l.reboot && l.key.startsWith(prefix)) return true;
  return false;
}

/** True when `path` is a credential the config read redacts. */
export function isSecret(schema: ConfigSchema | null, path: string): boolean {
  return leafAt(schema, path)?.secret ?? false;
}

/** The numeric bounds of a number leaf, and whether it takes integers only. */
export interface NumberBound {
  min?: number;
  max?: number;
  int: boolean;
}

export function numberBound(schema: ConfigSchema | null, path: string): NumberBound | undefined {
  const kind = leafAt(schema, path)?.kind;
  if (kind?.type === "int") return { min: kind.min, max: kind.max, int: true };
  if (kind?.type === "num") return { min: kind.min, max: kind.max, int: false };
  return undefined;
}

/** Whether `n` is a value the model accepts at `path`: inside its bounds and
 *  whole when the leaf is an integer. True for a leaf with no number bound. */
export function withinBound(bound: NumberBound | undefined, n: number): boolean {
  if (!Number.isFinite(n)) return false;
  if (!bound) return true;
  if (bound.int && !Number.isInteger(n)) return false;
  if (bound.min !== undefined && n < bound.min) return false;
  return bound.max === undefined || n <= bound.max;
}

/** A stepper's range for the number leaf at `path`, in display units (the
 *  stored value times `scale`, e.g. 100 for a fraction edited as percent),
 *  optionally narrowed by a cross-field rule. Null until the schema is read,
 *  or when the leaf has no finite range a stepper can walk. */
export function stepperRange(
  schema: ConfigSchema | null,
  path: string,
  scale = 1,
  narrow: { min?: number; max?: number } = {},
): { min: number; max: number } | null {
  const bound = numberBound(schema, path);
  if (bound?.min === undefined || bound.max === undefined) return null;
  const min = Math.max(Math.round(bound.min * scale), narrow.min ?? -Infinity);
  const max = Math.min(Math.round(bound.max * scale), narrow.max ?? Infinity);
  return min <= max ? { min, max } : null;
}

/** The legal values of an enum leaf, as the strings a picker shows and a
 *  config write sends (the agent coerces them to the field's type). */
export function enumOptions(schema: ConfigSchema | null, path: string): string[] | undefined {
  const kind = leafAt(schema, path)?.kind;
  return kind?.type === "enum" ? kind.values.filter((v) => v !== null).map(String) : undefined;
}

let cached: Promise<ConfigSchema> | null = null;

/** Fetch and flatten the schema once per page load; a failed read is retried
 *  on the next call. */
export function loadConfigSchema(): Promise<ConfigSchema> {
  if (!cached) {
    cached = apiFetch<unknown>(CONFIG_SCHEMA_PATH).then(flattenConfigSchema);
    cached.catch(() => {
      cached = null;
    });
  }
  return cached;
}

export interface ConfigSchemaState {
  schema: ConfigSchema | null;
  error: string | null;
  /** Read the schema again after a failure. */
  reload: () => void;
}

/** The flattened config schema. `schema` stays null until it is read; a
 *  surface that needs a field's bounds or secrecy waits for it rather than
 *  guessing. */
export function useConfigSchema(): ConfigSchemaState {
  const [state, setState] = useState<Omit<ConfigSchemaState, "reload">>({ schema: null, error: null });
  const [attempt, setAttempt] = useState(0);
  const reload = useCallback(() => setAttempt((n) => n + 1), []);
  useEffect(() => {
    let live = true;
    loadConfigSchema().then(
      (schema) => live && setState({ schema, error: null }),
      (e: unknown) => live && setState({ schema: null, error: e instanceof Error ? e.message : String(e) }),
    );
    return () => {
      live = false;
    };
  }, [attempt]);
  return { ...state, reload };
}
