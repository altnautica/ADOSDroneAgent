import type { ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { cn } from "@ados/web-shared/ui/cn.ts";
import { HelpTip } from "@ados/web-shared/ui/help-tip.tsx";

/** A setting's or group's name with what it does behind an info icon, and
 *  anything that belongs beside it. `htmlFor` makes it the field's label. */
export function SettingHead({
  title,
  help,
  htmlFor,
  children,
  className,
}: {
  title: string;
  help?: ReactNode;
  htmlFor?: string;
  children?: ReactNode;
  className?: string;
}) {
  const { t } = useTranslation();
  return (
    <div className={cn("flex min-w-0 items-center gap-1.5 text-sm font-medium", className)}>
      {htmlFor ? <label htmlFor={htmlFor}>{title}</label> : <span>{title}</span>}
      {help ? <HelpTip label={t("common.about", { topic: title })}>{help}</HelpTip> : null}
      {children}
    </div>
  );
}
