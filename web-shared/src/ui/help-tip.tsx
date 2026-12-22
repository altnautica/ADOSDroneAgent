// The home of explanatory prose: an info icon that opens a small popover on a
// press or on keyboard focus. The popover is drawn over the page (a portal), so
// a scrolling card never clips it, and closes on Escape, an outside press,
// scrolling or losing focus.

import { Info } from "lucide-react";
import { useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";

import { cn } from "./cn";

const GAP = 6;
const EDGE = 8;

export interface HelpTipProps {
  /** Names the button for a screen reader. */
  label: string;
  children: ReactNode;
  className?: string;
}

export function HelpTip({ label, children, className }: HelpTipProps) {
  const id = useId();
  const buttonRef = useRef<HTMLButtonElement>(null);
  const tipRef = useRef<HTMLDivElement>(null);
  const [open, setOpen] = useState(false);
  const [at, setAt] = useState<{ left: number; top: number } | null>(null);

  useLayoutEffect(() => {
    const button = buttonRef.current;
    const tip = tipRef.current;
    if (!open || !button || !tip) return;
    const b = button.getBoundingClientRect();
    const t = tip.getBoundingClientRect();
    const left = Math.max(EDGE, Math.min(b.left, window.innerWidth - t.width - EDGE));
    const below = b.bottom + GAP;
    const top = below + t.height + EDGE <= window.innerHeight ? below : Math.max(EDGE, b.top - GAP - t.height);
    setAt({ left, top });
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const close = () => setOpen(false);
    const onPress = (e: PointerEvent) => {
      if (!(e.target instanceof Node)) return;
      if (!buttonRef.current?.contains(e.target) && !tipRef.current?.contains(e.target)) close();
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === "Escape") close();
    };
    document.addEventListener("pointerdown", onPress, true);
    document.addEventListener("keydown", onKey);
    window.addEventListener("scroll", close, true);
    window.addEventListener("resize", close);
    return () => {
      document.removeEventListener("pointerdown", onPress, true);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("scroll", close, true);
      window.removeEventListener("resize", close);
    };
  }, [open]);

  return (
    <>
      <button
        ref={buttonRef}
        type="button"
        aria-label={label}
        aria-expanded={open}
        aria-describedby={open ? id : undefined}
        onClick={() => setOpen((v) => !v)}
        onFocus={(e) => {
          // A pointer press focuses too; its click does the toggling.
          if (e.currentTarget.matches(":focus-visible")) setOpen(true);
        }}
        onBlur={() => setOpen(false)}
        className={cn(
          "relative inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-full text-muted-foreground transition-colors duration-quick hover:text-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring",
          "after:absolute after:left-1/2 after:top-1/2 after:h-11 after:w-11 after:-translate-x-1/2 after:-translate-y-1/2",
          className,
        )}
      >
        <Info className="h-4 w-4" aria-hidden />
      </button>
      {open
        ? createPortal(
            <div
              ref={tipRef}
              id={id}
              role="tooltip"
              style={{ left: at?.left ?? 0, top: at?.top ?? 0, visibility: at ? "visible" : "hidden" }}
              className="fixed z-[90] w-max max-w-[min(20rem,calc(100vw-1rem))] rounded-md border border-border-strong bg-popover px-3 py-2 text-xs font-normal leading-relaxed text-popover-foreground shadow-lg"
            >
              {children}
            </div>,
            document.body,
          )
        : null}
    </>
  );
}
