"use client";

import {
  ApiError,
  type AiSettings,
  type AiSettingsUpdate,
} from "@nata/api-client";
import { useEffect, useState } from "react";

import { LoadingRegion, SkeletonList } from "@/components/skeletons";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Field } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Switch } from "@/components/ui/switch";
import { api } from "@/lib/api";
import { apiErrorCopy } from "@/lib/api-error";
import {
  aiKeyStorage,
  readAiKey,
  removeAiKey,
  saveAiKey,
} from "@/lib/ai-storage";
import { formatTimestampDate } from "@/lib/format";
import { fill, type Dictionary, type Locale } from "@/lib/i18n";
import { readToken } from "@/lib/session";

import { Intro } from "./intro";

type Props = {
  locale: Locale;
  /**
   * A non-manager may still keep a key on the device — the key is local, not
   * tenant configuration — but cannot change the provider or enable it.
   */
  readOnly: boolean;
  t: Dictionary;
};

function errorCopy(t: Dictionary, cause: unknown): string {
  const copy = t.settings.ai;

  if (cause instanceof ApiError) {
    switch (cause.code) {
      case "ai_incomplete":
        return copy.incomplete;
      case "invalid_provider":
      case "invalid_base_url":
      case "invalid_model":
        return copy.invalid;
    }
  }

  return apiErrorCopy(t, cause, copy.saveFailed);
}

export function AiSection({ locale, readOnly, t }: Props) {
  const copy = t.settings.ai;

  const [settings, setSettings] = useState<AiSettings | null>(null);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [provider, setProvider] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [model, setModel] = useState("");
  const [key, setKey] = useState("");
  // Null means the store has not answered yet; the switch stays off until it
  // knows, so an absent key can never be mistaken for a present one.
  const [hasKey, setHasKey] = useState<boolean | null>(null);
  const [storage, setStorage] = useState<"secure" | "local">("local");
  const [busy, setBusy] = useState(false);
  const [keyBusy, setKeyBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);

  useEffect(() => {
    const token = readToken();

    if (!token) return;

    let active = true;

    Promise.all([api.getAiSettings(token), readAiKey()])
      .then(([loaded, storedKey]) => {
        if (!active) return;
        setSettings(loaded);
        setProvider(loaded.provider ?? "");
        setBaseUrl(loaded.base_url ?? "");
        setModel(loaded.model ?? "");
        setHasKey(Boolean(storedKey));
        setStorage(aiKeyStorage());
        setFailed(false);
      })
      .catch(() => {
        if (active) setFailed(true);
      });

    return () => {
      active = false;
    };
  }, [attempt]);

  useEffect(() => {
    if (!notice) return;

    const timer = window.setTimeout(() => setNotice(null), 5_000);
    return () => window.clearTimeout(timer);
  }, [notice]);

  function retry() {
    setSettings(null);
    setFailed(false);
    setAttempt((value) => value + 1);
  }

  async function save(event: React.FormEvent<HTMLFormElement>) {
    event.preventDefault();

    if (busy || readOnly) return;

    const token = readToken();

    if (!token) return;

    const body: AiSettingsUpdate = {};

    if (provider.trim()) body.provider = provider.trim();
    if (baseUrl.trim()) body.base_url = baseUrl.trim();
    if (model.trim()) body.model = model.trim();

    setBusy(true);
    setError(null);

    try {
      const saved = await api.updateAiSettings(token, body);
      setSettings(saved);
      setNotice(t.settings.saved);
    } catch (cause) {
      setError(errorCopy(t, cause));
    } finally {
      setBusy(false);
    }
  }

  async function toggleEnabled(checked: boolean) {
    if (busy || readOnly) return;

    const token = readToken();

    if (!token) return;

    if (checked && hasKey !== true) {
      setError(copy.noKey);
      return;
    }

    setBusy(true);
    setError(null);

    try {
      const saved = await api.updateAiSettings(token, { enabled: checked });
      setSettings(saved);
      setNotice(t.settings.saved);
    } catch (cause) {
      setError(errorCopy(t, cause));
    } finally {
      setBusy(false);
    }
  }

  async function storeKey() {
    if (keyBusy || !key.trim()) return;

    setKeyBusy(true);
    setError(null);

    try {
      await saveAiKey(key);
      setKey("");
      setHasKey(true);
      setNotice(copy.keySaved);
    } catch {
      setError(copy.keyFailed);
    } finally {
      setKeyBusy(false);
    }
  }

  async function removeKey() {
    if (keyBusy) return;

    setKeyBusy(true);
    setError(null);

    try {
      await removeAiKey();
      setKey("");
      setHasKey(false);
      setNotice(copy.keyRemoved);
    } catch {
      setError(copy.keyFailed);
    } finally {
      setKeyBusy(false);
    }
  }

  const loading = settings === null && !failed;

  return (
    <section className="flex flex-col gap-4 rounded-xl border border-border bg-card p-4.5">
      <Intro title={copy.title} body={copy.body} />

      {loading && (
        <LoadingRegion label={t.settings.loading} className="flex flex-col gap-2">
          <SkeletonList rows={2} />
        </LoadingRegion>
      )}

      {failed && !loading && (
        <div className="flex flex-col gap-2">
          <p role="alert" className="text-sm text-destructive">
            {copy.failed}
          </p>
          <Button
            variant="secondary"
            size="sm"
            className="self-start"
            type="button"
            onClick={retry}
          >
            {t.settings.retry}
          </Button>
        </div>
      )}

      {!loading && !failed && settings && (
        <>
          <div className="flex flex-wrap items-center gap-2">
            <Badge variant={settings.enabled ? "brand" : "neutral"}>
              {settings.enabled ? copy.enabled : copy.disabled}
            </Badge>
            {settings.enabled && settings.enabled_at && (
              <span className="text-2xs text-ink-3">
                {fill(copy.enabledBy, {
                  name: settings.enabled_by_name ?? "",
                  date: formatTimestampDate(settings.enabled_at, locale),
                })}
              </span>
            )}
          </div>

          <div className="flex flex-col gap-2 rounded-lg border border-border bg-surface-alt px-3 py-2.5">
            <Field label={copy.key}>
              <Input
                type="password"
                value={key}
                placeholder={copy.keyPlaceholder}
                autoComplete="off"
                onChange={(event) => setKey(event.target.value)}
              />
            </Field>

            <div className="flex flex-wrap gap-2">
              <Button
                size="sm"
                type="button"
                aria-disabled={keyBusy || !key.trim() ? true : undefined}
                aria-busy={keyBusy ? true : undefined}
                onClick={() => void storeKey()}
              >
                {keyBusy ? copy.savingKey : copy.saveKey}
              </Button>
              {hasKey && (
                <Button
                  variant="ghost"
                  size="sm"
                  type="button"
                  aria-disabled={keyBusy ? true : undefined}
                  onClick={() => void removeKey()}
                >
                  {copy.removeKey}
                </Button>
              )}
            </div>

            <span className="text-2xs leading-snug text-ink-3">
              {storage === "secure" ? copy.storageSecure : copy.storageLocal}
            </span>

            {hasKey === false && (
              <span className="text-2xs leading-snug text-warning">
                {copy.noKey}
              </span>
            )}
          </div>

          {error && (
            <p
              role="alert"
              className="rounded-lg bg-danger-soft px-3 py-2.5 text-xs text-destructive"
            >
              {error}
            </p>
          )}

          {notice && (
            <p
              role="status"
              className="rounded-lg bg-brand-soft px-3 py-2.5 text-xs font-medium text-brand"
            >
              {notice}
            </p>
          )}

          {readOnly ? (
            <span className="text-2xs leading-snug text-ink-3">
              {copy.readOnly}
            </span>
          ) : (
            <form
              className="flex flex-col gap-3"
              onSubmit={(event) => void save(event)}
            >
              <Field label={copy.provider}>
                <Input
                  value={provider}
                  placeholder={copy.providerPlaceholder}
                  onChange={(event) => setProvider(event.target.value)}
                />
              </Field>
              <Field label={copy.baseUrl}>
                <Input
                  inputMode="url"
                  value={baseUrl}
                  placeholder={copy.baseUrlPlaceholder}
                  onChange={(event) => setBaseUrl(event.target.value)}
                />
              </Field>
              <Field label={copy.model}>
                <Input
                  value={model}
                  placeholder={copy.modelPlaceholder}
                  onChange={(event) => setModel(event.target.value)}
                />
              </Field>

              <div className="flex flex-wrap items-center gap-3">
                <Button
                  type="submit"
                  aria-disabled={busy ? true : undefined}
                  aria-busy={busy ? true : undefined}
                >
                  {copy.save}
                </Button>
                <label className="flex cursor-pointer items-center gap-2.5 text-sm">
                  <Switch
                    checked={settings.enabled}
                    disabled={hasKey !== true || busy}
                    onChange={(event) => void toggleEnabled(event.target.checked)}
                  />
                  {copy.enable}
                </label>
              </div>
            </form>
          )}
        </>
      )}
    </section>
  );
}
