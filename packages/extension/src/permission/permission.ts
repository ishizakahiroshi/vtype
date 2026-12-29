// Microphone permission page (plan C7b C2).
//
// The offscreen document cannot show a permission prompt: without a prior grant its
// recognition fails with `not-allowed` at once (C1 spike, real Chrome). Granting getUserMedia
// once on this page, which has the same chrome-extension:// origin, lets the offscreen document
// recognise speech on every site with no dialog. This page is opened on install and from the
// panel after a `not-allowed` error. The stream is stopped as soon as it is granted.
//
// Text comes from `_locales/` through shared/i18n (one file per language).

import { pageLang, translator } from "../shared/i18n";
import { checkMicrophone, type GetUserMedia } from "../shared/microphone";

export interface PermissionPageOptions {
  doc?: Document;
  getUserMedia?: GetUserMedia;
  queryMicrophone?: () => Promise<string>;
  language?: string;
}

function setText(doc: Document, id: string, text: string, className?: string): void {
  const el = doc.getElementById(id);
  if (el === null) return;
  el.textContent = text;
  if (className !== undefined) el.className = className;
}

export function initPermissionPage(options: PermissionPageOptions = {}): void {
  const doc = options.doc ?? document;
  const nav = globalThis.navigator;
  const t = translator(options.language ?? nav?.language);
  const getUserMedia: GetUserMedia | undefined =
    options.getUserMedia ?? (nav?.mediaDevices ? (c) => nav.mediaDevices.getUserMedia(c) : undefined);
  const queryMicrophone =
    options.queryMicrophone ??
    (async () => (await nav.permissions.query({ name: "microphone" as PermissionName })).state);

  function showPrompt(deviceError: boolean): void {
    doc.title = deviceError ? t("appName") : t("permissionTitle");
    setText(doc, "title", doc.title);
    const lead = doc.getElementById("lead");
    if (lead) lead.hidden = deviceError;
    setText(doc, "grant", deviceError ? t("permissionRetry") : t("permissionButton"));
  }

  doc.documentElement.lang = pageLang(options.language ?? nav?.language);
  setText(doc, "lead", t("permissionLead"));
  // Before the button on purpose: the user decides with the audio's destination in view.
  setText(doc, "privacy", t("permissionPrivacy"));
  showPrompt(false);
  setText(doc, "after", t("permissionAfter"));

  let requested = false;
  void queryMicrophone()
    .then((state) => {
      if (!requested && state === "granted") setText(doc, "status", t("permissionAlready"), "ok");
    })
    .catch(() => undefined);

  const grant = doc.querySelector<HTMLButtonElement>("#grant");
  grant?.addEventListener("click", async () => {
    if (grant.disabled) return;
    requested = true;
    grant.disabled = true;
    setText(doc, "status", t("permissionRequesting"), "");
    const result = await checkMicrophone(getUserMedia);
    grant.disabled = false;
    showPrompt(result !== "granted" && result !== "denied");
    const message = {
      granted: t("permissionGranted"),
      denied: t("permissionDenied"),
      missing: t("permissionNoDevice"),
      busy: t("permissionBusy"),
      unavailable: t("panelAudioCapture"),
    }[result];
    setText(doc, "status", message, result === "granted" ? "ok" : "err");
  });
}

if (typeof document !== "undefined" && document.getElementById("grant") !== null) initPermissionPage();
