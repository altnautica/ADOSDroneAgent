// Profile: the node profile and ground-station role, plus a hardware
// re-detect. Apply posts the profile slice to the batch apply endpoint
// (residual Python) behind a slide; an armed refusal asks again with the
// armed-override slide and retries with `force`. A successful switch drops the
// cached profile so tabs and home re-resolve.

import { useCallback, useState } from "react";
import { RefreshCw } from "lucide-react";
import { Trans, useTranslation } from "react-i18next";

import { ActionButton, EmptyNote, Row } from "@/components/ui/data";
import { ListItem } from "@/components/ui/list-item";
import { useDirtyGuard } from "@/hooks/use-dirty-guard";
import { profileWordKey, roleWordKey } from "@/lib/profile-words";
import { isKiosk } from "@/lib/kiosk";
import { CLOSED_GATE, openGate, sectionVerdict, settleGate, type ConfirmGate } from "@ados/web-shared/settings/apply-form.ts";
import {
  PROFILE_OPTIONS,
  PROFILE_SOURCE_KEY,
  ROLE_OPTIONS,
  profileDirty,
  profilePayload,
  type ProfileDraft,
  type ProfileForm,
} from "@ados/web-shared/settings/profile.ts";
import { apiFetch, SLOW_TIMEOUT_MS } from "@ados/web-shared/api-fetch.ts";
import type { SetupStatus } from "@ados/web-shared/agent-api.generated.ts";
import { postApply, profileChangeNoteKeys, profileFromStatus } from "@ados/web-shared/api/apply-actions.ts";
import { withArmedRetry } from "@ados/web-shared/api/armed-retry.ts";
import { toast } from "@ados/web-shared/api/toast.ts";
import "@ados/web-shared/i18n.ts";
import { invalidateProfile, useNodeIdentity } from "@ados/web-shared/use-profile.ts";
import { useResource } from "@ados/web-shared/use-resource.ts";
import { ApplyBar, ResidualMissingNote, SectionGroup, SlideConfirmDialog } from "./section-kit";
import { toastActionError, useArmedConfirm } from "./section-hooks";

export function ProfileSection() {
  const { t } = useTranslation();
  const identity = useNodeIdentity();
  const setup = useResource(
    useCallback((s: AbortSignal) => apiFetch<SetupStatus>("/api/v1/setup/status", { signal: s }), []),
    20_000,
  );
  const armed = useArmedConfirm();

  const known = identity.profile !== null;
  // Null for a profile that is only ever detected: nothing is preselected then.
  const initialProfile = profileFromStatus(identity.profile);
  const initialRole = identity.role ?? "direct";

  const [draft, setDraft] = useState<ProfileForm>({ profile: initialProfile, role: initialRole });
  const [gate, setGate] = useState<ConfirmGate<ProfileDraft>>(CLOSED_GATE);
  const [busy, setBusy] = useState(false);
  const [redetecting, setRedetecting] = useState(false);

  // Re-seed only when the agent's own value changes, never on an unrelated poll.
  const seedKey = `${initialProfile}|${initialRole}`;
  const [seededFrom, setSeededFrom] = useState(seedKey);
  if (seededFrom !== seedKey) {
    setSeededFrom(seedKey);
    setDraft((d) => ({ ...d, profile: initialProfile, role: initialRole }));
  }

  const dirty = known && profileDirty(draft, { profile: initialProfile, role: initialRole });
  useDirtyGuard(dirty || busy, "settings:profile");

  const residual = t("cockpit.settingsSections.residualMissing");

  const redetect = () => {
    setRedetecting(true);
    apiFetch("/api/v1/setup/profile/redetect", { method: "POST", timeoutMs: SLOW_TIMEOUT_MS })
      .then(() => toast.ok(t("settings.profile.redetectOk")))
      .catch((err: unknown) => toastActionError(err, residual))
      .finally(() => {
        setRedetecting(false);
        setup.refresh();
      });
  };

  const apply = async (snapshot: ProfileDraft) => {
    setBusy(true);
    try {
      const res = await withArmedRetry((force) => postApply(profilePayload(snapshot, force)), () => armed.confirm());
      const verdict = sectionVerdict(res, "profile");
      if (verdict.ok) {
        toast.ok(verdict.message ?? t("settings.profile.saved"));
        // The node may now serve a different page set; probe it again.
        invalidateProfile();
      } else {
        toast.err(verdict.message ?? t("settings.shared.applyFailed"));
      }
    } catch (err) {
      toastActionError(err, residual);
    } finally {
      setBusy(false);
      setup.refresh();
    }
  };

  if (!known) return <EmptyNote>{t("cockpit.settingsSections.loading")}</EmptyNote>;

  return (
    <div className="flex flex-col gap-[0.6rem]">
      <SectionGroup title={t("settings.shared.current")}>
        <Row
          label={t("settings.profile.profileHeading")}
          value={
            initialProfile === "ground_station"
              ? `${t(profileWordKey(initialProfile))}${t("access.profileGate.roleSuffix", { role: t(roleWordKey(initialRole)) })}`
              : t(profileWordKey(identity.profile))
          }
          hint={setup.data ? t(PROFILE_SOURCE_KEY[setup.data.profile_source]) : undefined}
        />
        {setup.status === 501 ? <ResidualMissingNote /> : null}
        <div className="px-[0.75rem]">
          <ActionButton
            label={redetecting ? t("settings.profile.detecting") : t("settings.profile.redetect")}
            icon={RefreshCw}
            onClick={redetect}
            busy={redetecting}
          />
        </div>
      </SectionGroup>

      <SectionGroup title={t("settings.profile.profileHeading")}>
        {PROFILE_OPTIONS.map((o) => (
          <ListItem
            key={o.value}
            headline={t(o.labelKey)}
            supporting={t(o.descriptionKey)}
            selected={draft.profile === o.value}
            onClick={() => setDraft((d) => ({ ...d, profile: o.value }))}
          />
        ))}
      </SectionGroup>

      {draft.profile === "ground_station" ? (
        <SectionGroup title={t("settings.profile.roleHeading")}>
          {ROLE_OPTIONS.map((o) => (
            <ListItem
              key={o.value}
              headline={t(o.labelKey)}
              supporting={t(o.descriptionKey)}
              selected={draft.role === o.value}
              onClick={() => setDraft((d) => ({ ...d, role: o.value }))}
            />
          ))}
        </SectionGroup>
      ) : null}

      <ApplyBar
        dirty={dirty}
        busy={busy}
        onApply={() => {
          if (draft.profile) setGate(openGate({ profile: draft.profile, role: draft.role }));
        }}
        onRevert={() => setDraft((d) => ({ ...d, profile: initialProfile, role: initialRole }))}
      />

      {gate.open ? (
        <SlideConfirmDialog
          title={t("settings.profile.confirmTitle")}
          slideLabel={t("cockpit.settingsSections.profile.applySlide")}
          onDismiss={() => setGate(CLOSED_GATE)}
          onConfirmed={() => {
            const snapshot = settleGate(gate, true);
            setGate(CLOSED_GATE);
            if (snapshot) void apply(snapshot);
          }}
        >
          <div className="flex flex-col gap-[0.5rem]">
            <div>
              <Trans
                i18nKey={
                  gate.payload.profile === "ground_station"
                    ? "settings.profile.confirmReconfigureRole"
                    : "settings.profile.confirmReconfigure"
                }
                values={{ profile: t(profileWordKey(gate.payload.profile)), role: t(roleWordKey(gate.payload.role)) }}
                components={{ code: <span className="font-mono font-medium" /> }}
              />
            </div>
            {profileChangeNoteKeys(initialProfile, gate.payload.profile).map((key) => (
              <div key={key}>{t(key)}</div>
            ))}
            {isKiosk() && initialProfile === "ground_station" && gate.payload.profile !== "ground_station" ? (
              <div>{t("cockpit.settingsSections.profile.kioskScreenOff")}</div>
            ) : null}
          </div>
        </SlideConfirmDialog>
      ) : null}

      {armed.dialog}
    </div>
  );
}
