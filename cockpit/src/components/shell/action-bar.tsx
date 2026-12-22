// L3 — the persistent bottom action bar of the framed screens (the Feed
// draws none). Global quick actions (UI-scale, quick menu), a compact
// input-hint legend, and live input indicators (button stream / gamepad /
// wake lock). Buttons are >=48px touch targets.

import {
  Gamepad2,
  Menu as MenuIcon,
  Minus,
  Monitor,
  MonitorOff,
  Plus,
  Radio,
} from "lucide-react";
import { useTranslation } from "react-i18next";

import { useNavStore } from "@/stores/nav-store";
import { useSettingsStore, UI_SCALE_STEP } from "@/stores/settings-store";
import { CHROME } from "@/lib/cockpit-layout";
import { cn } from "@ados/web-shared/ui/cn.ts";
import "@ados/web-shared/i18n.ts";

export interface InputStatus {
  buttonsConnected: boolean;
  gamepadConnected: boolean;
  wakeHeld: boolean;
}

function BarButton({
  onClick,
  label,
  children,
}: {
  onClick: () => void;
  label: string;
  children: React.ReactNode;
}) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-label={label}
      className="touch-target flex items-center justify-center rounded-md px-[0.5rem] text-surface-foreground hover:bg-muted"
    >
      {children}
    </button>
  );
}

function Indicator({
  on,
  title,
  children,
}: {
  on: boolean;
  title: string;
  children: React.ReactNode;
}) {
  return (
    <span
      title={title}
      className={cn("flex items-center", on ? "text-ok" : "text-muted-foreground/50")}
    >
      {children}
    </span>
  );
}

export function ActionBar({ input }: { input: InputStatus }) {
  const { t } = useTranslation();
  const command = useNavStore((s) => s.command);
  const uiScale = useSettingsStore((s) => s.uiScale);
  const nudgeUiScale = useSettingsStore((s) => s.nudgeUiScale);

  return (
    <div className={cn("flex shrink-0 items-center gap-[0.4rem] border-t border-border bg-surface/70 px-[0.4rem]", CHROME.barHeight)}>
      <BarButton onClick={() => command("quick-menu")} label={t("cockpit.shell.quickMenu")}>
        <MenuIcon className="h-[1.2rem] w-[1.2rem]" />
      </BarButton>

      <div className="mx-[0.3rem] flex items-center gap-[0.15rem]">
        <BarButton onClick={() => nudgeUiScale(-UI_SCALE_STEP)} label={t("cockpit.shell.smallerUi")}>
          <Minus className="h-[1.1rem] w-[1.1rem]" />
        </BarButton>
        <span className="w-[2.4rem] text-center font-mono text-[0.85rem] text-muted-foreground">
          {Math.round(uiScale * 100)}%
        </span>
        <BarButton onClick={() => nudgeUiScale(UI_SCALE_STEP)} label={t("cockpit.shell.largerUi")}>
          <Plus className="h-[1.1rem] w-[1.1rem]" />
        </BarButton>
      </div>

      <div className="hidden flex-1 items-center justify-center gap-[0.6rem] font-mono text-[0.85rem] text-muted-foreground landscape:flex">
        <span>{t("cockpit.shell.hint.move")}</span>
        <span>{t("cockpit.shell.hint.select")}</span>
        <span>{t("cockpit.shell.hint.back")}</span>
        <span>{t("cockpit.shell.hint.menu")}</span>
      </div>

      <div className="ml-auto flex items-center gap-[0.55rem] pr-[0.3rem]">
        <Indicator on={input.buttonsConnected} title={t("cockpit.shell.input.buttons")}>
          <Radio className="h-[1.05rem] w-[1.05rem]" />
        </Indicator>
        <Indicator on={input.gamepadConnected} title={t("cockpit.shell.input.gamepad")}>
          <Gamepad2 className="h-[1.05rem] w-[1.05rem]" />
        </Indicator>
        <Indicator on={input.wakeHeld} title={t("cockpit.shell.input.wakeLock")}>
          {input.wakeHeld ? (
            <Monitor className="h-[1.05rem] w-[1.05rem]" />
          ) : (
            <MonitorOff className="h-[1.05rem] w-[1.05rem]" />
          )}
        </Indicator>
      </div>
    </div>
  );
}
