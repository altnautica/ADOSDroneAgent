import { useQueryClient } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { Trans, useTranslation } from "react-i18next";

import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { ConfigTextField } from "@/components/settings/config-fields";
import { RiskBadge } from "@/components/settings/risk-badge";
import { SettingHead } from "@/components/settings/setting-head";
import { Button } from "@/components/ui/button";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";
import { RadioCardGroup } from "@/components/ui/radio-card-group";
import { useConfig } from "@/hooks/use-config";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { useNodeIdentity } from "@/hooks/use-node-identity";
import { useHeartbeat } from "@/hooks/use-heartbeat";
import { useStatus } from "@/hooks/use-status";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import {
  type ApplyPayload,
  type ApplyProfile,
  postApply,
  profileChangeNoteKeys,
  profileFromStatus,
} from "@ados/web-shared/api/apply-actions.ts";
import { withArmedRetry } from "@ados/web-shared/api/armed-retry.ts";
import type { GroundRole } from "@ados/web-shared/api/types.ts";
import { apiFetch } from "@ados/web-shared/api-fetch.ts";
import { invalidateProfile } from "@ados/web-shared/use-profile.ts";
import { profileDirty } from "@ados/web-shared/settings/profile.ts";
import { profileLabel, roleLabel } from "@ados/web-shared/enum-labels.ts";
import { type ProfileSuggestion, suggestionDraft, suggestionIsCurrent, suggestionLabel } from "@/lib/profile-suggestion";
import { useUiStore } from "@/stores/ui-store";
import { CardGrid } from "@ados/web-shared/ui/card-grid.tsx";

const SOURCE_KEYS = {
  detected: "settings.profile.source.detected",
  tiebreaker: "settings.profile.source.tiebreaker",
  override: "settings.profile.source.override",
  default: "settings.profile.source.default",
  user: "settings.profile.source.user",
} as const;

// Workstation and compute are detected, never chosen here.
const PROFILE_OPTIONS = [
  {
    value: "drone" as const,
    labelKey: "settings.profile.droneLabel",
    descriptionKey: "settings.profile.droneDescription",
  },
  {
    value: "ground_station" as const,
    labelKey: "settings.profile.groundStationLabel",
    descriptionKey: "settings.profile.groundStationDescription",
  },
  {
    value: "visor" as const,
    labelKey: "settings.profile.visorLabel",
    descriptionKey: "settings.profile.visorDescription",
  },
] as const;

const ROLE_OPTIONS = [
  {
    value: "direct" as const,
    labelKey: "settings.profile.directLabel",
    descriptionKey: "settings.profile.directDescription",
  },
  {
    value: "relay" as const,
    labelKey: "settings.profile.relayLabel",
    descriptionKey: "settings.profile.relayDescription",
  },
  {
    value: "receiver" as const,
    labelKey: "settings.profile.receiverLabel",
    descriptionKey: "settings.profile.receiverDescription",
  },
] as const;

export function ProfileSettings() {
  const { t } = useTranslation();
  const status = useStatus();
  const identity = useNodeIdentity();
  const config = useConfig();
  const qc = useQueryClient();
  const heartbeat = useHeartbeat();
  const beginRestart = useUiStore((s) => s.beginRestart);

  const [profile, setProfile] = useState<ApplyProfile | null>(null);
  const [role, setRole] = useState<GroundRole>("direct");
  const [confirmOpen, setConfirmOpen] = useState(false);
  const [busy, setBusy] = useState(false);
  const [redetecting, setRedetecting] = useState(false);
  const [suggestion, setSuggestion] = useState<ProfileSuggestion | null>(null);
  // The pending armed-override question's resolver.
  const [armedPrompt, setArmedPrompt] = useState<{ resolve: (ok: boolean) => void } | null>(null);

  // Null for a profile that is only ever detected, or before the agent has
  // answered: nothing is preselected then, so any choice counts as a change.
  const initialProfile = profileFromStatus(identity.profile);
  const initialRole = identity.role;

  // Re-seed the draft only when the agent's value itself changes. Keyed on the
  // whole status object this ran on every poll that moved any field, and
  // threw away the operator's unsaved selection.
  useEffect(() => {
    setProfile(initialProfile);
    setRole(initialRole);
  }, [initialProfile, initialRole]);
  const dirty = profileDirty({ profile, role }, { profile: initialProfile, role: initialRole });
  useDirtyGuard(dirty || busy);

  async function handleRedetect() {
    setRedetecting(true);
    try {
      setSuggestion(await apiFetch<ProfileSuggestion>("/api/v1/setup/profile/redetect", { method: "POST" }));
      await qc.invalidateQueries({ queryKey: ["setup-status"] });
      toast.ok(t("settings.profile.redetectOk"));
    } catch (err) {
      toastFromError(err, t("settings.profile.redetectFailed"));
    } finally {
      setRedetecting(false);
    }
  }

  async function handleApply() {
    if (!profile) return;
    setBusy(true);
    try {
      const res = await withArmedRetry(
        (force) => {
          // Always with the restart: a profile change only takes effect once
          // the agent has moved its services, and leaving that to a later
          // plain restart left the old profile's services enabled.
          const payload: ApplyPayload = {
            profile: {
              profile,
              ground_role: profile === "ground_station" ? role : undefined,
              auto_restart: true,
            },
            force: force || undefined,
          };
          return postApply(payload);
        },
        () => {
          setConfirmOpen(false);
          return new Promise<boolean>((resolve) => setArmedPrompt({ resolve }));
        },
      );
      const section = res.sections.profile;
      if (res.overall && section?.ok) {
        toast.ok(section.message || t("settings.profile.saved"));
        // An apply that needs a restart restarts the agent at once: say so
        // until it answers again.
        if (section.data?.restart_required === true) {
          beginRestart("profile", heartbeat.data?.uptime_seconds ?? null);
        }
        // The node may now serve a different page set; probe it again.
        invalidateProfile();
        void qc.invalidateQueries({ queryKey: ["pairing-info"] });
      } else {
        toast.err(section?.message ?? t("settings.shared.applyFailed"));
      }
    } catch (err) {
      toastFromError(err, t("settings.shared.applyFailed"));
    } finally {
      setBusy(false);
    }
  }

  return (
    <CardGrid>
      <Card>
        <CardContent className="pt-4 space-y-1">
          <SettingHead title={t("settings.shared.current")} />
          <div className="text-sm">
            <span>{profileLabel(identity.profile)}</span>
            {initialProfile === "ground_station" && (
              <>
                <span className="text-muted-foreground">{t("settings.profile.roleSeparator")}</span>
                <span>{roleLabel(initialRole)}</span>
              </>
            )}
            <span className="text-muted-foreground">
              {t("settings.profile.sourceSeparator")}
            </span>
            <span>
              {(() => {
                const src = status.data?.profile_source;
                return src && src in SOURCE_KEYS
                  ? t(SOURCE_KEYS[src as keyof typeof SOURCE_KEYS])
                  : t("settings.shared.unknown");
              })()}
            </span>
          </div>
          <div className="pt-2">
            <Button
              variant="outline"
              size="sm"
              disabled={redetecting}
              onClick={handleRedetect}
            >
              {redetecting ? t("settings.profile.detecting") : t("settings.profile.redetect")}
            </Button>
          </div>
          {suggestion && (
            <div className="mt-3 flex flex-wrap items-center gap-3 rounded-md border border-border px-3 py-2 text-sm">
              <span>
                {t("settings.profile.suggested", { profile: suggestionLabel(suggestion) })}
              </span>
              <Button
                size="sm"
                variant="outline"
                disabled={suggestionIsCurrent(suggestion, { profile: initialProfile, role: initialRole })}
                onClick={() => {
                  const draft = suggestionDraft(suggestion, role);
                  setProfile(draft.profile);
                  setRole(draft.role);
                  setConfirmOpen(true);
                }}
              >
                {t("settings.profile.applySuggestion")}
              </Button>
            </div>
          )}
        </CardContent>
      </Card>

      <Card>
        <CardContent className="pt-4">
          <ConfigTextField
            configKey="agent.name"
            id="node-name"
            label={t("settings.profile.nodeName")}
            hint={t("settings.profile.nodeNameHint")}
            value={config.data?.agent?.name}
            disabled={!config.data}
            required
          />
        </CardContent>
      </Card>

      <Card className="card-grid-full">
        <CardContent className="space-y-2 pt-4">
        <SettingHead title={t("settings.profile.profileHeading")}>
          <RiskBadge tone="manual" />
        </SettingHead>
        <RadioCardGroup
          value={profile}
          onChange={(v) => setProfile(v as ApplyProfile)}
          options={PROFILE_OPTIONS.map((o) => ({
            value: o.value,
            label: t(o.labelKey),
            description: t(o.descriptionKey),
          }))}
          columns={2}
        />
        </CardContent>
      </Card>

      {profile === "ground_station" && (
        <Card className="card-grid-full">
          <CardContent className="space-y-2 pt-4">
          <SettingHead title={t("settings.profile.roleHeading")}>
            <RiskBadge tone="manual" />
          </SettingHead>
          <RadioCardGroup
            value={role}
            onChange={(v) => setRole(v as GroundRole)}
            options={ROLE_OPTIONS.map((o) => ({
              value: o.value,
              label: t(o.labelKey),
              description: t(o.descriptionKey),
            }))}
            columns={3}
          />
          </CardContent>
        </Card>
      )}

      <div className="card-grid-full flex items-center justify-end gap-3">
        {dirty && (
          <span className="text-xs text-muted-foreground">{t("settings.shared.unsavedChanges")}</span>
        )}
        <Button
          variant="default"
          disabled={!dirty || busy}
          onClick={() => setConfirmOpen(true)}
        >
          {t("settings.profile.save")}
        </Button>
      </div>

      <ConfirmDialog
        open={confirmOpen}
        onOpenChange={setConfirmOpen}
        title={t("settings.profile.confirmTitle")}
        description={
          <div className="space-y-2">
            <div>
              {profile === "ground_station" ? (
                <Trans
                  i18nKey="settings.profile.confirmReconfigureRole"
                  values={{ profile: profileLabel(profile), role: roleLabel(role) }}
                  components={{ code: <span className="font-mono font-medium" /> }}
                />
              ) : (
                <Trans
                  i18nKey="settings.profile.confirmReconfigure"
                  values={{ profile: profileLabel(profile) }}
                  components={{ code: <span className="font-mono font-medium" /> }}
                />
              )}
            </div>
            {(profile ? profileChangeNoteKeys(initialProfile, profile) : []).map((key) => (
              <div key={key}>{t(key)}</div>
            ))}
          </div>
        }
        confirmLabel={t("settings.shared.apply")}
        destructive
        onConfirm={handleApply}
      />

      <ConfirmDialog
        open={armedPrompt !== null}
        onOpenChange={(open) => {
          if (!open) {
            armedPrompt?.resolve(false);
            setArmedPrompt(null);
          }
        }}
        title={t("settings.profile.armedTitle")}
        description={t("settings.shared.armedOverride")}
        confirmLabel={t("settings.profile.applyAnyway")}
        destructive
        onConfirm={() => armedPrompt?.resolve(true)}
      />
    </CardGrid>
  );
}
