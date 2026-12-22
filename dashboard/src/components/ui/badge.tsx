import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";

import { cn } from "@ados/web-shared/ui/cn.ts";

// Outline status badge, the same shape as Mission Control's: a thin tinted
// border and coloured text on a transparent fill. Callers showing a code (an
// id, a band) add `uppercase` themselves; the badge never shouts by default.
const badgeVariants = cva(
  "inline-flex items-center gap-1 whitespace-nowrap rounded-[4px] border bg-transparent font-medium leading-none",
  {
    variants: {
      variant: {
        // A normal state: a neutral chip with a small dot.
        success: "border-border text-foreground before:h-1.5 before:w-1.5 before:rounded-full before:bg-ok before:content-['']",
        warning: "border-warn/40 text-warn",
        serious: "border-serious/40 text-serious",
        error: "border-err/40 text-err",
        info: "border-info/40 text-info",
        neutral: "border-border text-muted-foreground",
      },
      size: {
        sm: "h-5 px-1.5 text-xs",
        md: "h-6 px-2 text-xs",
      },
    },
    defaultVariants: { variant: "neutral", size: "sm" },
  },
);

export type BadgeVariant = NonNullable<VariantProps<typeof badgeVariants>["variant"]>;

export interface BadgeProps
  extends React.HTMLAttributes<HTMLDivElement>,
    VariantProps<typeof badgeVariants> {}

export function Badge({ className, variant, size, ...props }: BadgeProps) {
  return <div className={cn(badgeVariants({ variant, size }), className)} {...props} />;
}
