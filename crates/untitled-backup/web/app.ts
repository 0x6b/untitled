import {
  decodeRecoveryAuto, encodeRecoveryBip39, FileKeyError, masterPrkFromPrfSecret,
} from "./filekey/src/index";
import { checkSupport, enrollPasskey, getPrfSecret, prfBrowserSupport } from "./filekey/web/webauthn";
import { namespaces, transfer, type Info } from "./transfer";

let token = location.hash.slice(1);
history.replaceState(null, "", location.pathname);

const el = (id: string) => document.getElementById(id)!;
const heading = document.querySelector("h1")!;
const progress = document.querySelector("progress")!;
const code = el("code") as HTMLTextAreaElement;
const session = new AbortController();
// A tab left on the recovery screen must not keep displaying the words after the CLI exits.
const expiry = window.setTimeout(() => {
  end("Session expired", "Check the terminal before starting another session.");
}, 15 * 60_000);
let info: Info;
let enrolled = false;
let key: Uint8Array | undefined;
let committed = false;

function show(section: string, title: string) {
  for (const panel of document.querySelectorAll("section")) panel.hidden = panel.id !== section;
  heading.textContent = title;
  document.title = `${title} · untitled`;
  heading.focus();
}

function clearSecrets() {
  key?.fill(0);
  key = undefined;
  el("words").replaceChildren();
  code.value = "";
}

async function post(path: string, body?: Uint8Array<ArrayBuffer>) {
  const cancel = path === "/cancel";
  // A lost response does not mean the server didn't append the request body.
  if (path === "/chunk" || path === "/finish") committed = true;
  if (path === "/finish" && info.mode === "backup") el("cancel").hidden = true;
  const response = await fetch(path, {
    method: "POST", body, headers: { "X-Untitled-Token": token },
    cache: "no-store", credentials: "omit", redirect: "error", mode: "same-origin",
    referrerPolicy: "same-origin", // Keep the Origin header for the local server's check.
    keepalive: cancel, signal: cancel ? undefined : session.signal,
  });
  if (!response.ok) throw new Error(await response.text() || `Local request failed (${response.status}).`);
  return response;
}

function end(title: string, message: string, cancel = false) {
  if (session.signal.aborted) return;
  clearTimeout(expiry);
  session.abort();
  clearSecrets();
  if (cancel && token) void post("/cancel").catch(() => {
    if (!message) el("error").textContent = "Could not confirm cancellation. Check the terminal.";
  });
  token = "";
  el("cancel").hidden = true;
  el("result").textContent = message;
  show("end", title);
}

function cancel() {
  el("error").textContent = "";
  end("Session cancelled", "", true);
}
el("cancel").onclick = cancel;
window.addEventListener("pagehide", cancel);

function failure(error: unknown, retry = false) {
  if (session.signal.aborted) return;
  clearSecrets();
  let message = error instanceof Error ? error.message : "Unexpected error.";
  if (error instanceof FileKeyError && error.code === "auth_failed") {
    message = "The key doesn’t match this backup, or the file is damaged.";
  } else if (error instanceof DOMException && error.name === "NotAllowedError") {
    message = "Passkey request cancelled or unavailable. Try again with a PRF-capable passkey.";
  }
  if (retry && !committed) auth();
  else end("Session stopped", "Check the terminal before starting another session.", true);
  el("error").textContent = message;
}

function auth() {
  const backup = info.mode === "backup";
  el("enroll").hidden = !backup || enrolled;
  el("recovery").hidden = backup;
  el("guide").textContent = enrolled
    ? "Choose the untitled passkey you just created to see its recovery words."
    : backup
      ? `Save ${info.name}.filekey in the current directory. You’ll need the same passkey or its recovery code to restore it.`
      : "Unlock with the same passkey you used to back up. You’ll review the destinations before anything is replaced.";
  if (enrolled) el("passkey").textContent = "Verify new passkey";
  show("auth", enrolled ? "Verify your passkey" : backup ? "Create encrypted backup" : "Unlock backup");
}

async function authenticate(method: "enroll" | "passkey" | "recover") {
  el("error").textContent = "";
  el("status").textContent = method === "recover" ? "Checking recovery code…" : "Follow the prompt on your device.";
  progress.hidden = true;
  show("busy", "Unlocking FileKey");
  try {
    if (method === "recover") {
      try {
        key = decodeRecoveryAuto(code.value, namespaces).masterPrk;
      } catch {
        throw new Error("Check your 24 words and their order, or enter a valid localhost recovery code.");
      } finally {
        code.value = "";
      }
    } else {
      code.value = "";
      if (method === "enroll") {
        await enrollPasskey("untitled");
        if (session.signal.aborted) return;
        enrolled = true;
        auth();
        return;
      }
      const secret = await getPrfSecret();
      try {
        if (session.signal.aborted) return;
        key = masterPrkFromPrfSecret(secret);
      } finally {
        secret.fill(0);
      }
    }
    if (enrolled) {
      for (const word of encodeRecoveryBip39(key).split(" ")) {
        const item = document.createElement("li");
        item.textContent = word;
        el("words").append(item);
      }
      show("save", "Save your recovery words");
    } else await run();
  } catch (error) {
    failure(error, true);
  }
}

function versions(record: Pick<Info, "app" | "filekey">) {
  return `untitled ${record.app} · FileKey ${record.filekey}`;
}

async function run() {
  if (!key) return;
  el("words").replaceChildren();
  const backup = info.mode === "backup";
  progress.hidden = false;
  progress.value = 0;
  el("status").textContent = "Keep this tab open until the operation finishes.";
  show("busy", backup ? "Encrypting backup" : "Decrypting backup");
  try {
    const result = await transfer(info, key, post, fraction => progress.value = fraction);
    clearSecrets();
    if (session.signal.aborted) return;
    if (backup) {
      end("Backup complete", result.message);
      return;
    }
    el("created").textContent = new Date(result.created).toLocaleString();
    el("original").textContent = versions(result);
    el("current").textContent = versions(info);
    el("versions").hidden = true;
    for (const [destination, retired] of result.paths) {
      const item = document.createElement("li");
      item.textContent = destination;
      const note = document.createElement("span");
      note.textContent = retired ? `Current data moves to: ${retired}` : "No current data to move.";
      item.append(note);
      el("paths").append(item);
    }
    show("review", "Review restore");
  } catch (error) {
    failure(error, !backup && error instanceof FileKeyError && error.code === "auth_failed");
  }
}

async function apply() {
  el("cancel").hidden = true;
  progress.hidden = true;
  show("busy", "Restoring backup");
  try {
    const result = await (await post("/apply")).json();
    end("Restore complete", result.message);
  } catch (error) {
    failure(error);
  }
}

function requireConfirmation(check: string, action: string, proceed: () => Promise<void>) {
  const box = el(check) as HTMLInputElement;
  const button = el(action) as HTMLButtonElement;
  box.checked = false;
  button.disabled = true;
  box.onchange = () => button.disabled = !box.checked;
  button.onclick = () => {
    if (!box.checked) return;
    button.disabled = true;
    void proceed();
  };
}

async function start() {
  if (!token || location.hostname !== "localhost") {
    end("Session unavailable", "Start a new session from untitled and use its localhost link.");
    return;
  }
  el("cancel").hidden = false;
  const response = await post("/info");
  token = response.headers.get("X-Untitled-Token")!;
  info = await response.json();
  const support = checkSupport();
  if (!support.secureContext || !support.webauthn || await prfBrowserSupport() === false) {
    el("support").textContent = "This browser cannot use PRF passkeys. Use a compatible browser or device.";
    (el("passkey") as HTMLButtonElement).disabled = true;
    (el("enroll") as HTMLButtonElement).disabled = true;
  }
  if (session.signal.aborted) return;
  el("versions").textContent = versions(info);
  for (const id of ["enroll", "passkey", "recover"] as const) el(id).onclick = () => authenticate(id);
  requireConfirmation("saved", "encrypt", run);
  requireConfirmation("confirmed", "apply", apply);
  auth();
}
void start().catch(error => failure(error));
