// Two-stage plugin install dialog, for an uploaded archive or a catalog entry.
//
//   Stage 1: pre-install summary (orientation, no grants).
//   Stage 2: permission approval (grants happen here).
//
// On Stage 2 approve the install carries the approved permission ids and the
// agent grants them in the same call. A required permission that did not land
// leaves the plugin disabled. The plugins-route owns the source and the
// onFinished callback; this component is purely the dialog.

import {
  CheckCircle2,
  FileWarning,
  Loader2,
  ShieldCheck,
  Tag,
  Users,
} from "lucide-react";
import { useEffect, useMemo, useState } from "react";
import { useTranslation } from "react-i18next";

import {
  PluginRiskBadge,
  RiskDot,
} from "@/components/plugins/plugin-risk-badge";
import { Button } from "@/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog";
import { toast } from "@ados/web-shared/api/toast.ts";
import {
  disablePlugin,
  groupPermissions,
  installPlugin,
  missingGrants,
  requiresCoolOff,
  type PluginManifestSummary,
  type PluginSource,
} from "@ados/web-shared/api/plugin-install.ts";

type Stage = "summary" | "permissions" | "installing";

interface InstallDialogProps {
  open: boolean;
  source: PluginSource | null;
  manifest: PluginManifestSummary | null;
  onOpenChange: (open: boolean) => void;
  onFinished: () => void;
}

const COOL_OFF_SECONDS = 3;

export function PluginInstallDialog({
  open,
  source,
  manifest,
  onOpenChange,
  onFinished,
}: InstallDialogProps) {
  const { t } = useTranslation();
  const [stage, setStage] = useState<Stage>("summary");
  const [understood, setUnderstood] = useState(false);
  const [coolOff, setCoolOff] = useState(0);

  // Graded by the agent's own capability catalog, per permission.
  const hasCritical = useMemo(
    () => (manifest ? requiresCoolOff(manifest) : false),
    [manifest],
  );

  const hasHighOrAbove = useMemo(
    () =>
      manifest?.risk === "high" || manifest?.risk === "critical" || hasCritical,
    [manifest, hasCritical],
  );

  // Reset stage and gates when the dialog opens for a new file.
  useEffect(() => {
    if (open) {
      setStage("summary");
      setUnderstood(false);
      setCoolOff(hasCritical ? COOL_OFF_SECONDS : 0);
    }
  }, [open, hasCritical]);

  // Cool-off countdown for CRITICAL plugins. Spec section 2.
  useEffect(() => {
    if (stage !== "permissions" || coolOff <= 0) return;
    const timer = setTimeout(() => setCoolOff((n) => n - 1), 1000);
    return () => clearTimeout(timer);
  }, [stage, coolOff]);

  if (!manifest) return null;

  const groups = groupPermissions(manifest);

  const canApprove =
    stage === "permissions" &&
    coolOff === 0 &&
    (!hasHighOrAbove || understood);

  async function doInstall() {
    if (!source || !manifest) return;
    setStage("installing");
    try {
      const required = manifest.permissions
        .filter((p) => p.required)
        .map((p) => p.id);
      const res = await installPlugin(source, required);
      if (!res.ok) {
        toast.err(t("extensions.install.failed", { detail: res.detail || res.kind }));
        setStage("permissions");
        return;
      }

      const missing = missingGrants(required, res.granted);
      if (missing.length > 0) {
        // Never leave a plugin running without a permission it requires.
        const disabled = await disablePlugin(res.plugin_id).then(
          () => true,
          () => false,
        );
        toast.err(
          t("extensions.install.notGranted", { missing: missing.join(", ") }),
          disabled ? t("extensions.install.nowDisabled") : t("extensions.install.disableManually"),
        );
        onOpenChange(false);
        onFinished();
        return;
      }

      toast.ok(t("extensions.install.installed", { name: manifest.name }));
      onOpenChange(false);
      onFinished();
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      toast.err(t("extensions.install.error", { message: msg }));
      setStage("permissions");
    }
  }

  return (
    <Dialog
      open={open}
      onOpenChange={(next) => {
        // The running install ends in this dialog; closing it would not stop it.
        if (stage !== "installing") onOpenChange(next);
      }}
    >
      <DialogContent className="max-w-xl">
        {stage === "summary" && (
          <SummaryStage
            manifest={manifest}
            onCancel={() => onOpenChange(false)}
            onContinue={() => setStage("permissions")}
          />
        )}

        {stage === "permissions" && (
          <PermissionsStage
            manifest={manifest}
            groups={groups}
            hasHighOrAbove={hasHighOrAbove}
            understood={understood}
            setUnderstood={setUnderstood}
            coolOff={coolOff}
            canApprove={canApprove}
            onCancel={() => onOpenChange(false)}
            onApprove={doInstall}
          />
        )}

        {stage === "installing" && (
          <div className="flex items-center gap-3 py-6">
            <Loader2 className="h-5 w-5 animate-spin text-muted-foreground" />
            <span className="text-sm">{t("extensions.install.installing", { name: manifest.name })}</span>
          </div>
        )}
      </DialogContent>
    </Dialog>
  );
}

interface SummaryStageProps {
  manifest: PluginManifestSummary;
  onCancel: () => void;
  onContinue: () => void;
}

function SummaryStage({ manifest, onCancel, onContinue }: SummaryStageProps) {
  const { t } = useTranslation();
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("extensions.install.title")}</DialogTitle>
        <DialogDescription>
          {t("extensions.install.description")}
        </DialogDescription>
      </DialogHeader>

      <div className="space-y-3">
        <div>
          <div className="flex flex-wrap items-center gap-2">
            <span className="text-base font-medium">{manifest.name}</span>
            <span className="text-xs text-muted-foreground font-mono">
              {`v${manifest.version}`}
            </span>
          </div>
          {manifest.author && (
            <div className="text-xs text-muted-foreground mt-0.5">
              {t("extensions.install.byAuthor", { author: manifest.author })}
            </div>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-2">
          <PluginRiskBadge level={manifest.risk} />
          {manifest.signed ? (
            <span
              className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-ok/40 text-ok bg-ok/10 text-xs"
              title={t("extensions.install.signedBy", { signer: manifest.signer_id })}
            >
              <ShieldCheck className="h-3.5 w-3.5" />
              {t("extensions.status.signed")}
            </span>
          ) : (
            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-destructive/60 text-destructive bg-destructive/15 text-xs">
              <FileWarning className="h-3.5 w-3.5" />
              {t("extensions.status.unsigned")}
            </span>
          )}
          {manifest.license && (
            <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-border text-muted-foreground text-xs">
              <Tag className="h-3.5 w-3.5" />
              {manifest.license}
            </span>
          )}
          <span className="inline-flex items-center gap-1 px-2 py-0.5 rounded border border-border text-muted-foreground text-xs">
            <Users className="h-3.5 w-3.5" />
            {manifest.halves.join(" + ")}
          </span>
        </div>

        {manifest.description && (
          <div>
            <div className="text-xs text-muted-foreground mb-1">
              {t("extensions.install.whatItDoes")}
            </div>
            <p className="text-sm">{manifest.description}</p>
          </div>
        )}

        {!manifest.signed && (
          <div className="flex items-start gap-2 rounded-md border border-destructive/40 bg-destructive/5 p-3 text-xs">
            <FileWarning className="h-4 w-4 text-destructive shrink-0 mt-0.5" />
            <span>
              {t("extensions.install.unsignedWarning")}
            </span>
          </div>
        )}

        <div className="text-xs text-muted-foreground">
          {t("extensions.install.pluginId")}{" "}
          <span className="font-mono">{manifest.plugin_id}</span>
        </div>
      </div>

      <DialogFooter>
        <Button variant="outline" onClick={onCancel}>
          {t("extensions.install.cancel")}
        </Button>
        <Button onClick={onContinue}>{t("extensions.install.continue")}</Button>
      </DialogFooter>
    </>
  );
}

interface PermissionsStageProps {
  manifest: PluginManifestSummary;
  groups: ReturnType<typeof groupPermissions>;
  hasHighOrAbove: boolean;
  understood: boolean;
  setUnderstood: (v: boolean) => void;
  coolOff: number;
  canApprove: boolean;
  onCancel: () => void;
  onApprove: () => void;
}

function PermissionsStage({
  manifest,
  groups,
  hasHighOrAbove,
  understood,
  setUnderstood,
  coolOff,
  canApprove,
  onCancel,
  onApprove,
}: PermissionsStageProps) {
  const { t } = useTranslation();
  return (
    <>
      <DialogHeader>
        <DialogTitle>{t("extensions.install.approveTitle")}</DialogTitle>
        <DialogDescription>
          {t("extensions.install.approveDescription", {
            name: manifest.name,
            version: manifest.version,
          })}
        </DialogDescription>
      </DialogHeader>

      <div className="max-h-[55vh] overflow-y-auto space-y-4 -mx-1 px-1">
        {groups.length === 0 && (
          <p className="text-sm text-muted-foreground">
            {t("extensions.install.noPermissions")}
          </p>
        )}

        {groups.map((g) => (
          <div key={g.group}>
            <div className="text-xs text-muted-foreground mb-1.5">
              {g.group}
            </div>
            <ul className="space-y-1.5">
              {g.rows.map((row) => (
                <li
                  key={row.id}
                  className="flex items-start gap-2 rounded border border-border/60 px-2.5 py-2"
                >
                  <RiskDot level={row.risk} className="mt-0.5" />
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <span className="font-mono text-xs text-muted-foreground">
                        {row.id}
                      </span>
                      {row.required ? (
                        <span className="text-xs px-1 rounded bg-muted text-muted-foreground">
                          {t("extensions.install.required")}
                        </span>
                      ) : (
                        <span className="text-xs px-1 rounded bg-muted text-muted-foreground">
                          {t("extensions.install.optional")}
                        </span>
                      )}
                    </div>
                    <p className="text-sm mt-0.5">{row.label ?? row.id}</p>
                    {row.description && (
                      <p className="text-xs text-muted-foreground mt-0.5">
                        {row.description}
                      </p>
                    )}
                    {row.risk_reason && (
                      <p className="text-xs text-muted-foreground/80 mt-0.5">
                        {row.risk_reason}
                      </p>
                    )}
                  </div>
                </li>
              ))}
            </ul>
          </div>
        ))}
      </div>

      {hasHighOrAbove && (
        <label className="mt-2 flex items-start gap-2 text-sm">
          <input
            type="checkbox"
            className="mt-1 h-4 w-4 accent-primary"
            checked={understood}
            onChange={(e) => setUnderstood(e.target.checked)}
            aria-describedby="install-understand-text"
          />
          <span id="install-understand-text" className="text-muted-foreground">
            {t("extensions.install.understand", { risk: manifest.risk })}
          </span>
        </label>
      )}

      <DialogFooter>
        <Button variant="outline" onClick={onCancel}>
          {t("extensions.install.cancel")}
        </Button>
        <Button
          variant={
            manifest.risk === "critical" ? "destructive" : "default"
          }
          disabled={!canApprove}
          onClick={onApprove}
          aria-live="polite"
        >
          {coolOff > 0 ? (
            <>
              <Loader2 className="h-4 w-4 animate-spin" />
              {t("extensions.install.wait", { seconds: coolOff })}
            </>
          ) : (
            <>
              <CheckCircle2 className="h-4 w-4" />
              {t("extensions.install.approve")}
            </>
          )}
        </Button>
      </DialogFooter>
    </>
  );
}

