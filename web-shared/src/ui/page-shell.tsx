// The one page frame: a title row, then the content across the whole pane.
// `form` puts the page's cards on a two-column grid once the pane is wide
// enough; `wide` leaves the content one full-width column (a table, a player).

import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { CardGrid } from "./card-grid";
import { HelpTip } from "./help-tip";

export interface PageShellProps {
  title: string;
  /** What the page is for, behind the title's info icon. */
  help?: ReactNode;
  /** Sits at the right end of the title row. */
  actions?: ReactNode;
  variant?: "form" | "wide";
  children: ReactNode;
}

export function PageShell({ title, help, actions, variant = "form", children }: PageShellProps) {
  const { t } = useTranslation();
  return (
    <div className="space-y-4">
      <header className="flex min-h-9 flex-wrap items-center justify-between gap-x-4 gap-y-2">
        <div className="flex min-w-0 items-center gap-1.5">
          <h1 className="text-xl font-semibold tracking-tight">{title}</h1>
          {help ? <HelpTip label={t("common.about", { topic: title })}>{help}</HelpTip> : null}
        </div>
        {actions}
      </header>
      {variant === "form" ? <CardGrid>{children}</CardGrid> : <div className="space-y-4">{children}</div>}
    </div>
  );
}
