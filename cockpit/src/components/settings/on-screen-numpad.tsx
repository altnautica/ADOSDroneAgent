// A big-key on-screen numeric pad for number config leaves. Honors the field's
// bounds: an integer field hides the decimal point, a field that cannot go
// negative hides the sign key, and the min..max range is shown so the operator
// sees the legal window (the agent still validates server-side, but the pad
// never offers an obviously-illegal keystroke). Controlled — the editor owns
// the string buffer.

import { Delete, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import "@ados/web-shared/i18n.ts";
import { cn } from "@ados/web-shared/ui/cn.ts";

/** The legal window the pad shows; an integer field hides the decimal point. */
export interface PadBound {
  min?: number;
  max?: number;
  step?: number;
  int?: boolean;
}

function Key({
  children,
  onClick,
  className,
  ariaLabel,
  disabled = false,
}: {
  children: React.ReactNode;
  onClick: () => void;
  className?: string;
  ariaLabel?: string;
  disabled?: boolean;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      disabled={disabled}
      aria-label={ariaLabel}
      className={cn(
        "touch-target flex items-center justify-center rounded-md bg-input text-[1.25rem] font-medium text-surface-foreground transition-colors hover:bg-muted active:bg-primary active:text-primary-foreground disabled:opacity-40",
        className,
      )}
    >
      {children}
    </button>
  );
}

export function OnScreenNumpad({
  value,
  onChange,
  bound,
  masked = false,
}: {
  value: string;
  onChange: (next: string) => void;
  bound?: PadBound;
  /** Draw the digits as dots, for a PIN. */
  masked?: boolean;
}) {
  const { t } = useTranslation();
  const isInt = bound?.int ?? false;
  const allowSign = !masked && (bound?.min == null || bound.min < 0);

  const append = (ch: string) => {
    if (ch === "." && (isInt || value.includes("."))) return;
    if (ch === "-") {
      // Toggle a leading minus rather than appending mid-number.
      onChange(value.startsWith("-") ? value.slice(1) : `-${value}`);
      return;
    }
    onChange(value + ch);
  };
  const backspace = () => onChange(value.slice(0, -1));
  const clear = () => onChange("");

  const rangeHint = masked
    ? null
    : bound && (bound.min != null || bound.max != null)
      ? t(isInt ? "cockpit.entry.rangeWhole" : "cockpit.entry.range", { min: bound.min ?? "−∞", max: bound.max ?? "∞" })
      : isInt
        ? t("cockpit.entry.whole")
        : null;

  return (
    <div className="mx-auto flex w-full max-w-[22rem] flex-col gap-[0.4rem]">
      <div className="flex min-h-[2.8rem] items-center justify-end rounded-md bg-input/40 px-[0.8rem] py-[0.5rem] font-mono text-[1.5rem] text-surface-foreground">
        {value ? masked ? "•".repeat(value.length) : value : <span className="text-muted-foreground">{masked ? "" : "0"}</span>}
      </div>
      {rangeHint ? (
        <div className="text-center text-[0.85rem] text-muted-foreground">{rangeHint}</div>
      ) : null}

      <div className="grid grid-cols-3 gap-[0.4rem]">
        {["7", "8", "9", "4", "5", "6", "1", "2", "3"].map((d) => (
          <Key key={d} onClick={() => append(d)}>
            {d}
          </Key>
        ))}
        <Key onClick={() => append("-")} disabled={!allowSign} ariaLabel={t("cockpit.entry.sign")}>
          ±
        </Key>
        <Key onClick={() => append("0")}>0</Key>
        <Key onClick={() => append(".")} disabled={isInt} ariaLabel={t("cockpit.entry.point")}>
          .
        </Key>
      </div>

      <div className="flex gap-[0.4rem]">
        <Key onClick={backspace} ariaLabel={t("cockpit.entry.backspace")} className="flex-1">
          <Delete className="h-[1.3rem] w-[1.3rem]" />
        </Key>
        <Key onClick={clear} ariaLabel={t("cockpit.entry.clear")} className="flex-1">
          <X className="h-[1.3rem] w-[1.3rem]" />
        </Key>
      </div>
    </div>
  );
}
