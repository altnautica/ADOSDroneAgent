import { useEffect, useState } from "react";
import { useTranslation } from "react-i18next";

import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { isSecured, joinWifi } from "@ados/web-shared/api/wifi.ts";
import { needsForce } from "@ados/web-shared/settings/wifi.ts";

interface Target {
  ssid: string;
  security: string;
  saved: boolean;
}

interface Props {
  target: Target | null;
  onClose: () => void;
  onJoined: () => void;
}

export function WifiPasswordModal({ target, onClose, onJoined }: Props) {
  const { t } = useTranslation();
  const [password, setPassword] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Set once the agent refuses because its access point holds the radio: the
  // next join takes the radio over.
  const [forcing, setForcing] = useState(false);

  useEffect(() => {
    setPassword("");
    setError(null);
    setBusy(false);
    setForcing(false);
  }, [target?.ssid]);

  if (!target) {
    return (
      <Dialog open={false} onOpenChange={(open) => !open && onClose()}>
        <DialogContent />
      </Dialog>
    );
  }

  const secured = isSecured(target.security);

  async function attemptJoin(force = false) {
    if (!target) return;
    if (secured && !target.saved && !password) {
      setError(t("wifi.join.passwordRequired"));
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const res = await joinWifi(
        target.ssid,
        secured ? password || null : null,
        force,
      );
      if (res.joined) {
        toast.ok(
          res.ip
            ? t("wifi.join.joinedWithIp", { ssid: target.ssid, ip: res.ip })
            : t("wifi.join.joined", { ssid: target.ssid }),
        );
        onJoined();
        onClose();
      } else {
        setError(res.error || t("wifi.join.failed"));
      }
    } catch (err) {
      const conflict = force ? null : needsForce(err);
      if (conflict) {
        setForcing(true);
        setError(conflict.message ?? t("wifi.join.apActive"));
        return;
      }
      toastFromError(err, t("wifi.join.failed"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog open={true} onOpenChange={(open) => !open && onClose()}>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>
            {target.saved ? t("wifi.common.reconnect") : t("wifi.common.join")}{" "}
            <span className="font-mono">{target.ssid}</span>
          </DialogTitle>
          <DialogDescription asChild>
            <div className="text-sm text-muted-foreground">
              {secured
                ? target.saved
                  ? t("wifi.join.savedHint")
                  : t("wifi.join.enterPassword")
                : t("wifi.join.openNetwork")}
            </div>
          </DialogDescription>
        </DialogHeader>

        {secured && (
          <div className="space-y-2">
            <Label htmlFor="wifi-join-password">{t("wifi.join.password")}</Label>
            <Input
              id="wifi-join-password"
              type="password"
              autoComplete="new-password"
              value={password}
              placeholder={
                target.saved ? t("wifi.join.reusePlaceholder") : ""
              }
              maxLength={63}
              autoFocus
              onChange={(e) => {
                setPassword(e.target.value);
                setError(null);
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !busy && !forcing) void attemptJoin();
              }}
            />
            <p className="text-xs text-muted-foreground">
              {t("wifi.join.writeOnly")}
            </p>
          </div>
        )}

        {error && (
          <div className="space-y-1 rounded-md border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs text-destructive">
            <p>{error}</p>
            {forcing ? <p>{t("cockpit.settingsSections.wifi.forceBody")}</p> : null}
          </div>
        )}

        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>
            {t("wifi.common.cancel")}
          </Button>
          <Button
            variant={forcing ? "destructive" : "default"}
            disabled={busy}
            onClick={() => void attemptJoin(forcing)}
          >
            {busy
              ? t("wifi.join.joining")
              : forcing
                ? t("wifi.join.takeOver")
                : target.saved
                ? t("wifi.common.reconnect")
                : t("wifi.common.join")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
