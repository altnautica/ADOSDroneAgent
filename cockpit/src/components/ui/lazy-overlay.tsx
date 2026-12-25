// Where a separately loaded overlay (the Menu, the Map panel, the navigation
// source popover) mounts. One that cannot load (a dropped connection, files
// replaced by an update) or that throws says so in a sheet the operator can
// close; the flight screen behind it, STOP included, stays up.

import { Suspense, type ReactNode } from "react";
import { useTranslation } from "react-i18next";

import { Sheet } from "@/components/ui/sheet";
import { ErrorBoundary } from "@ados/web-shared/error-boundary.tsx";
import "@ados/web-shared/i18n.ts";

function OverlayFailed({ onClose }: { onClose: () => void }) {
  const { t } = useTranslation();
  return (
    <Sheet title={t("cockpit.shell.overlayFailedTitle")} onDismiss={onClose}>
      <p role="alert" className="text-[0.95rem] text-err">
        {t("cockpit.shell.overlayFailedBody")}
      </p>
    </Sheet>
  );
}

export function LazyOverlay({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  return (
    <ErrorBoundary fallback={() => <OverlayFailed onClose={onClose} />}>
      <Suspense fallback={null}>{children}</Suspense>
    </ErrorBoundary>
  );
}
