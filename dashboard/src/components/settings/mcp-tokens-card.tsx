// Scoped MCP tokens for an AI client: whether the node accepts them, the ones
// already created, revoking, and creating one. The secret is shown once.

import { useQuery } from "@tanstack/react-query";
import { Check, Copy } from "lucide-react";
import { useState } from "react";
import { useTranslation } from "react-i18next";

import { ReadErrorCard } from "@/components/read-error-card";
import { ConfigToggle } from "@/components/settings/config-fields";
import { ConfirmDialog } from "@/components/settings/confirm-dialog";
import { SettingHead } from "@/components/settings/setting-head";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import {
  DEFAULT_MCP_TTL_DAYS,
  getMcpStatus,
  MCP_SCOPES,
  MCP_TTL_DAYS,
  mcpTokenState,
  mintMcpToken,
  revokeMcpToken,
  type McpScope,
} from "@ados/web-shared/api/mcp-tokens.ts";
import { toast, toastFromError } from "@ados/web-shared/api/toast.ts";
import { Card, CardContent } from "@ados/web-shared/ui/card.tsx";

const MCP_POLL_MS = 15_000;

function NewToken({ onCreated }: { onCreated: () => void }) {
  const { t } = useTranslation();
  const [label, setLabel] = useState("");
  const [scopes, setScopes] = useState<ReadonlySet<McpScope>>(new Set(["read"]));
  const [days, setDays] = useState<number>(DEFAULT_MCP_TTL_DAYS);
  const [busy, setBusy] = useState(false);
  const [secret, setSecret] = useState<string | null>(null);
  const [copied, setCopied] = useState(false);

  async function create() {
    setBusy(true);
    try {
      const res = await mintMcpToken(label.trim(), MCP_SCOPES.filter((s) => scopes.has(s)), days);
      setSecret(res.token);
      setCopied(false);
      setLabel("");
      onCreated();
    } catch (err) {
      toastFromError(err, t("settingsMore.mcp.createFailed"));
    } finally {
      setBusy(false);
    }
  }

  if (secret !== null) {
    return (
      <div className="space-y-2 rounded-md bg-muted/50 p-3">
        <p className="text-sm">{t("settingsMore.mcp.created")}</p>
        <code className="block select-all break-all font-mono text-xs">{secret}</code>
        <div className="flex gap-2">
          <Button
            size="sm"
            variant="outline"
            onClick={() => {
              // A refused clipboard leaves the token selectable above.
              navigator.clipboard.writeText(secret).then(() => setCopied(true), () => setCopied(false));
            }}
          >
            {copied ? <Check className="h-3.5 w-3.5" /> : <Copy className="h-3.5 w-3.5" />}
            {copied ? t("settingsMore.mcp.copied") : t("settingsMore.mcp.copy")}
          </Button>
          <Button size="sm" onClick={() => setSecret(null)}>
            {t("settingsMore.mcp.done")}
          </Button>
        </div>
      </div>
    );
  }

  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault();
        void create();
      }}
    >
      <SettingHead title={t("settingsMore.mcp.newTitle")} />
      <div className="grid gap-3 sm:grid-cols-[1fr_auto]">
        <div className="space-y-1.5">
          <Label htmlFor="mcp-label">{t("settingsMore.mcp.label")}</Label>
          <Input
            id="mcp-label"
            value={label}
            maxLength={64}
            autoComplete="off"
            placeholder={t("settingsMore.mcp.labelPlaceholder")}
            onChange={(e) => setLabel(e.target.value)}
          />
        </div>
        <div className="space-y-1.5">
          <Label htmlFor="mcp-days">{t("settingsMore.mcp.lifetime")}</Label>
          <select
            id="mcp-days"
            value={days}
            onChange={(e) => setDays(Number(e.target.value))}
            className="h-9 w-full rounded-md border border-input bg-background px-2 text-sm max-md:h-11"
          >
            {MCP_TTL_DAYS.map((d) => (
              <option key={d} value={d}>
                {t("settingsMore.mcp.days", { count: d })}
              </option>
            ))}
          </select>
        </div>
      </div>
      <fieldset className="flex flex-wrap items-center gap-x-4 gap-y-1">
        <legend className="mb-1 text-sm">{t("settingsMore.mcp.rights")}</legend>
        {MCP_SCOPES.map((s) => (
          <label key={s} className="flex items-center gap-2 text-sm max-md:min-h-11">
            <input
              type="checkbox"
              className="accent-primary"
              checked={scopes.has(s)}
              onChange={(e) => {
                const next = new Set(scopes);
                if (e.target.checked) next.add(s);
                else next.delete(s);
                setScopes(next);
              }}
            />
            {t(`settingsMore.mcp.scope.${s}`)}
          </label>
        ))}
      </fieldset>
      <Button type="submit" size="sm" disabled={busy || label.trim() === "" || scopes.size === 0}>
        {t("settingsMore.mcp.create")}
      </Button>
    </form>
  );
}

export function McpTokensCard() {
  const { t } = useTranslation();
  const status = useQuery({
    queryKey: ["mcp-status"],
    queryFn: ({ signal }) => getMcpStatus(signal),
    refetchInterval: MCP_POLL_MS,
  });
  // The token asked about; `id: null` is every token.
  const [revoking, setRevoking] = useState<{ id: string | null; label: string } | null>(null);
  const tokens = status.data?.tokens ?? [];

  return (
    <Card>
      <CardContent className="space-y-4 pt-4">
        <SettingHead title={t("settingsMore.mcp.title")} help={t("settingsMore.mcp.help")} />
        {status.isError ? (
          <ReadErrorCard message={t("settingsMore.mcp.readFailed")} onRetry={() => void status.refetch()} />
        ) : !status.data ? (
          <p className="text-sm text-muted-foreground">{t("common.loading")}</p>
        ) : (
          <>
            <ConfigToggle
              configKey="mcp.token_accept_enabled"
              label={t("settingsMore.mcp.accept")}
              hint={t("settingsMore.mcp.acceptHint")}
              value={status.data.accept_enabled}
              onCommitted={() => void status.refetch()}
              confirm={(next) =>
                next ? { title: t("settingsMore.mcp.acceptOnTitle"), description: t("settingsMore.mcp.acceptOnBody") } : null
              }
            />
            {tokens.length === 0 ? (
              <p className="text-sm text-muted-foreground">{t("settingsMore.mcp.empty")}</p>
            ) : (
              <ul>
                {tokens.map((tok) => {
                  const state = mcpTokenState(tok);
                  return (
                    <li key={tok.token_id} className="flex items-center gap-3 border-b border-border/50 py-2 last:border-b-0">
                      <div className="min-w-0 flex-1">
                        <div className="truncate text-sm">{tok.label || tok.token_id}</div>
                        <div className="truncate text-xs text-muted-foreground">
                          {t("settingsMore.mcp.expires", {
                            scopes: tok.scopes.join(", "),
                            date: new Date(tok.expires_at).toLocaleDateString(),
                          })}
                        </div>
                      </div>
                      <Badge variant="neutral">{t(`settingsMore.mcp.${state}`)}</Badge>
                      {state === "active" ? (
                        <Button size="sm" variant="outline" onClick={() => setRevoking({ id: tok.token_id, label: tok.label || tok.token_id })}>
                          {t("settingsMore.mcp.revoke")}
                        </Button>
                      ) : null}
                    </li>
                  );
                })}
              </ul>
            )}
            {tokens.some((tok) => mcpTokenState(tok) === "active") ? (
              <Button size="sm" variant="outline" onClick={() => setRevoking({ id: null, label: "" })}>
                {t("settingsMore.mcp.revokeAll")}
              </Button>
            ) : null}
            <div className="border-t border-border pt-4">
              <NewToken onCreated={() => void status.refetch()} />
            </div>
          </>
        )}
        <ConfirmDialog
          open={revoking !== null}
          onOpenChange={(open) => {
            if (!open) setRevoking(null);
          }}
          title={revoking?.id === null ? t("settingsMore.mcp.revokeAllTitle") : t("settingsMore.mcp.revokeTitle", { label: revoking?.label ?? "" })}
          description={t("settingsMore.mcp.revokeBody")}
          confirmLabel={t("settingsMore.mcp.revoke")}
          destructive
          onConfirm={async () => {
            if (revoking === null) return;
            try {
              await revokeMcpToken(revoking.id);
              toast.ok(t("settingsMore.mcp.revokeDone"));
              void status.refetch();
            } catch (err) {
              toastFromError(err, t("settingsMore.mcp.revokeFailed"));
              throw err;
            }
          }}
        />
      </CardContent>
    </Card>
  );
}
