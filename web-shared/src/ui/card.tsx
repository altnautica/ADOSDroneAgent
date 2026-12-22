// The card both agent surfaces group readings in. It fills the grid cell or
// flex item it sits in, so the cards of one row end on the same line, and its
// content area takes the height the header leaves.

import { forwardRef, type ComponentPropsWithoutRef } from "react";

import { cn } from "./cn";

type DivProps = ComponentPropsWithoutRef<"div">;

export const Card = forwardRef<HTMLDivElement, DivProps>(function Card({ className, ...props }, ref) {
  return (
    <div
      ref={ref}
      data-card=""
      className={cn("flex h-full min-w-0 flex-col rounded-lg border border-border bg-card text-card-foreground", className)}
      {...props}
    />
  );
});

export function CardHeader({ className, ...props }: DivProps) {
  return <div className={cn("flex flex-col gap-1 px-4 pb-2 pt-4", className)} {...props} />;
}

export function CardTitle({ className, ...props }: DivProps) {
  return <div className={cn("text-sm font-medium leading-none", className)} {...props} />;
}

export function CardDescription({ className, ...props }: ComponentPropsWithoutRef<"p">) {
  return <p className={cn("text-xs text-muted-foreground", className)} {...props} />;
}

export function CardContent({ className, ...props }: DivProps) {
  return <div className={cn("min-w-0 flex-1 px-4 pb-4 pt-2", className)} {...props} />;
}

export function CardFooter({ className, ...props }: DivProps) {
  return <div className={cn("flex items-center px-4 pb-4 pt-2", className)} {...props} />;
}
